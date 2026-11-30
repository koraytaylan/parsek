//! Stream filters with a hard output cap.
//!
//! These decoders serve two purposes. They decode every stream this crate
//! reads itself (page contents, form `XObject`s, `CMap`s), and the raw-file
//! guard ([`crate::guard`]) uses them to *measure* the streams that
//! `hayro-syntax` would otherwise decode internally without any limit.
//!
//! For the measurement to be trustworthy, the decoders must never produce
//! less output than `hayro-syntax` does for the same input. They therefore
//! implement the same lenient algorithms as `hayro-syntax` 0.9 (whose Flate
//! decoder is a port of pdf.js): stored blocks ignore their `NLEN` check,
//! back-references beyond the start of the output are skipped rather than
//! fatal, LZW follows the same table and code-width rules, and every decoder
//! stops at the first damage keeping what it produced so far. Where
//! `hayro-syntax` rejects input outright (invalid hexadecimal or base-85
//! digits, a run-length stream without end marker), these decoders are more
//! lenient still, which can only over-estimate.
//!
//! Every decoder checks its output against the caller's limit while it
//! runs, so a decompression bomb costs at most `limit` bytes of memory and a
//! proportional amount of time.

/// Worst-case expansion factor of DEFLATE (one 258-byte match per bit pair,
/// plus block overhead).
pub(crate) const FLATE_MAX_RATIO: usize = 1032;
/// Worst-case expansion factor of LZW with 12-bit codes.
pub(crate) const LZW_MAX_RATIO: usize = 2731;
/// Worst-case expansion factor of run-length encoding (two bytes emit 128).
pub(crate) const RUN_LENGTH_MAX_RATIO: usize = 64;

/// One decoding step of a filter chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    Flate,
    AsciiHex,
    Ascii85,
    Lzw {
        early_change: bool,
    },
    RunLength,
    /// `Crypt` (decryption is applied before the chain) or an unknown name
    /// that `hayro-syntax` would skip.
    Identity,
    /// An image codec; such streams never carry text and `hayro-syntax`
    /// refuses to decode them as data.
    Image,
}

impl Codec {
    /// The codec for a filter name (full or abbreviated); `None` for names
    /// that are not filters at all.
    pub(crate) fn from_name(name: &[u8]) -> Option<Self> {
        Some(match name {
            b"FlateDecode" | b"Fl" => Self::Flate,
            b"ASCIIHexDecode" | b"AHx" => Self::AsciiHex,
            b"ASCII85Decode" | b"A85" => Self::Ascii85,
            b"LZWDecode" | b"LZW" => Self::Lzw { early_change: true },
            b"RunLengthDecode" | b"RL" => Self::RunLength,
            b"Crypt" => Self::Identity,
            b"CCITTFaxDecode" | b"CCF" | b"DCTDecode" | b"DCT" | b"JBIG2Decode" | b"JPXDecode" => {
                Self::Image
            }
            _ => return None,
        })
    }

    /// Worst-case ratio of output to input bytes.
    pub(crate) fn max_ratio(self) -> usize {
        match self {
            Self::Flate => FLATE_MAX_RATIO,
            Self::Lzw { .. } => LZW_MAX_RATIO,
            Self::RunLength => RUN_LENGTH_MAX_RATIO,
            Self::AsciiHex | Self::Ascii85 | Self::Identity | Self::Image => 1,
        }
    }
}

/// A predictor applied after a codec (`/DecodeParms /Predictor`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Predictor {
    None,
    /// PNG predictors (10–15): every row starts with a filter-type byte.
    Png {
        bytes_per_pixel: usize,
        row_len: usize,
    },
    /// TIFF predictor 2 or an unsupported parameter combination.
    Unsupported,
}

impl Predictor {
    /// Builds a predictor from `/Predictor`, `/Colors`, `/BitsPerComponent`
    /// and `/Columns` (defaults 1, 1, 8, 1).
    pub(crate) fn new(predictor: i64, colors: i64, bits: i64, columns: i64) -> Self {
        if predictor <= 1 {
            return Self::None;
        }
        let (Ok(colors), Ok(bits), Ok(columns)) =
            (usize::try_from(colors), usize::try_from(bits), usize::try_from(columns))
        else {
            return Self::Unsupported;
        };
        let bits_per_pixel = colors.saturating_mul(bits);
        if predictor < 10 || !matches!(bits, 1 | 2 | 4 | 8 | 16) || colors == 0 || columns == 0 {
            return Self::Unsupported;
        }
        match columns.checked_mul(bits_per_pixel) {
            Some(row_bits) if row_bits <= 1 << 30 => Self::Png {
                bytes_per_pixel: bits_per_pixel.div_ceil(8),
                row_len: row_bits.div_ceil(8),
            },
            _ => Self::Unsupported,
        }
    }
}

/// One stage of a filter chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stage {
    pub(crate) codec: Codec,
    pub(crate) predictor: Predictor,
}

/// Why a chain could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The output of some stage would exceed the limit.
    TooLarge,
    /// The chain contains an image codec or an unsupported predictor.
    Unsupported,
}

/// Decodes `input` through every stage, applying predictors, with each
/// intermediate and the final output limited to `limit` bytes.
pub(crate) fn decode(input: &[u8], stages: &[Stage], limit: usize) -> Result<Vec<u8>, Failure> {
    run(input, stages, limit, true).map(|output| output.bytes)
}

/// The decoded size of `input`, never smaller than what `hayro-syntax`
/// produces for the same chain. Predictors are skipped: they never enlarge
/// the data.
pub(crate) fn decoded_len(input: &[u8], stages: &[Stage], limit: usize) -> Result<usize, Failure> {
    run(input, stages, limit, false).map(|output| output.len())
}

fn run(input: &[u8], stages: &[Stage], limit: usize, predict: bool) -> Result<Output, Failure> {
    if stages.iter().any(|s| s.codec == Codec::Image) {
        return Err(Failure::Unsupported);
    }
    let mut data: Option<Output> = None;
    for (index, stage) in stages.iter().enumerate() {
        let current = data.as_ref().map_or(input, |d| d.bytes.as_slice());
        // When only the size matters, the last stage keeps just a window.
        let keep = predict || index + 1 < stages.len();
        let mut next = match stage.codec {
            Codec::Flate => inflate_into(current, Output::new(keep), limit)?,
            Codec::AsciiHex => Output::kept(ascii_hex(current)),
            Codec::Ascii85 => Output::kept(ascii85(current)),
            Codec::Lzw { early_change } => {
                lzw_into(current, early_change, Output::new(keep), limit)?
            }
            Codec::RunLength => run_length_into(current, Output::new(keep), limit)?,
            Codec::Identity | Codec::Image => Output::kept(current.to_vec()),
        };
        if predict {
            next = match stage.predictor {
                Predictor::None => next,
                Predictor::Png { bytes_per_pixel, row_len } => {
                    Output::kept(png(&next.bytes, bytes_per_pixel, row_len))
                }
                Predictor::Unsupported => return Err(Failure::Unsupported),
            };
        }
        data = Some(next);
    }
    let data = data.unwrap_or_else(|| Output::kept(input.to_vec()));
    if data.len() > limit { Err(Failure::TooLarge) } else { Ok(data) }
}

/// Decoder output that is either kept completely or, when only its size is
/// needed, reduced to the last [`WINDOW`] bytes (the farthest a DEFLATE
/// back-reference can reach), so that measuring costs constant memory.
struct Output {
    bytes: Vec<u8>,
    /// Bytes discarded from the front.
    dropped: usize,
    keep: bool,
}

/// DEFLATE's maximal back-reference distance.
const WINDOW: usize = 32 * 1024;
/// Size at which a measuring output discards all but the window.
const SPILL: usize = 1024 * 1024;

impl Output {
    fn new(keep: bool) -> Self {
        Self { bytes: Vec::new(), dropped: 0, keep }
    }

    fn kept(bytes: Vec<u8>) -> Self {
        Self { bytes, dropped: 0, keep: true }
    }

    /// Total number of bytes produced.
    fn len(&self) -> usize {
        self.dropped + self.bytes.len()
    }

    /// Checks the limit and, when measuring, discards old bytes.
    fn check(&mut self, limit: usize) -> Result<(), Failure> {
        if self.len() > limit {
            return Err(Failure::TooLarge);
        }
        if !self.keep && self.bytes.len() > SPILL {
            let excess = self.bytes.len() - WINDOW;
            self.bytes.drain(..excess);
            self.dropped += excess;
        }
        Ok(())
    }
}

/// Least-significant-bit-first reader over DEFLATE data.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buffer: u32,
    count: u8,
}

impl Bits<'_> {
    fn byte(&mut self) -> Option<u8> {
        let byte = self.data.get(self.pos).copied()?;
        self.pos += 1;
        Some(byte)
    }

    fn bits(&mut self, n: u8) -> Option<u32> {
        while self.count < n {
            self.buffer |= u32::from(self.byte()?) << self.count;
            self.count += 8;
        }
        let value = self.buffer & ((1 << n) - 1);
        self.buffer >>= n;
        self.count -= n;
        Some(value)
    }

    fn symbol(&mut self, table: &Huffman) -> Option<u16> {
        while self.count < table.max_len {
            let Some(byte) = self.byte() else { break };
            self.buffer |= u32::from(byte) << self.count;
            self.count += 8;
        }
        let entry = *table.codes.get((self.buffer & ((1 << table.max_len) - 1)) as usize)?;
        let len = u8::try_from(entry >> 16).unwrap_or(0);
        if len < 1 || self.count < len {
            return None;
        }
        self.buffer >>= len;
        self.count -= len;
        u16::try_from(entry & 0xFFFF).ok()
    }
}

/// A canonical Huffman decoding table: entry = `length << 16 | symbol`,
/// indexed by the next `max_len` bits.
struct Huffman {
    codes: Vec<u32>,
    max_len: u8,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Self {
        let max_len = lengths.iter().copied().max().unwrap_or(0).min(15);
        if max_len == 0 {
            return Self { codes: vec![0], max_len: 1 };
        }
        let size = 1usize << max_len;
        let mut codes = vec![0u32; size];
        let mut code = 0u32;
        for len in 1..=max_len {
            for (symbol, _) in lengths.iter().enumerate().filter(|(_, l)| **l == len) {
                let reversed = code.reverse_bits() >> (32 - u32::from(len));
                let entry = u32::from(len) << 16 | u32::try_from(symbol).unwrap_or(0);
                let mut index = reversed as usize;
                while index < size {
                    codes[index] = entry;
                    index += 1 << len;
                }
                code += 1;
            }
            code <<= 1;
        }
        Self { codes, max_len }
    }
}

/// Base length and extra bits of length symbols 257..=285.
const LENGTHS: [(u16, u8); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];

/// Base distance and extra bits of distance symbols 0..=29.
const DISTANCES: [(u16, u8); 30] = [
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 1),
    (7, 1),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 4),
    (49, 4),
    (65, 5),
    (97, 5),
    (129, 6),
    (193, 6),
    (257, 7),
    (385, 7),
    (513, 8),
    (769, 8),
    (1025, 9),
    (1537, 9),
    (2049, 10),
    (3073, 10),
    (4097, 11),
    (6145, 11),
    (8193, 12),
    (12289, 12),
    (16385, 13),
    (24577, 13),
];

/// Order of the code-length code lengths in a dynamic block header.
const CODE_LENGTH_ORDER: [usize; 19] =
    [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// Inflates zlib-wrapped or raw DEFLATE data with `hayro-syntax`'s
/// leniency, failing with [`Failure::TooLarge`] beyond `limit` bytes.
#[cfg(test)]
pub(crate) fn inflate(input: &[u8], limit: usize) -> Result<Vec<u8>, Failure> {
    inflate_into(input, Output::new(true), limit).map(|output| output.bytes)
}

/// [`inflate`] into an [`Output`].
fn inflate_into(input: &[u8], mut out: Output, limit: usize) -> Result<Output, Failure> {
    let body = match input {
        [cmf, flg, rest @ ..]
            if cmf & 0x0F == 8
                && (u16::from(*cmf) << 8 | u16::from(*flg)) % 31 == 0
                && flg & 0x20 == 0 =>
        {
            rest
        }
        _ => input,
    };
    let mut bits = Bits { data: body, pos: 0, buffer: 0, count: 0 };
    let mut last = false;
    while !last && bits.pos < body.len() {
        let Some(header) = bits.bits(3) else { break };
        last = header & 1 != 0;
        let finished = match header >> 1 {
            0 => stored_block(&mut bits, &mut out),
            1 => {
                let mut lit = [8u8; 288];
                lit[144..256].fill(9);
                lit[256..280].fill(7);
                huffman_block(
                    &mut bits,
                    &mut out,
                    &Huffman::new(&lit),
                    &Huffman::new(&[5; 32]),
                    limit,
                )?
            }
            2 => match dynamic_tables(&mut bits) {
                Some((lit, dist)) => huffman_block(&mut bits, &mut out, &lit, &dist, limit)?,
                None => true,
            },
            _ => true,
        };
        out.check(limit)?;
        last |= finished;
    }
    Ok(out)
}

/// Copies a stored block; returns `true` when the input ended.
fn stored_block(bits: &mut Bits<'_>, out: &mut Output) -> bool {
    // Like pdf.js, the remaining buffered bits are discarded.
    bits.buffer = 0;
    bits.count = 0;
    let mut header = [0u8; 4];
    for slot in &mut header {
        let Some(byte) = bits.byte() else { return true };
        *slot = byte;
    }
    let len = usize::from(u16::from_le_bytes([header[0], header[1]]));
    if len == 0 {
        return bits.pos >= bits.data.len();
    }
    let available = bits.data.get(bits.pos..).unwrap_or_default();
    let take = len.min(available.len());
    out.bytes.extend_from_slice(available.get(..take).unwrap_or_default());
    bits.pos += take;
    take < len
}

/// Decodes one Huffman-coded block; returns `true` when decoding must stop.
fn huffman_block(
    bits: &mut Bits<'_>,
    out: &mut Output,
    literals: &Huffman,
    distances: &Huffman,
    limit: usize,
) -> Result<bool, Failure> {
    loop {
        let Some(symbol) = bits.symbol(literals) else { return Ok(true) };
        match symbol {
            0..=255 => out.bytes.push(u8::try_from(symbol).unwrap_or(0)),
            256 => return Ok(false),
            _ => {
                let (base, extra) =
                    LENGTHS.get(usize::from(symbol - 257)).copied().unwrap_or((0, 0));
                let Some(extra_len) = bits.bits(extra) else { return Ok(true) };
                let length = usize::from(base) + extra_len as usize;
                let Some(code) = bits.symbol(distances) else { return Ok(true) };
                let Some(&(base, extra)) = DISTANCES.get(usize::from(code)) else {
                    return Ok(true);
                };
                let Some(extra_dist) = bits.bits(extra) else { return Ok(true) };
                let distance = usize::from(base) + extra_dist as usize;
                // A reference before the start of the output copies nothing.
                // Otherwise it lies within the kept window.
                if distance <= out.len()
                    && let Some(start) = out.bytes.len().checked_sub(distance)
                {
                    if length <= distance {
                        out.bytes.extend_from_within(start..start + length);
                    } else {
                        for i in 0..length {
                            out.bytes.push(out.bytes[start + i]);
                        }
                    }
                }
            }
        }
        out.check(limit)?;
    }
}

/// Reads the code tables of a dynamic block.
fn dynamic_tables(bits: &mut Bits<'_>) -> Option<(Huffman, Huffman)> {
    let literal_count = bits.bits(5)? as usize + 257;
    let distance_count = bits.bits(5)? as usize + 1;
    let code_length_count = bits.bits(4)? as usize + 4;
    let mut code_length_lengths = [0u8; 19];
    for &index in CODE_LENGTH_ORDER.iter().take(code_length_count) {
        code_length_lengths[index] = u8::try_from(bits.bits(3)?).ok()?;
    }
    let code_lengths = Huffman::new(&code_length_lengths);
    let total = literal_count + distance_count;
    let mut lengths = vec![0u8; total];
    let mut i = 0;
    while i < total {
        let (value, repeat) = match bits.symbol(&code_lengths)? {
            symbol @ 0..=15 => (u8::try_from(symbol).ok()?, 1),
            16 => (if i > 0 { lengths[i - 1] } else { 0 }, bits.bits(2)? as usize + 3),
            17 => (0, bits.bits(3)? as usize + 3),
            18 => (0, bits.bits(7)? as usize + 11),
            _ => return None,
        };
        let end = (i + repeat).min(total);
        lengths[i..end].fill(value);
        i = end;
    }
    Some((Huffman::new(&lengths[..literal_count]), Huffman::new(&lengths[literal_count..])))
}

/// Decodes `ASCIIHexDecode` data; non-hex bytes are skipped and `>` ends it.
pub(crate) fn ascii_hex(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut high: Option<u8> = None;
    for &byte in data {
        if byte == b'>' {
            break;
        }
        let Some(nibble) = hex_value(byte) else { continue };
        match high.take() {
            Some(h) => out.push(h << 4 | nibble),
            None => high = Some(nibble),
        }
    }
    if let Some(h) = high {
        out.push(h << 4);
    }
    out
}

/// The value of an ASCII hexadecimal digit.
pub(crate) fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes `ASCII85Decode` data; whitespace and invalid bytes are skipped
/// and `~` ends it.
pub(crate) fn ascii85(data: &[u8]) -> Vec<u8> {
    let data = data.strip_prefix(b"<~").unwrap_or(data);
    let mut out = Vec::with_capacity(data.len() / 5 * 4 + 4);
    let mut group = [0u8; 5];
    let mut len = 0usize;
    for &byte in data {
        match byte {
            b'~' => break,
            b'z' if len == 0 => out.extend_from_slice(&[0; 4]),
            b'!'..=b'u' => {
                group[len] = byte - b'!';
                len += 1;
                if len == 5 {
                    out.extend_from_slice(&ascii85_group(group));
                    len = 0;
                }
            }
            _ => {}
        }
    }
    if len > 1 {
        group[len..].fill(b'u' - b'!');
        out.extend_from_slice(ascii85_group(group).get(..len - 1).unwrap_or_default());
    }
    out
}

/// Converts five base-85 digits to four bytes (wrapping on invalid input).
fn ascii85_group(digits: [u8; 5]) -> [u8; 4] {
    let value = digits.iter().fold(0u32, |acc, &d| acc.wrapping_mul(85).wrapping_add(u32::from(d)));
    value.to_be_bytes()
}

/// Decodes `RunLengthDecode` data.
#[cfg(test)]
pub(crate) fn run_length(data: &[u8], limit: usize) -> Result<Vec<u8>, Failure> {
    run_length_into(data, Output::new(true), limit).map(|output| output.bytes)
}

fn run_length_into(data: &[u8], mut out: Output, limit: usize) -> Result<Output, Failure> {
    let mut rest = data;
    while let [length, tail @ ..] = rest {
        match *length {
            128 => break,
            literal @ 0..=127 => {
                let take = (usize::from(literal) + 1).min(tail.len());
                out.bytes.extend_from_slice(tail.get(..take).unwrap_or_default());
                rest = tail.get(take..).unwrap_or_default();
            }
            repeat => {
                let Some((&byte, tail)) = tail.split_first() else { break };
                out.bytes.resize(out.bytes.len() + 257 - usize::from(repeat), byte);
                rest = tail;
            }
        }
        out.check(limit)?;
    }
    Ok(out)
}

/// Decodes `LZWDecode` data with the code-width rules of `hayro-syntax`.
#[cfg(test)]
pub(crate) fn lzw(data: &[u8], early_change: bool, limit: usize) -> Result<Vec<u8>, Failure> {
    lzw_into(data, early_change, Output::new(true), limit).map(|output| output.bytes)
}

fn lzw_into(
    data: &[u8],
    early_change: bool,
    mut out: Output,
    limit: usize,
) -> Result<Output, Failure> {
    const CLEAR: usize = 256;
    const END: usize = 257;
    const FIRST_FREE: usize = 258;
    const MAX_ENTRIES: usize = 4096;
    // Table entries are byte ranges of `arena`; single bytes come first.
    let mut arena: Vec<u8> = (0..=255).collect();
    let mut entries: Vec<(usize, usize)> = (0..256).map(|i| (i, 1)).collect();
    entries.extend([(0, 0), (0, 0)]);
    let width = |len: usize| match len + usize::from(early_change) {
        2048.. => 12,
        1024.. => 11,
        512.. => 10,
        _ => 9,
    };
    let mut bit_pos = 0usize;
    let total_bits = data.len().saturating_mul(8);
    let mut previous: Option<usize> = None;
    let mut code_width = 9;
    while bit_pos + code_width <= total_bits {
        let mut code = 0usize;
        for i in bit_pos..bit_pos + code_width {
            let bit = data.get(i / 8).map_or(0, |byte| byte >> (7 - i % 8) & 1);
            code = code << 1 | usize::from(bit);
        }
        bit_pos += code_width;
        match code {
            CLEAR => {
                entries.truncate(FIRST_FREE);
                arena.truncate(256);
                previous = None;
            }
            END => break,
            code if code < entries.len() => {
                let (start, len) = entries[code];
                let first = arena[start];
                out.bytes.extend_from_slice(&arena[start..start + len]);
                if let Some(prev) = previous
                    && entries.len() < MAX_ENTRIES
                {
                    push_entry(&mut arena, &mut entries, prev, first);
                }
            }
            code if code == entries.len() && entries.len() < MAX_ENTRIES => {
                let Some(prev) = previous else { break };
                let first = arena[entries[prev].0];
                push_entry(&mut arena, &mut entries, prev, first);
                let (start, len) = entries[code];
                out.bytes.extend_from_slice(&arena[start..start + len]);
            }
            _ => break,
        }
        out.check(limit)?;
        if code != CLEAR {
            previous = Some(code);
        }
        code_width = width(entries.len());
    }
    Ok(out)
}

/// Appends the entry "`prev` followed by `byte`" to an LZW table.
fn push_entry(arena: &mut Vec<u8>, entries: &mut Vec<(usize, usize)>, prev: usize, byte: u8) {
    let (start, len) = entries[prev];
    let new_start = arena.len();
    arena.extend_from_within(start..start + len);
    arena.push(byte);
    entries.push((new_start, len + 1));
}

/// Reverses PNG row filters; a trailing partial row is dropped.
fn png(data: &[u8], bytes_per_pixel: usize, row_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut previous = vec![0u8; row_len];
    for row in data.chunks_exact(row_len + 1) {
        let (kind, row) = (row[0], &row[1..]);
        let start = out.len();
        for (i, &byte) in row.iter().enumerate() {
            let left = if i >= bytes_per_pixel { out[start + i - bytes_per_pixel] } else { 0 };
            let up = previous[i];
            let up_left = if i >= bytes_per_pixel { previous[i - bytes_per_pixel] } else { 0 };
            let predicted = match kind {
                1 => left,
                2 => up,
                3 => u8::try_from(u16::midpoint(u16::from(left), u16::from(up))).unwrap_or(0),
                4 => paeth(left, up, up_left),
                _ => 0,
            };
            out.push(byte.wrapping_add(predicted));
        }
        previous.copy_from_slice(&out[start..]);
    }
    out
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) =
        ((p - i16::from(a)).abs(), (p - i16::from(b)).abs(), (p - i16::from(c)).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
pub(crate) mod tests {
    use super::*;

    fn unhex(parts: &[&str]) -> Vec<u8> {
        let hex: String = parts.concat();
        (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
    }

    /// Least-significant-bit-first writer for hand-made DEFLATE data.
    struct BitWriter {
        bytes: Vec<u8>,
        bits: usize,
    }

    impl BitWriter {
        fn put(&mut self, value: u32, count: usize) {
            for i in 0..count {
                if self.bits.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                let last = self.bytes.len() - 1;
                self.bytes[last] |= u8::from(value >> i & 1 == 1) << (self.bits % 8);
                self.bits += 1;
            }
        }

        /// Writes a Huffman code, most significant bit first.
        fn code(&mut self, code: u32, len: usize) {
            for i in (0..len).rev() {
                self.put(code >> i & 1, 1);
            }
        }
    }

    /// A zlib stream of `len` zero bytes using fixed Huffman codes:
    /// a literal followed by length-258, distance-1 matches (13 bits each).
    pub(crate) fn zero_bomb(len: usize) -> Vec<u8> {
        let mut w = BitWriter { bytes: vec![0x78, 0x01], bits: 16 };
        w.put(1, 1);
        w.put(1, 2);
        w.code(0x30, 8);
        let mut written = 1;
        while written + 258 <= len {
            w.code(0xC5, 8);
            w.code(0, 5);
            written += 258;
        }
        while written < len {
            w.code(0x30, 8);
            written += 1;
        }
        w.code(0, 7);
        w.bytes
    }

    const FIXED: &[&str] = &[
        "78daf3cc2bcbcf4c4e5530323032d335303031b25208cf4c494f2d517054503052503034d0333000b240149727cd14",
        "0300e43d1fed",
    ];

    const DYNAMIC: &[&str] = &[
        "78da3d95011683300843cf4ae0fe6790fc50dfdca62d85040256a947ea564dcf94f633f27f79a77775977b176493fddb",
        "4bbbd8acad65edbaad6cb677b69bda4d16bdd07bad9ff5b5cf9a997df4bd8f6e845d77cc627f0f71b74ed76e9fd65313",
        "7251ee1d2ed71921bd5a7e24ccbaad06baf7d7fb7aa980df2787cf174f50f19e59549304637750b30d287b885f18acb7",
        "c639bb312d1c1849b36f8386fb98ba19db7d70e10a8e903577d3858a497480cc408214437b5ca1fc906e3e2e0db07d6a",
        "2318d77e7cb94a450175290f90bdbb728dc1160925c54e8b2980b87cc60c6476246828694a44de87d424f273e4409c6b",
        "50ccf1763a9c0311169f32226bc77e2bf772b52c1e0563535c3b5c5f9292391f3600c5d4b46c58270ce3306183a4a4cd",
        "2fb29dc8947de31fd2a83929a4a8113451e7827622fa80227b431abd1a45a985904bf18bffa263e82ba2a03f07574447",
        "d325710dd3c88b788850e90c5b3982f356f0a2f1106cd8d703e53447c1fce948e09d4ea4f2d3d174f23f490ecd708aab",
        "0010a5bcddb92a0fa24275a2299017f546176f9870b611276d466ee80ec43169dd7917996e26ceb57b83ee346c8ee86b",
        "a6aff806227ace09aed743a81cc1639db2471834059b16251916409bea5fcb337102c45a61823083fe8ca05f6a42bcb8",
        "54a6490522142b65cf180c10bd46ca84220fb70097972445e546a87f5e31d8942aa50608f246f79c4c00c292731894b4",
        "7208df08ac48143ab6a36ecc18e67b0a8f299a678a42bbe3951a85af26e319f37ac3300f24bdcffa8494778ddb5940ea",
        "ab4cdd5861669c5e110ca8d3cce813e1e6d5a14cf84ea92a3819ae08489419b95b2d19710c1aef44fb09d6e05174e0ba",
        "22eecc8e346eff03fce6683309c5be3581ab227979212af8279525e630b17077c2ca704116bade4b03cfb34ab9c4e0a2",
        "2bf226ee53eb7bb15ae3f501d15a01a4",
    ];

    /// The 2000-byte text compressed in [`DYNAMIC`].
    fn dynamic_text() -> Vec<u8> {
        let mut x: u32 = 12345;
        (0..2000)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345) & 0x7FFF_FFFF;
                b"abcd"[(x >> 16 & 3) as usize]
            })
            .collect()
    }

    #[test]
    fn inflates_fixed_and_dynamic_blocks() {
        let text = b"Invoice 2026-0042: Widget A  2  10.00  20.00\n".repeat(3);
        assert_eq!(inflate(&unhex(FIXED), 1 << 20).unwrap(), text);
        let dynamic = unhex(DYNAMIC);
        assert_eq!(dynamic[2] >> 1 & 3, 2, "the sample uses a dynamic block");
        assert_eq!(inflate(&dynamic, 1 << 20).unwrap(), dynamic_text());
        // Raw DEFLATE without the zlib header decodes the same.
        assert_eq!(inflate(&dynamic[2..], 1 << 20).unwrap(), dynamic_text());
        // Truncation keeps the intact prefix.
        let partial = inflate(&dynamic[..dynamic.len() / 2], 1 << 20).unwrap();
        assert!(!partial.is_empty() && dynamic_text().starts_with(&partial));
    }

    #[test]
    fn mirrors_the_parsers_leniency() {
        // A stored block whose NLEN does not match is still copied.
        let stored = [0x78, 0x01, 0x01, 3, 0, 0, 0, b'a', b'b', b'c'];
        assert_eq!(inflate(&stored, 100).unwrap(), b"abc");
        // A back-reference before the start of the output copies nothing.
        let mut w = BitWriter { bytes: Vec::new(), bits: 0 };
        w.put(1, 1);
        w.put(1, 2);
        w.code(0xC5, 8);
        w.code(0, 5);
        w.code(0x30 + u32::from(b'x'), 8);
        w.code(0, 7);
        assert_eq!(inflate(&w.bytes, 100).unwrap(), b"x");
    }

    #[test]
    fn caps_and_measures_bombs_in_constant_memory() {
        let bomb = zero_bomb(8 << 20);
        assert!(bomb.len() < 64 * 1024);
        assert_eq!(inflate(&bomb, 1 << 20), Err(Failure::TooLarge));
        let flate = [Stage { codec: Codec::Flate, predictor: Predictor::None }];
        assert_eq!(decoded_len(&bomb, &flate, 16 << 20), Ok(8 << 20));
        assert_eq!(decoded_len(&bomb, &flate, 1 << 20), Err(Failure::TooLarge));
        let mut output = Output::new(false);
        output.bytes.resize(SPILL + 1, 0);
        output.check(usize::MAX).unwrap();
        assert_eq!((output.bytes.len(), output.len()), (WINDOW, SPILL + 1));
    }

    #[test]
    fn decodes_filter_chains() {
        let bomb = zero_bomb(4096);
        let hex: Vec<u8> = bomb.iter().flat_map(|b| format!("{b:02x} ").into_bytes()).collect();
        let stages = [
            Stage { codec: Codec::AsciiHex, predictor: Predictor::None },
            Stage { codec: Codec::Flate, predictor: Predictor::None },
        ];
        assert_eq!(decode(&hex, &stages, 1 << 20).unwrap(), vec![0; 4096]);
        assert_eq!(decoded_len(&hex, &stages, 100), Err(Failure::TooLarge));
        let image = [Stage { codec: Codec::Image, predictor: Predictor::None }];
        assert_eq!(decode(b"x", &image, 10), Err(Failure::Unsupported));
        let tiff = [Stage { codec: Codec::Identity, predictor: Predictor::new(2, 1, 8, 1) }];
        assert_eq!(decode(b"x", &tiff, 10), Err(Failure::Unsupported));
    }

    #[test]
    fn decodes_lzw() {
        // The example of ISO 32000-2, 7.4.4.2.
        let encoded = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        assert_eq!(lzw(&encoded, true, 100).unwrap(), b"-----A---B");
        assert_eq!(lzw(&encoded, true, 5), Err(Failure::TooLarge));
        assert_eq!(lzw(&[0xFF, 0xFF], true, 100).unwrap(), b"");
    }

    #[test]
    fn reverses_png_predictors() {
        // Two rows of three bytes: "None" then "Up".
        let data = [0, 1, 2, 3, 2, 1, 1, 1];
        let stage = [Stage { codec: Codec::Identity, predictor: Predictor::new(12, 1, 8, 3) }];
        assert_eq!(decode(&data, &stage, 100).unwrap(), [1, 2, 3, 2, 3, 4]);
        assert_eq!(png(&[1, 5, 1, 4, 3, 3, 3], 1, 3), [5, 6, 10]);
        assert_eq!(paeth(10, 20, 15), 15);
    }

    #[test]
    fn decodes_ascii_and_run_length_filters() {
        assert_eq!(ascii_hex(b"48 65 6c6C 6>"), b"Hel\x6c\x60");
        assert_eq!(ascii85(b"<~87cURD]i,\"Ebo80~>"), b"Hello World!");
        assert_eq!(ascii85(b"z!!~>"), [0, 0, 0, 0, 0]);
        assert_eq!(run_length(&[2, b'a', b'b', b'c', 254, b'x', 128, 9], 100).unwrap(), b"abcxxx");
        assert_eq!(run_length(&[129, b'x'], 10), Err(Failure::TooLarge));
        assert_eq!(run_length(&[5, b'a'], 10).unwrap(), b"a");
        assert_eq!(Codec::from_name(b"Fl"), Some(Codec::Flate));
        assert_eq!(Codec::from_name(b"Unknown"), None);
    }
}
