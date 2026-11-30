//! Validation and normalisation of model addresses.
//!
//! Addresses come from the user (custom models) and from servers (redirect
//! targets), so both are untrusted. The rules, in one place:
//!
//! * `https` only. Plain `http` is refused because a model file is executable
//!   data fed to a native parser; the one exception is loopback `http`, which
//!   exists solely so the test suite can run a local server.
//! * No credentials (`user:pass@`), no control characters or spaces, ASCII only
//!   (internationalised names must already be percent- or punycode-encoded).
//! * A custom model address must name a single `.gguf` file; multi-part
//!   splits (`-00001-of-00004`) are rejected because each part is only
//!   meaningful together with its siblings.
//! * Hugging Face `.../blob/<rev>/<file>` page addresses are rewritten to the
//!   raw-file `.../resolve/<rev>/<file>` form.
//!
//! The parser is hand-written (a few dozen lines) rather than a dependency:
//! only the pieces the policy cares about are inspected.

use std::net::Ipv6Addr;

use crate::error::Error;

/// Longest accepted address.
const MAX_URL_LEN: usize = 2048;

/// A validated address, split into the pieces the rest of the crate needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedUrl {
    /// `https` (or `http` for loopback in tests).
    pub(crate) scheme: String,
    /// `host` or `host:port`, host lowercased.
    pub(crate) authority: String,
    /// Host without port or brackets, lowercased.
    pub(crate) host: String,
    /// Path (always starting with `/`) without query.
    pub(crate) path: String,
    /// Query without the leading `?`, if any.
    pub(crate) query: Option<String>,
}

impl ParsedUrl {
    /// The address as a string, normalised.
    pub(crate) fn to_url(&self) -> String {
        let mut url = format!("{}://{}{}", self.scheme, self.authority, self.path);
        if let Some(query) = &self.query {
            url.push('?');
            url.push_str(query);
        }
        url
    }

    /// The percent-decoded last path segment.
    pub(crate) fn file_name(&self) -> Option<String> {
        let segment = self.path.rsplit('/').next()?;
        percent_decode(segment).filter(|name| !name.is_empty())
    }
}

/// Parses and checks the transport-level parts of `input` (scheme, credentials,
/// host, port). Used for every address the crate contacts, including redirect
/// targets, which need not name a `.gguf`.
///
/// # Errors
///
/// [`Error::InvalidUrl`] with a user-presentable explanation.
pub(crate) fn parse_transport(input: &str, allow_loopback_http: bool) -> Result<ParsedUrl, Error> {
    let input = input.trim();
    if input.is_empty() {
        return Err(Error::invalid_url("Enter the web address of a .gguf model file."));
    }
    if input.len() > MAX_URL_LEN {
        return Err(Error::invalid_url("The web address is too long."));
    }
    if !input.is_ascii() || input.bytes().any(|b| b <= b' ' || b == 0x7f || b == b'\\') {
        return Err(Error::invalid_url(
            "The web address contains spaces or characters that are not allowed. Copy it \
             again from the model's download link.",
        ));
    }
    let without_fragment = input.split_once('#').map_or(input, |(before, _)| before);
    let Some((scheme, rest)) = without_fragment.split_once("://") else {
        return Err(Error::invalid_url("The web address must start with https://."));
    };
    let scheme = scheme.to_ascii_lowercase();
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path_and_query) = rest.split_at(authority_end);
    if authority.contains('@') {
        return Err(Error::invalid_url(
            "The web address must not contain a user name or password.",
        ));
    }
    let (host, port) = split_host_port(authority)?;
    let host = host.to_ascii_lowercase();
    match scheme.as_str() {
        "https" => {}
        "http" if allow_loopback_http && is_loopback(&host) => {}
        "http" => {
            return Err(Error::invalid_url(
                "The web address must use https://, not http://: a model is only downloaded \
                 over a secure connection.",
            ));
        }
        _ => {
            return Err(Error::invalid_url("The web address must start with https://."));
        }
    }
    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query.to_owned())),
        None => (path_and_query, None),
    };
    let path = if path.is_empty() { "/" } else { path };
    let authority = match port {
        Some(port) if host.contains(':') => format!("[{host}]:{port}"),
        Some(port) => format!("{host}:{port}"),
        None if host.contains(':') => format!("[{host}]"),
        None => host.clone(),
    };
    Ok(ParsedUrl { scheme, authority, host, path: path.to_owned(), query })
}

/// Parses an address the user typed for a custom model.
///
/// # Errors
///
/// [`Error::InvalidUrl`] when the address is not an acceptable direct link to
/// a single `.gguf` file.
pub(crate) fn parse_model_url(input: &str, allow_loopback_http: bool) -> Result<ParsedUrl, Error> {
    let mut url = parse_transport(input, allow_loopback_http)?;
    let name = url
        .file_name()
        .ok_or_else(|| Error::invalid_url("The web address must point to a .gguf model file."))?;
    if !name.to_ascii_lowercase().ends_with(".gguf") {
        return Err(Error::invalid_url(
            "The web address must point directly to a .gguf model file.",
        ));
    }
    if is_split_part(&name) {
        return Err(Error::invalid_url(
            "This is one part of a model split into several files (…-00001-of-0000N.gguf). \
             Split models are not supported: choose a single-file version of the model.",
        ));
    }
    if url.host == "huggingface.co" {
        rewrite_hugging_face_blob(&mut url);
    }
    Ok(url)
}

/// Turns `/<owner>/<repo>/blob/<rev>/<file>` into `/<owner>/<repo>/resolve/<rev>/<file>`
/// and drops the query: the page form serves HTML, the `resolve` form serves
/// the file (verified against the live service; no `?download=true` needed).
fn rewrite_hugging_face_blob(url: &mut ParsedUrl) {
    let mut segments: Vec<&str> = url.path.split('/').collect();
    // ["", owner, repo, "blob", rev, file...]
    if segments.len() >= 6 && segments[3] == "blob" {
        segments[3] = "resolve";
        url.path = segments.join("/");
        url.query = None;
    }
}

/// `true` for names like `model-00001-of-00004.gguf`.
fn is_split_part(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".gguf") else { return false };
    let bytes = stem.as_bytes();
    // "-NNNNN-of-NNNNN" is 15 bytes.
    bytes.len() >= 15 && {
        let tail = &bytes[bytes.len() - 15..];
        tail[0] == b'-'
            && tail[1..6].iter().all(u8::is_ascii_digit)
            && &tail[6..10] == b"-of-"
            && tail[10..].iter().all(u8::is_ascii_digit)
    }
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

fn split_host_port(authority: &str) -> Result<(&str, Option<u16>), Error> {
    let bad = || Error::invalid_url("The web address has an invalid server name.");
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (host, after) = inner.split_once(']').ok_or_else(bad)?;
        host.parse::<Ipv6Addr>().map_err(|_| bad())?;
        match after {
            "" => (host, None),
            _ => (host, Some(after.strip_prefix(':').ok_or_else(bad)?)),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    if !host.contains(':') {
        let valid = !host.is_empty()
            && host.len() <= 253
            && !host.starts_with(['.', '-'])
            && !host.ends_with('-')
            && !host.contains("..")
            && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
        if !valid {
            return Err(bad());
        }
    }
    let port = match port {
        None => None,
        Some(text) => Some(
            text.parse::<u16>()
                .ok()
                .filter(|&p| p != 0 && text.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| Error::invalid_url("The web address has an invalid port number."))?,
        ),
    };
    Ok((host, port))
}

/// Decodes `%XX` escapes; `None` when an escape is malformed or the result is
/// not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Resolves a redirect `Location` against the address it came from.
///
/// Handles absolute, scheme-relative, absolute-path and relative references.
pub(crate) fn resolve_location(base: &ParsedUrl, location: &str) -> String {
    let location = location.trim();
    if location.contains("://") {
        location.to_owned()
    } else if let Some(rest) = location.strip_prefix("//") {
        format!("{}://{rest}", base.scheme)
    } else if location.starts_with('/') {
        format!("{}://{}{location}", base.scheme, base.authority)
    } else {
        let directory = base.path.rsplit_once('/').map_or("", |(dir, _)| dir);
        format!("{}://{}{directory}/{location}", base.scheme, base.authority)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn model(input: &str) -> Result<String, String> {
        parse_model_url(input, false).map(|u| u.to_url()).map_err(|e| e.to_string())
    }

    #[test]
    fn accepts_direct_https_links() {
        let cases = [
            ("https://example.com/m.gguf", "https://example.com/m.gguf"),
            ("  https://Example.COM/a/B.GGUF  ", "https://example.com/a/B.GGUF"),
            (
                "https://example.com:8443/x/m.gguf?token=1",
                "https://example.com:8443/x/m.gguf?token=1",
            ),
            ("https://example.com/m.gguf#frag", "https://example.com/m.gguf"),
            ("https://[2001:db8::1]:8443/m.gguf", "https://[2001:db8::1]:8443/m.gguf"),
            ("HTTPS://example.com/m.gguf", "https://example.com/m.gguf"),
            ("https://example.com/my%20model.gguf", "https://example.com/my%20model.gguf"),
        ];
        for (input, expected) in cases {
            assert_eq!(model(input).as_deref(), Ok(expected), "{input}");
        }
    }

    #[test]
    fn rejects_bad_addresses() {
        let cases = [
            "",
            "   ",
            "model.gguf",
            "example.com/m.gguf",
            "http://example.com/m.gguf",
            "ftp://example.com/m.gguf",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://user:pw@example.com/m.gguf",
            "https://user@example.com/m.gguf",
            "https://@example.com/m.gguf",
            "https:///m.gguf",
            "https://example.com",
            "https://example.com/",
            "https://example.com/model.bin",
            "https://example.com/model.gguf.zip",
            "https://example.com/dir/",
            "https://exa mple.com/m.gguf",
            "https://example.com/a b.gguf",
            "https://example.com/m\n.gguf",
            "https://example.com/m\0.gguf",
            "https://example.com\\m.gguf",
            "https://exämple.com/m.gguf",
            "https://example.com:99999/m.gguf",
            "https://example.com:0/m.gguf",
            "https://example.com:80a/m.gguf",
            "https://example.com:/m.gguf",
            "https://-bad.com/m.gguf",
            "https://bad..com/m.gguf",
            "https://[::1/m.gguf",
            "https://[zz]/m.gguf",
            "https://example.com/m%zz.gguf",
            "https://example.com/m%ff.gguf",
            "https://example.com/model-00001-of-00004.gguf",
            "https://example.com/Model-00002-OF-00009.GGUF",
        ];
        for input in cases {
            assert!(model(input).is_err(), "{input:?} should be rejected");
        }
        let long = format!("https://example.com/{}.gguf", "a".repeat(MAX_URL_LEN));
        assert!(model(&long).is_err());
    }

    #[test]
    fn error_messages_are_helpful() {
        let message = model("http://example.com/m.gguf").unwrap_err();
        assert!(message.contains("https"), "{message}");
        let message = model("https://example.com/model-00001-of-00004.gguf").unwrap_err();
        assert!(message.contains("Split models"), "{message}");
        let message = model("https://u:p@example.com/m.gguf").unwrap_err();
        assert!(message.contains("password"), "{message}");
    }

    #[test]
    fn hugging_face_blob_pages_are_rewritten() {
        assert_eq!(
            model("https://huggingface.co/org/repo-GGUF/blob/main/m-Q4_K_M.gguf").as_deref(),
            Ok("https://huggingface.co/org/repo-GGUF/resolve/main/m-Q4_K_M.gguf")
        );
        assert_eq!(
            model("https://huggingface.co/org/repo/blob/0123abc/sub/dir/m.gguf?download=true")
                .as_deref(),
            Ok("https://huggingface.co/org/repo/resolve/0123abc/sub/dir/m.gguf")
        );
        // Already a resolve link: untouched, query preserved.
        assert_eq!(
            model("https://huggingface.co/org/repo/resolve/main/m.gguf?download=true").as_deref(),
            Ok("https://huggingface.co/org/repo/resolve/main/m.gguf?download=true")
        );
        // Not the Hugging Face host: a "blob" path is left alone.
        assert_eq!(
            model("https://example.com/org/repo/blob/main/m.gguf").as_deref(),
            Ok("https://example.com/org/repo/blob/main/m.gguf")
        );
    }

    #[test]
    fn loopback_http_only_with_the_test_hook() {
        assert!(parse_model_url("http://127.0.0.1:8080/m.gguf", false).is_err());
        assert!(parse_model_url("http://127.0.0.1:8080/m.gguf", true).is_ok());
        assert!(parse_model_url("http://localhost:8080/m.gguf", true).is_ok());
        assert!(parse_model_url("http://[::1]:8080/m.gguf", true).is_ok());
        assert!(parse_model_url("http://example.com/m.gguf", true).is_err());
        assert!(parse_model_url("http://127.0.0.1.example.com/m.gguf", true).is_err());
    }

    #[test]
    fn file_name_is_decoded() {
        let url = parse_model_url("https://example.com/a/My%20Model-Q4_K_M.gguf", false).unwrap();
        assert_eq!(url.file_name().as_deref(), Some("My Model-Q4_K_M.gguf"));
    }

    #[test]
    fn locations_resolve_against_their_base() {
        let base =
            parse_transport("https://huggingface.co/a/b/resolve/main/m.gguf", false).unwrap();
        let cases = [
            ("https://cdn.example.com/x?y=1", "https://cdn.example.com/x?y=1"),
            ("//cdn.example.com/x", "https://cdn.example.com/x"),
            ("/api/x", "https://huggingface.co/api/x"),
            ("other.gguf", "https://huggingface.co/a/b/resolve/main/other.gguf"),
        ];
        for (location, expected) in cases {
            assert_eq!(resolve_location(&base, location), expected, "{location}");
        }
    }

    #[test]
    fn transport_parse_does_not_require_gguf() {
        let url = parse_transport("https://cdn.example.com/xet/abcdef?sig=1", false).unwrap();
        assert_eq!(url.host, "cdn.example.com");
        assert!(parse_transport("http://cdn.example.com/x", false).is_err());
    }
}
