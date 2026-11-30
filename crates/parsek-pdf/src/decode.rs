//! Size-capped decoding of the streams this crate reads itself.
//!
//! Page contents, form `XObject`s and `CMap`s are decoded here, never by
//! `hayro-syntax` (whose decoders have no output limit): the stream's raw,
//! already decrypted data is run through the capped decoders of
//! [`crate::filters`], following the stream's filter chain the way
//! `hayro-syntax` reads it (`/Filter` or `/F`, `/DecodeParms` or `/DP`).
//! The streams the parser decodes internally are bounded beforehand by
//! [`crate::guard`].

use hayro_syntax::object::{Array, Dict, Name, Object, Stream};

use crate::filters::{self, Codec, Failure, Predictor, Stage};

/// Largest decoded size of a single stream, in bytes. Real content streams
/// and `CMap`s are a few hundred kilobytes at most.
pub(crate) const MAX_DECODED_STREAM: usize = 64 * 1024 * 1024;

/// Decodes `stream` with all of its filters, producing at most `limit`
/// bytes.
///
/// Truncated or corrupt data yields the bytes decoded before the damage,
/// like PDF viewers do.
///
/// # Errors
///
/// [`Failure::Unsupported`] for image codecs and unsupported predictors,
/// [`Failure::TooLarge`] when the output would exceed `limit`.
pub(crate) fn decode_stream(stream: &Stream<'_>, limit: usize) -> Result<Vec<u8>, Failure> {
    filters::decode(&stream.raw_data(), &stages(stream.dict()), limit)
}

/// The filter chain of a stream dictionary, read like `hayro-syntax` does.
fn stages(dict: &Dict<'_>) -> Vec<Stage> {
    let single = dict.get::<Name<'_>>("F").or_else(|| dict.get::<Name<'_>>("Filter"));
    if let Some(name) = single.as_ref().filter(|n| Codec::from_name(n).is_some()) {
        let params = dict.get::<Dict<'_>>("DP").or_else(|| dict.get::<Dict<'_>>("DecodeParms"));
        return stage(name, params.as_ref()).into_iter().collect();
    }
    let Some(names) = dict.get::<Array<'_>>("F").or_else(|| dict.get::<Array<'_>>("Filter")) else {
        return Vec::new();
    };
    let params = dict.get::<Array<'_>>("DP").or_else(|| dict.get::<Array<'_>>("DecodeParms"));
    let mut params = params.as_ref().map(Array::iter::<Object<'_>>);
    let mut stages = Vec::new();
    for name in names.iter::<Name<'_>>() {
        let params = params.as_mut().and_then(Iterator::next).and_then(Object::into_dict);
        stages.extend(stage(&name, params.as_ref()));
    }
    stages
}

/// One stage for a filter name and its parameters.
fn stage(name: &Name<'_>, params: Option<&Dict<'_>>) -> Option<Stage> {
    let mut codec = Codec::from_name(name)?;
    let get = |key: &str, default: i64| params.and_then(|p| p.get::<i64>(key)).unwrap_or(default);
    if let Codec::Lzw { .. } = codec {
        codec = Codec::Lzw { early_change: get("EarlyChange", 1) != 0 };
    }
    let predictor = Predictor::new(
        get("Predictor", 1),
        get("Colors", 1),
        get("BitsPerComponent", 8),
        get("Columns", 1),
    );
    Some(Stage { codec, predictor })
}

/// Position of the first occurrence of `needle` in `haystack`.
pub(crate) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, tail) = needle.split_first()?;
    let mut offset = 0;
    while let Some(pos) = haystack.get(offset..)?.iter().position(|&b| b == first) {
        let at = offset + pos;
        if haystack.get(at + 1..at + needle.len()) == Some(tail) {
            return Some(at);
        }
        offset = at + 1;
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;

    #[test]
    fn finds_needles() {
        assert_eq!(find(b"abcabd", b"abd"), Some(3));
        assert_eq!(find(b"ab", b"abc"), None);
        assert_eq!(find(b"abc", b""), None);
    }
}
