//! Fonts, reduced to what text extraction needs: how a shown string splits
//! into character codes, each code's advance width, and each code's Unicode
//! text.
//!
//! Glyph outlines are never parsed. Unicode comes from, in order of
//! preference: the font's `ToUnicode` `CMap`; for simple fonts the
//! `/Differences` glyph names and the base encoding; for composite fonts
//! with a predefined `UCS2`/`UTF16` `CMap` the code itself, and for CID fonts
//! of Adobe's CJK collections without a `ToUnicode` `CMap` (Quartz writes
//! those) the ASCII block of the collection. Widths come from
//! `/Widths` (`/W` and `/DW` for composite fonts), falling back to built-in
//! metrics of the standard fonts. All text is cleaned by
//! [`push_clean_char`] when the font is loaded, so the per-glyph path only
//! copies bytes.

mod cmap;
mod encoding;
mod metrics;

use hayro_syntax::object::{Array, Dict, Name, Object, Stream};

use crate::text::push_clean_char;
use cmap::CMap;
use encoding::{BaseEncoding, push_glyph_name};
use metrics::{DEFAULT_WIDTH, StandardMetrics};

/// Cap on the `/Differences` items read.
const MAX_DIFFERENCES: usize = 2048;
/// Cap on the `/W` ranges kept for a composite font.
const MAX_WIDTH_RANGES: usize = 1 << 16;

/// A loaded font.
#[derive(Debug)]
pub(crate) struct Font {
    kind: Kind,
    to_unicode: Option<CMap>,
    /// Converts widths from glyph units to text-space units (1/1000 except
    /// for Type 3 fonts, whose `FontMatrix` decides).
    width_scale: f32,
    /// The font's em size relative to the font size set with `Tf`.
    size_scale: f32,
    /// Typical advance of one character in glyph units (the mean of the
    /// widths the font declares), used where a glyph's own width is unknown.
    typical_width: f32,
}

#[derive(Debug)]
enum Kind {
    /// One-byte codes with per-code tables.
    Simple {
        widths: Box<[f32; 256]>,
        /// Whether `widths[code]` was declared by the font (or comes from
        /// standard metrics) rather than defaulted.
        known: Box<[bool; 256]>,
        /// Byte range in `text` per code.
        spans: Box<[(u32, u32); 256]>,
        text: String,
    },
    /// Multi-byte codes of a `Type0` font.
    Composite {
        encoding: CodeMap,
        default_width: f32,
        /// Whether `/DW` was given (otherwise the default 1000 applies).
        default_declared: bool,
        /// `(first CID, last CID, width)`, sorted by first CID.
        widths: Vec<(u32, u32, f32)>,
        /// The CIDs follow one of Adobe's CJK character collections, whose
        /// CIDs 1–95 are the printable ASCII characters.
        adobe_cjk: bool,
    },
}

/// How a composite font's bytes become codes and CIDs.
#[derive(Debug)]
enum CodeMap {
    /// `Identity-H`/`-V` (and unknown predefined CMaps): two-byte codes that
    /// are their own CIDs.
    Identity,
    /// Predefined Unicode `CMaps` (`UniJIS-UCS2-H`, …): two-byte codes that are
    /// UTF-16 code units.
    Ucs2,
    /// An embedded `CMap` stream.
    Embedded(CMap),
}

impl Font {
    /// Loads a font from its dictionary. Missing or broken entries degrade
    /// to defaults; `decode` decodes the embedded `CMap` streams (it returns
    /// `Ok(None)` for streams it cannot decode).
    ///
    /// # Errors
    ///
    /// Whatever `decode` fails with (budget exhaustion, cancellation).
    pub(crate) fn load<E>(
        dict: &Dict<'_>,
        decode: &mut impl FnMut(&Stream<'_>) -> Result<Option<Vec<u8>>, E>,
    ) -> Result<Self, E> {
        let to_unicode = match dict.get::<Stream<'_>>("ToUnicode") {
            Some(stream) => {
                decode(&stream)?.map(|data| CMap::parse(&data)).filter(CMap::has_unicode)
            }
            None => None,
        };
        let subtype = dict.get::<Name<'_>>("Subtype");
        let mut font = if subtype.as_deref() == Some(b"Type0") {
            let kind = load_composite(dict, decode)?;
            let typical_width = match &kind {
                Kind::Composite { widths, default_width, .. } => {
                    mean(widths.iter().map(|w| w.2)).unwrap_or(*default_width)
                }
                Kind::Simple { .. } => DEFAULT_WIDTH,
            };
            Self { kind, to_unicode, width_scale: 0.001, size_scale: 1.0, typical_width }
        } else {
            load_simple(dict, subtype.as_deref(), to_unicode)
        };
        if !font.size_scale.is_finite() || font.size_scale <= 0.0 {
            font.size_scale = 1.0;
        }
        if !font.typical_width.is_finite() || font.typical_width <= 0.0 {
            font.typical_width = DEFAULT_WIDTH;
        }
        Ok(font)
    }

    /// The font used when a content stream shows text without a valid font:
    /// `WinAnsi` encoding and a uniform default width.
    pub(crate) fn fallback() -> Self {
        load_simple(&Dict::empty(), None, None)
    }

    /// Splits the next character code off `bytes`: returns the code and the
    /// number of bytes it occupies (at least one for non-empty input).
    pub(crate) fn next_code(&self, bytes: &[u8]) -> (u32, usize) {
        match &self.kind {
            Kind::Composite { encoding: CodeMap::Embedded(cmap), .. } => cmap.next_code(bytes),
            Kind::Composite { .. } => match bytes {
                [high, low, ..] => (u32::from(*high) << 8 | u32::from(*low), 2),
                [single] => (u32::from(*single), 1),
                [] => (0, 0),
            },
            Kind::Simple { .. } => bytes.first().map_or((0, 0), |&b| (u32::from(b), 1)),
        }
    }

    /// Whether `code` is the single-byte code 32, the only code that word
    /// spacing (`Tw`) applies to.
    pub(crate) fn is_word_space(code: u32, len: usize) -> bool {
        code == 32 && len == 1
    }

    /// Advance width of `code` in text-space units per unit of font size,
    /// as a PDF viewer positions glyphs, and whether the font actually
    /// declares a usable (non-zero) width for it. Undeclared widths are the
    /// font's `/MissingWidth` (default 0) or `/DW` (default 1000), exactly as
    /// viewers use them, so positions match the rendered page.
    pub(crate) fn width(&self, code: u32) -> (f32, bool) {
        let (glyph_units, known) = match &self.kind {
            Kind::Simple { widths, known, .. } => {
                let index = usize::try_from(code).unwrap_or(usize::MAX);
                (
                    widths.get(index).copied().unwrap_or(0.0),
                    known.get(index).copied().unwrap_or(false),
                )
            }
            Kind::Composite { encoding, default_width, default_declared, widths, .. } => {
                let listed = encoding.cid(code).and_then(|cid| {
                    let index = widths.partition_point(|w| w.0 <= cid);
                    let &(_, last, width) = widths.get(index.checked_sub(1)?)?;
                    (cid <= last).then_some(width)
                });
                match listed {
                    Some(width) => (width, width > 0.0),
                    None => (*default_width, *default_declared && *default_width > 0.0),
                }
            }
        };
        (glyph_units * self.width_scale, known)
    }

    /// The font's typical advance of one character, in text-space units per
    /// unit of font size: a stand-in for glyphs whose width is unknown.
    pub(crate) fn typical_width(&self) -> f32 {
        self.typical_width * self.width_scale.abs()
    }

    /// The font's em size relative to the `Tf` font size.
    pub(crate) fn size_scale(&self) -> f32 {
        self.size_scale
    }

    /// Appends the (cleaned) Unicode text of `code` to `out`.
    pub(crate) fn push_text(&self, code: u32, out: &mut String) {
        if let Some(cmap) = &self.to_unicode
            && cmap.push_unicode(code, out)
        {
            return;
        }
        match &self.kind {
            Kind::Simple { spans, text, .. } => {
                let span = usize::try_from(code).ok().and_then(|i| spans.get(i));
                if let Some(&(start, end)) = span {
                    let range =
                        usize::try_from(start).unwrap_or(0)..usize::try_from(end).unwrap_or(0);
                    out.push_str(text.get(range).unwrap_or_default());
                }
            }
            Kind::Composite { encoding: CodeMap::Ucs2, .. } => {
                if let Some(c) = u16::try_from(code).ok().and_then(|u| char::from_u32(u32::from(u)))
                {
                    push_clean_char(out, c);
                }
            }
            Kind::Composite { encoding, adobe_cjk: true, .. } => {
                let ascii = encoding.cid(code).filter(|cid| (1..=95).contains(cid));
                if let Some(c) = ascii.and_then(|cid| char::from_u32(cid + 31)) {
                    out.push(c);
                }
            }
            Kind::Composite { .. } => {}
        }
    }
}

impl CodeMap {
    /// The CID selected by `code`, when known.
    fn cid(&self, code: u32) -> Option<u32> {
        match self {
            Self::Identity => Some(code),
            Self::Ucs2 => None,
            Self::Embedded(cmap) => cmap.cid(code),
        }
    }
}

/// The font name without a subset tag such as `ABCDEF+`.
fn base_font_name<'a>(name: Option<&'a Name<'_>>) -> &'a str {
    let name = name.map_or("", |n| n.as_str());
    match name.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) => rest,
        _ => name,
    }
}

/// Reads a number-or-reference array element as `f32`.
fn number(object: &Object<'_>) -> Option<f32> {
    match object {
        Object::Number(n) => Some(n.as_f32()),
        _ => None,
    }
}

/// Loads a Type 1, TrueType or Type 3 font (anything that is not Type 0).
fn load_simple(dict: &Dict<'_>, subtype: Option<&[u8]>, to_unicode: Option<CMap>) -> Font {
    let base_name_object = dict.get::<Name<'_>>("BaseFont");
    let base_name = base_font_name(base_name_object.as_ref());
    let descriptor = dict.get::<Dict<'_>>("FontDescriptor").unwrap_or_default();
    let is_type3 = subtype == Some(b"Type3");

    // Unicode text per code: base encoding, then `/Differences`.
    let (named_base, differences) = match dict.get::<Object<'_>>("Encoding") {
        Some(Object::Name(name)) => (BaseEncoding::from_name(&name), None),
        Some(Object::Dict(encoding)) => (
            encoding.get::<Name<'_>>("BaseEncoding").and_then(|n| BaseEncoding::from_name(&n)),
            encoding.get::<Array<'_>>("Differences"),
        ),
        _ => (None, None),
    };
    let symbolic_name = ["Symbol", "ZapfDingbats", "Wingdings", "Webdings"]
        .iter()
        .any(|prefix| base_name.starts_with(prefix));
    let base = named_base.or(match subtype {
        _ if symbolic_name => None,
        Some(b"TrueType") | None => Some(BaseEncoding::WinAnsi),
        _ => Some(BaseEncoding::Standard),
    });
    let mut text = String::new();
    let mut spans = Box::new([(0u32, 0u32); 256]);
    let mut chars: [Option<char>; 256] = [None; 256];
    if let Some(base) = base {
        for (code, slot) in chars.iter_mut().enumerate() {
            *slot = u8::try_from(code).ok().and_then(|c| base.char(c));
            if let Some(c) = slot {
                set_span(&mut spans, code, &mut text, c.encode_utf8(&mut [0; 4]));
            }
        }
    }
    if let Some(differences) = differences {
        let mut code = 0usize;
        let mut resolved = String::new();
        // Real arrays hold at most 256 names plus code numbers.
        for item in differences.iter::<Object<'_>>().take(MAX_DIFFERENCES) {
            match item {
                Object::Number(n) => code = usize::try_from(n.as_i64()).unwrap_or(usize::MAX),
                Object::Name(name) if code < 256 => {
                    resolved.clear();
                    if push_glyph_name(&name, &mut resolved) {
                        set_span(&mut spans, code, &mut text, &resolved);
                        if let Some(slot) = chars.get_mut(code) {
                            *slot = resolved.chars().next();
                        }
                    }
                    code += 1;
                }
                _ => code = code.saturating_add(1),
            }
        }
    }

    // Widths in glyph units. With a `/Widths` array, codes it does not
    // cover use `/MissingWidth` (default 0), as in viewers; without one, the
    // standard-14 metrics apply, or a default for non-standard fonts.
    let mut widths = Box::new([0f32; 256]);
    let mut known = Box::new([false; 256]);
    if let Some(array) = dict.get::<Array<'_>>("Widths") {
        let missing =
            descriptor.get::<f32>("MissingWidth").filter(|w| w.is_finite()).unwrap_or(0.0);
        widths.fill(missing);
        let first = dict.get::<i64>("FirstChar").unwrap_or(0);
        for (offset, item) in array.iter::<Object<'_>>().enumerate().take(256) {
            let code = i64::try_from(offset).ok().and_then(|o| o.checked_add(first));
            let Some(code) = code.and_then(|c| usize::try_from(c).ok()).filter(|c| *c < 256) else {
                continue;
            };
            if let Some(width) = number(&item).filter(|w| w.is_finite()) {
                widths[code] = width;
                known[code] = width > 0.0;
            }
        }
    } else if let Some(metrics) = StandardMetrics::for_font(base_name) {
        for ((slot, flag), c) in widths.iter_mut().zip(known.iter_mut()).zip(chars) {
            *slot = metrics.width(c.unwrap_or('o'));
            *flag = true;
        }
    } else {
        widths.fill(DEFAULT_WIDTH);
    }
    let typical_width = mean(widths.iter().zip(known.iter()).filter(|(_, k)| **k).map(|(w, _)| *w))
        .unwrap_or(DEFAULT_WIDTH);

    let (width_scale, size_scale) = if is_type3 {
        let matrix: Vec<f32> = dict
            .get::<Array<'_>>("FontMatrix")
            .map(|m| m.iter::<Object<'_>>().filter_map(|o| number(&o)).collect())
            .unwrap_or_default();
        let width_scale =
            matrix.first().copied().filter(|a| a.is_finite() && *a != 0.0).unwrap_or(0.001);
        // Type 3 glyph space has no defined em; assume the usual ratio of
        // average advance to em size (one half).
        let size_scale = (typical_width * width_scale.abs() * 2.0).clamp(0.01, 100.0);
        (width_scale, size_scale)
    } else {
        (0.001, 1.0)
    };

    Font {
        kind: Kind::Simple { widths, known, spans, text },
        to_unicode,
        width_scale,
        size_scale,
        typical_width,
    }
}

/// The mean of the positive values, if there are any.
fn mean(values: impl Iterator<Item = f32>) -> Option<f32> {
    let (sum, count) = values
        .filter(|v| *v > 0.0 && v.is_finite())
        .fold((0.0f32, 0.0f32), |(s, n), v| (s + v, n + 1.0));
    (count > 0.0).then(|| sum / count)
}

/// Appends the cleaned `raw` text to `text` and points `code`'s span at it.
fn set_span(spans: &mut [(u32, u32); 256], code: usize, text: &mut String, raw: &str) {
    let start = u32::try_from(text.len()).unwrap_or(u32::MAX);
    raw.chars().for_each(|c| push_clean_char(text, c));
    let end = u32::try_from(text.len()).unwrap_or(u32::MAX);
    if let Some(span) = spans.get_mut(code) {
        *span = (start, end);
    }
}

/// Loads the encoding and widths of a Type 0 font.
fn load_composite<E>(
    dict: &Dict<'_>,
    decode: &mut impl FnMut(&Stream<'_>) -> Result<Option<Vec<u8>>, E>,
) -> Result<Kind, E> {
    let encoding = match dict.get::<Object<'_>>("Encoding") {
        Some(Object::Name(name)) => {
            let name = name.as_str();
            if ["UCS2-H", "UCS2-V", "UTF16-H", "UTF16-V"].iter().any(|s| name.ends_with(s)) {
                CodeMap::Ucs2
            } else {
                CodeMap::Identity
            }
        }
        Some(Object::Stream(stream)) => decode(&stream)?
            .map(|data| CMap::parse(&data))
            .filter(CMap::has_codespaces)
            .map_or(CodeMap::Identity, CodeMap::Embedded),
        _ => CodeMap::Identity,
    };
    let descendant = dict
        .get::<Array<'_>>("DescendantFonts")
        .and_then(|fonts| fonts.iter::<Dict<'_>>().next())
        .unwrap_or_default();
    let declared_width = descendant.get::<f32>("DW").filter(|w| w.is_finite());
    let default_width = declared_width.unwrap_or(1000.0);
    let mut widths = Vec::new();
    if let Some(array) = descendant.get::<Array<'_>>("W") {
        let mut items = array.iter::<Object<'_>>();
        while let Some(first) = items.next() {
            let Some(first) = number(&first).and_then(cid_from_f32) else { break };
            match items.next() {
                Some(Object::Array(list)) => {
                    for (offset, item) in list.iter::<Object<'_>>().enumerate() {
                        let cid = u32::try_from(offset).ok().and_then(|o| first.checked_add(o));
                        if let (Some(cid), Some(width)) = (cid, number(&item)) {
                            widths.push((cid, cid, width));
                        }
                        if widths.len() >= MAX_WIDTH_RANGES {
                            break;
                        }
                    }
                }
                Some(last) => {
                    let last = number(&last).and_then(cid_from_f32);
                    let width = items.next().as_ref().and_then(number);
                    if let (Some(last), Some(width)) = (last, width) {
                        widths.push((first, last, width));
                    }
                }
                None => break,
            }
            if widths.len() >= MAX_WIDTH_RANGES {
                break;
            }
        }
    }
    widths.sort_unstable_by_key(|w| w.0);
    let adobe_cjk = descendant.get::<Dict<'_>>("CIDSystemInfo").is_some_and(|info| {
        let field = |key: &str| info.get::<hayro_syntax::object::String<'_>>(key);
        field("Registry").is_some_and(|r| r.as_bytes() == b"Adobe")
            && field("Ordering")
                .is_some_and(|o| matches!(o.as_bytes(), b"Japan1" | b"GB1" | b"CNS1" | b"Korea1"))
    });
    Ok(Kind::Composite {
        encoding,
        default_width,
        default_declared: declared_width.is_some(),
        widths,
        adobe_cjk,
    })
}

/// Converts a CID given as a PDF number.
fn cid_from_f32(value: f32) -> Option<u32> {
    (value.is_finite() && (0.0..=f32::from(u16::MAX) * 256.0).contains(&value)).then(|| {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "range checked above"
        )]
        let cid = value as u32;
        cid
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// Loads the font `/F1` defined by `font` (a dictionary body) from a tiny
    /// document whose further objects (numbered from 5) are `extra`.
    fn with_font(font: &str, extra: &[&str], check: impl FnOnce(&Font)) {
        let mut pdf = format!(
            "%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
             2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
             3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
             /Resources << /Font << /F1 4 0 R >> >> >> endobj\n4 0 obj {font} endobj\n"
        );
        for (index, object) in extra.iter().enumerate() {
            let _ = writeln!(pdf, "{} 0 obj {object} endobj", index + 5);
        }
        pdf.push_str("trailer << /Root 1 0 R >>\n%%EOF\n");
        let pdf = hayro_syntax::Pdf::new(pdf.into_bytes()).unwrap();
        let page = &pdf.pages()[0];
        let dict = page.resources().get_font(&Name::new_unescaped(b"F1")).unwrap();
        let mut decode =
            |stream: &Stream<'_>| Ok::<_, ()>(crate::decode::decode_stream(stream, 1 << 20).ok());
        check(&Font::load(&dict, &mut decode).unwrap());
    }

    fn width(font: &Font, code: u32) -> f32 {
        font.width(code).0
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    fn text(font: &Font, codes: &[u32]) -> String {
        let mut out = String::new();
        for &code in codes {
            font.push_text(code, &mut out);
        }
        out
    }

    #[test]
    fn simple_font_with_differences_and_widths() {
        with_font(
            "<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Calibri /FirstChar 65 \
             /Widths [600 700] /Encoding << /BaseEncoding /WinAnsiEncoding \
             /Differences [66 /Gbreve 200 /dotlessi /scedilla /g42] >> \
             /FontDescriptor << /MissingWidth 250 >> >>",
            &[],
            |font| {
                assert_eq!(text(font, &[65, 66, 200, 201, 0x80]), "A\u{11E}\u{131}\u{15F}\u{20AC}");
                // An unknown glyph name keeps the base encoding's character.
                assert_eq!(text(font, &[202]), "\u{CA}");
                assert!(close(width(font, 65), 0.6) && close(width(font, 66), 0.7));
                assert!(close(width(font, 67), 0.25));
                // Listed widths are known; `/MissingWidth` stand-ins are not.
                assert!(font.width(65).1 && !font.width(67).1);
                assert_eq!(font.next_code(b"AB"), (65, 1));
                assert!(Font::is_word_space(32, 1) && !Font::is_word_space(32, 2));
            },
        );
    }

    #[test]
    fn standard_fonts_without_widths_use_builtin_metrics() {
        with_font("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>", &[], |font| {
            assert!(close(width(font, u32::from(b'm')), 0.889));
            // StandardEncoding: code 0x27 is a right single quote.
            assert_eq!(text(font, &[0x27, 0xAE]), "\u{2019}fi");
        });
        with_font("<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>", &[], |font| {
            assert!(close(width(font, u32::from(b'i')), 0.6));
        });
        with_font("<< /Type /Font /Subtype /Type1 /BaseFont /Symbol >>", &[], |font| {
            assert_eq!(text(font, &[u32::from(b'a')]), "");
            assert!(close(width(font, u32::from(b'a')), 0.5));
        });
    }

    #[test]
    fn to_unicode_takes_precedence() {
        with_font(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 5 0 R >>",
            &[
                "<< /Length 58 >> stream\n1 beginbfchar <41> <0042> endbfchar 1 beginbfchar <43> <FFFD> endbfchar\nendstream",
            ],
            |font| assert_eq!(text(font, &[0x41, 0x43, 0x44]), "BD"),
        );
    }

    #[test]
    fn type3_fonts_scale_widths_by_their_matrix() {
        with_font(
            "<< /Type /Font /Subtype /Type3 /FontMatrix [0.01 0 0 0.01 0 0] /FirstChar 97 \
             /Widths [50 60] /Encoding << /Differences [97 /a /b] >> /CharProcs << >> >>",
            &[],
            |font| {
                assert!((width(font, 97) - 0.5).abs() < 1e-6);
                assert!((font.size_scale() - 1.1).abs() < 1e-6);
                assert_eq!(text(font, &[97, 98]), "ab");
            },
        );
    }

    #[test]
    fn composite_fonts() {
        let descendant = "<< /Type /Font /Subtype /CIDFontType2 /DW 800 \
                          /W [1 [100 200] 10 20 300] \
                          /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 6 >> >>";
        with_font(
            "<< /Type /Font /Subtype /Type0 /Encoding /Identity-H /DescendantFonts [5 0 R] >>",
            &[descendant],
            |font| {
                assert_eq!(font.next_code(&[0, 1, 0, 2]), (1, 2));
                assert_eq!(font.next_code(&[7]), (7, 1));
                let widths = [width(font, 1), width(font, 2), width(font, 15), width(font, 21)];
                assert!(widths.iter().zip([0.1, 0.2, 0.3, 0.8]).all(|(a, b)| close(*a, b)));
                // Adobe-Japan1 without ToUnicode: CIDs 1-95 are ASCII.
                assert_eq!(text(font, &[34, 1, 96]), "A ");
            },
        );
        with_font(
            "<< /Type /Font /Subtype /Type0 /Encoding /UniJIS-UCS2-H /DescendantFonts [5 0 R] >>",
            &[descendant],
            |font| {
                assert_eq!(text(font, &[0x6771, 0x0041]), "\u{6771}A");
                assert!(close(width(font, 0x6771), 0.8));
            },
        );
        let cmap = "<< /Length 95 >> stream\n1 begincodespacerange <00> <FF> endcodespacerange 1 begincidrange <41> <5A> 1 endcidrange\nendstream";
        with_font(
            "<< /Type /Font /Subtype /Type0 /Encoding 6 0 R /DescendantFonts [5 0 R] >>",
            &[descendant, cmap],
            |font| {
                assert_eq!(font.next_code(b"AB"), (0x41, 1));
                assert!(close(width(font, 0x41), 0.1) && close(width(font, 0x42), 0.2));
                assert_eq!(text(font, &[0x41]), " ");
            },
        );
    }

    #[test]
    fn strips_subset_prefixes() {
        let name = Name::new_unescaped(b"ABCDEF+Helvetica-Bold");
        assert_eq!(base_font_name(Some(&name)), "Helvetica-Bold");
        let name = Name::new_unescaped(b"abcdef+Font");
        assert_eq!(base_font_name(Some(&name)), "abcdef+Font");
        assert_eq!(base_font_name(None), "");
    }
}
