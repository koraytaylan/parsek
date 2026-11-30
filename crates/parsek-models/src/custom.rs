//! Custom models: turning a user-supplied address into a [`ModelSpec`].
//!
//! The user provides one thing, a link to a `.gguf` file. Everything else is
//! learned or derived:
//!
//! * **size** and **digest** from a `HEAD` request that follows redirects.
//!   Hugging Face answers the original `resolve` address with a `302` that
//!   carries `X-Linked-Size` and `X-Linked-ETag` (the file's real size and
//!   SHA-256 for LFS/Xet files); the CDN response behind the redirect has an
//!   `ETag` that is *not* the SHA-256, so the headers of the first hop are the
//!   ones that count (checked against the live service);
//! * the **GGUF magic** from a 4-byte ranged `GET`, so that a link to an HTML
//!   page or an error document is refused before anything is stored;
//! * **identifier, name, parameters, quantization** from the file name, which
//!   is sanitised so it can never influence a path on disk.
//!
//! For Hugging Face a floating revision such as `main` is replaced by the
//! commit the server reports in `X-Repo-Commit`, so the stored address and the
//! digest keep describing the same bytes.

use std::io::Read;

use ureq::http::Method;

use crate::catalog::{MAX_ID_LEN, ModelSpec, is_sha256_hex, is_valid_id, is_windows_reserved};
use crate::error::Error;
use crate::http::{Client, Reply, map_read_error};
use crate::url::ParsedUrl;

/// What the server told us about the file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Probe {
    pub(crate) size: u64,
    pub(crate) sha256: Option<String>,
    /// Commit reported by Hugging Face, if any.
    pub(crate) commit: Option<String>,
}

/// Asks the server about the file behind `url` without downloading it.
///
/// # Errors
///
/// [`Error::Http`] / [`Error::Network`] when the server cannot be asked or
/// refuses, [`Error::NotGguf`] when the file does not start with `GGUF`,
/// [`Error::InvalidUrl`] when the server reveals no usable size.
pub(crate) fn probe(client: &Client, url: &str) -> Result<Probe, Error> {
    let head = client.send(&Method::HEAD, url, &[])?;
    let head_size = (head.status() == 200)
        .then(|| head.header("content-length").and_then(|v| v.trim().parse::<u64>().ok()))
        .flatten();

    let mut get = client.send(&Method::GET, url, &[("Range", "bytes=0-3")])?;
    if !matches!(get.status(), 200 | 206) {
        return Err(Error::Http { status: get.status() });
    }
    let mut magic = [0u8; 4];
    get.response.body_mut().as_reader().read_exact(&mut magic).map_err(map_read_error)?;
    if &magic != b"GGUF" {
        return Err(Error::NotGguf);
    }

    let size = linked_size(&head)
        .or_else(|| linked_size(&get))
        .or(head_size)
        .or_else(|| range_total(&get))
        .or_else(|| {
            (get.status() == 200)
                .then(|| get.header("content-length").and_then(|v| v.trim().parse().ok()))
                .flatten()
        })
        .filter(|&size| size >= 4)
        .ok_or_else(|| {
            Error::invalid_url(
                "The server did not say how large this file is, so it cannot be downloaded safely.",
            )
        })?;
    let sha256 = linked_digest(&head).or_else(|| linked_digest(&get));
    let commit = head
        .first_header("x-repo-commit")
        .or_else(|| get.first_header("x-repo-commit"))
        .filter(|commit| is_commit(commit))
        .map(str::to_owned);
    Ok(Probe { size, sha256, commit })
}

fn linked_size(reply: &Reply) -> Option<u64> {
    reply.first_header("x-linked-size")?.trim().parse().ok()
}

/// The SHA-256 Hugging Face publishes for LFS files, if the header looks like one.
fn linked_digest(reply: &Reply) -> Option<String> {
    let value = reply.first_header("x-linked-etag")?.trim().trim_matches('"').to_ascii_lowercase();
    is_sha256_hex(&value).then_some(value)
}

/// The complete length from `Content-Range: bytes 0-3/<total>`.
fn range_total(reply: &Reply) -> Option<u64> {
    let (_, total) = reply.header("content-range")?.rsplit_once('/')?;
    total.trim().parse().ok()
}

fn is_commit(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Replaces a floating Hugging Face revision in a `resolve` address with the
/// commit the server reported, so the address stays immutable.
pub(crate) fn pin_revision(url: &mut ParsedUrl, commit: &str) {
    if url.host != "huggingface.co" || !is_commit(commit) {
        return;
    }
    let mut segments: Vec<&str> = url.path.split('/').collect();
    // ["", owner, repo, "resolve", revision, file...]
    if segments.len() >= 6 && segments[3] == "resolve" {
        segments[4] = commit;
        url.path = segments.join("/");
    }
}

/// Builds the identifier from a file name: lowercase, only `[a-z0-9._-]`,
/// bounded, never empty and never a Windows device name.
pub(crate) fn derive_id(file_name: &str) -> String {
    let stem = strip_gguf(file_name);
    let mut id = String::with_capacity(stem.len());
    for ch in stem.chars() {
        let ch = ch.to_ascii_lowercase();
        let mapped = if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_') {
            ch
        } else {
            '-'
        };
        if mapped == '-' && id.ends_with('-') {
            continue;
        }
        id.push(mapped);
    }
    let trimmed = id.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    // Leave room for the "model-" prefix and a "-NNNNN" uniqueness suffix.
    let mut id: String = trimmed.chars().take(MAX_ID_LEN - 12).collect();
    let id_trimmed = id.trim_end_matches(|c: char| !c.is_ascii_alphanumeric()).len();
    id.truncate(id_trimmed);
    if id.is_empty() {
        id.push_str("model");
    }
    if is_windows_reserved(&id) {
        id.insert_str(0, "model-");
    }
    debug_assert!(is_valid_id(&id));
    id
}

/// Appends `-2`, `-3`, ... until `taken` no longer contains the identifier.
pub(crate) fn unique_id(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_owned();
    }
    (2..=u32::MAX)
        .map(|n| format!("{base}-{n}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| base.to_owned())
}

fn strip_gguf(file_name: &str) -> &str {
    let lower_len = file_name.len();
    if lower_len >= 5 && file_name.is_char_boundary(lower_len - 5) {
        let (stem, suffix) = file_name.split_at(lower_len - 5);
        if suffix.eq_ignore_ascii_case(".gguf") {
            return stem;
        }
    }
    file_name
}

/// The quantization label found in a file name (`Q4_K_M`, `IQ3_XXS`, `F16`...).
pub(crate) fn guess_quantization(file_name: &str) -> String {
    for token in strip_gguf(file_name).split(['-', '.', ' ']) {
        let upper = token.to_ascii_uppercase();
        let digits_after = |prefix: &str| {
            upper
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        };
        let known_float = matches!(upper.as_str(), "F16" | "F32" | "BF16" | "MXFP4");
        if known_float || digits_after("Q") || digits_after("IQ") {
            return upper;
        }
    }
    "unknown".to_owned()
}

/// The parameter count label found in a file name (`8B`, `0.6B`, `270M`).
pub(crate) fn guess_parameters(file_name: &str) -> String {
    for token in strip_gguf(file_name).split(['-', '_', ' ']) {
        let upper = token.to_ascii_uppercase();
        let Some(number) = upper.strip_suffix(['B', 'M']) else { continue };
        let plausible = !number.is_empty()
            && number.len() <= 6
            && number.starts_with(|c: char| c.is_ascii_digit())
            && number.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && !number.ends_with('.');
        if plausible {
            return upper;
        }
    }
    "unknown".to_owned()
}

/// Assembles the [`ModelSpec`] of a probed custom model.
pub(crate) fn make_spec(id: String, url: &ParsedUrl, file_name: &str, probe: &Probe) -> ModelSpec {
    let homepage = if url.host == "huggingface.co" {
        let mut segments = url.path.split('/').filter(|s| !s.is_empty());
        match (segments.next(), segments.next()) {
            (Some(owner), Some(repo)) => format!("https://huggingface.co/{owner}/{repo}"),
            _ => format!("https://{}/", url.authority),
        }
    } else {
        format!("{}://{}/", url.scheme, url.authority)
    };
    ModelSpec {
        id,
        name: strip_gguf(file_name).to_owned(),
        description: format!("Custom model added from {}.", url.host),
        parameters: guess_parameters(file_name),
        quantization: guess_quantization(file_name),
        size_bytes: probe.size,
        sha256: probe.sha256.clone(),
        url: url.to_url(),
        license: "unknown".to_owned(),
        homepage,
        context_tokens: 0,
        custom: true,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::url::parse_model_url;

    #[test]
    fn ids_are_derived_safely() {
        let cases = [
            ("Qwen3-4B-Instruct-2507-Q4_K_M.gguf", "qwen3-4b-instruct-2507-q4_k_m"),
            ("granite-4.2-3b-Q4_K_M.GGUF", "granite-4.2-3b-q4_k_m"),
            ("My Model (v2) [final].gguf", "my-model-v2-final"),
            ("../../etc/passwd.gguf", "etc-passwd"),
            ("..gguf", "model"),
            (".gguf", "model"),
            ("---.gguf", "model"),
            ("CON.gguf", "model-con"),
            ("nul.gguf", "model-nul"),
            ("com1.gguf", "model-com1"),
            ("ünïcödé.gguf", "n-c-d"),
            ("日本語.gguf", "model"),
            ("a\0b.gguf", "a-b"),
            ("con.v1.gguf", "model-con.v1"),
            ("trailing-dot..gguf", "trailing-dot"),
        ];
        for (name, expected) in cases {
            let id = derive_id(name);
            assert_eq!(id, expected, "{name}");
            assert!(is_valid_id(&id), "{id}");
        }
        let long = derive_id(&format!("{}.gguf", "x".repeat(300)));
        assert!(is_valid_id(&long) && long.len() < MAX_ID_LEN);
        let awkward = derive_id(&format!("{}-.-.-tail.gguf", "x".repeat(51)));
        assert!(is_valid_id(&awkward), "{awkward}");
    }

    #[test]
    fn ids_are_made_unique() {
        let taken = |id: &str| matches!(id, "m" | "m-2" | "m-3");
        assert_eq!(unique_id("m", taken), "m-4");
        assert_eq!(unique_id("other", taken), "other");
    }

    #[test]
    fn quantization_and_parameters_are_guessed() {
        let cases = [
            ("Llama-3.1-8B-Instruct-Q4_K_M.gguf", "Q4_K_M", "8B"),
            ("qwen3-0.6b-IQ3_XXS.gguf", "IQ3_XXS", "0.6B"),
            ("model.f16.gguf", "F16", "unknown"),
            ("gemma-4-12b-it-qat-q4_0.gguf", "Q4_0", "12B"),
            ("smol-270M-BF16.gguf", "BF16", "270M"),
            ("mystery.gguf", "unknown", "unknown"),
            ("quest-v2.gguf", "unknown", "unknown"),
        ];
        for (name, quantization, parameters) in cases {
            assert_eq!(guess_quantization(name), quantization, "{name}");
            assert_eq!(guess_parameters(name), parameters, "{name}");
        }
    }

    #[test]
    fn revisions_are_pinned_only_on_hugging_face() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let mut url =
            parse_model_url("https://huggingface.co/o/r/blob/main/dir/m.gguf", false).unwrap();
        pin_revision(&mut url, commit);
        assert_eq!(url.path, format!("/o/r/resolve/{commit}/dir/m.gguf"));
        let mut other =
            parse_model_url("https://example.com/o/r/resolve/main/m.gguf", false).unwrap();
        pin_revision(&mut other, commit);
        assert_eq!(other.path, "/o/r/resolve/main/m.gguf");
        let mut bad =
            parse_model_url("https://huggingface.co/o/r/resolve/main/m.gguf", false).unwrap();
        pin_revision(&mut bad, "not-a-commit");
        assert_eq!(bad.path, "/o/r/resolve/main/m.gguf");
    }

    #[test]
    fn specs_are_assembled() {
        let url = parse_model_url("https://huggingface.co/o/r/resolve/main/m-7B-Q8_0.gguf", false)
            .unwrap();
        let probe = Probe { size: 99, sha256: Some("a".repeat(64)), commit: None };
        let spec = make_spec("m-7b-q8_0".into(), &url, "m-7B-Q8_0.gguf", &probe);
        assert!(spec.custom);
        assert_eq!(spec.homepage, "https://huggingface.co/o/r");
        assert_eq!(spec.quantization, "Q8_0");
        assert_eq!(spec.parameters, "7B");
        assert_eq!(spec.name, "m-7B-Q8_0");
        assert_eq!(spec.size_bytes, 99);
        let plain = parse_model_url("https://example.com:8443/x/m.gguf", false).unwrap();
        let spec = make_spec("m".into(), &plain, "m.gguf", &probe);
        assert_eq!(spec.homepage, "https://example.com:8443/");
    }
}
