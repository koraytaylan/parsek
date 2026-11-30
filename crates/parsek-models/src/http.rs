//! The HTTP client: one `ureq` agent plus the policy around it.
//!
//! # Why `ureq`, and which TLS trust store
//!
//! `ureq` 3 is a small blocking client without an async runtime, which is all
//! a download worker thread needs. Its TLS trust can come from three places:
//!
//! | Option                              | Trust anchors            | Extra build requirements       |
//! |-------------------------------------|--------------------------|--------------------------------|
//! | `rustls` (default): bundled roots   | Mozilla list, compiled in | C compiler (ring)              |
//! | `rustls` + `platform-verifier`      | the operating system's    | C compiler (ring); on Linux the system CA bundle |
//! | `native-tls`                        | the operating system's    | OpenSSL headers on Linux       |
//!
//! Corporate networks commonly intercept TLS with a proxy whose certificate is
//! installed in the *operating system's* trust store by IT. A client that only
//! trusts the bundled Mozilla list rejects every connection there and the user
//! can never download a model. Hence the OS trust store is required;
//! `rustls` with `platform-verifier` provides it (Security.framework on macOS,
//! the Windows certificate store, the system CA bundle on Linux) while keeping
//! one TLS implementation on all platforms and no OpenSSL development
//! packages for Linux builds. The dependency counts of the alternatives are in
//! the crate's report; `native-tls` was rejected for its OpenSSL requirement,
//! the bundled roots for the proxy problem above.
//!
//! # Policy implemented here
//!
//! * Redirects are followed by hand, at most [`Config::max_redirects`]
//!   (`crate::config`) times, so that every hop is re-validated (https only, no
//!   credentials) and the headers of the *first* response stay available:
//!   Hugging Face puts the file's SHA-256 (`X-Linked-ETag`) and size
//!   (`X-Linked-Size`) on the 302, not on the CDN response behind it.
//! * Proxy settings come from `ALL_PROXY`/`HTTPS_PROXY`/`HTTP_PROXY` and
//!   `NO_PROXY`, which `ureq` reads by default.
//! * The only identifying header is `User-Agent: parsek/<version>`.
//! * Error statuses are returned, not raised, so callers can interpret 206,
//!   416 and 429 themselves.
//! * Timeouts: connect, and an idle timeout per read. No total timeout.

use std::io;

use ureq::Agent;
use ureq::config::Config as AgentConfig;
use ureq::http::{HeaderMap, Method, Request, Response};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::config::Config;
use crate::error::Error;
use crate::url::{parse_transport, resolve_location};

/// `User-Agent` sent with every request.
const USER_AGENT: &str = concat!("parsek/", env!("CARGO_PKG_VERSION"));

/// A response together with the headers of the first hop of its redirect chain.
pub(crate) struct Reply {
    /// The final response (not a redirect).
    pub(crate) response: Response<ureq::Body>,
    /// Headers of the very first response, which differ from the final ones
    /// when redirects were followed.
    pub(crate) first_headers: HeaderMap,
}

impl Reply {
    pub(crate) fn status(&self) -> u16 {
        self.response.status().as_u16()
    }

    /// A header of the final response as text.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.response.headers().get(name)?.to_str().ok()
    }

    /// A header of the first response as text.
    pub(crate) fn first_header(&self, name: &str) -> Option<&str> {
        self.first_headers.get(name)?.to_str().ok()
    }
}

/// The HTTP client shared by all operations of a store.
#[derive(Clone)]
pub(crate) struct Client {
    agent: Agent,
    max_redirects: u32,
    allow_loopback_http: bool,
}

impl Client {
    pub(crate) fn new(config: &Config) -> Client {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let builder = Agent::config_builder()
            .user_agent(USER_AGENT)
            .accept_encoding("identity")
            .http_status_as_error(false)
            .max_redirects(0)
            .https_only(!config.allow_loopback_http)
            .tls_config(tls)
            .timeout_resolve(Some(config.connect_timeout))
            .timeout_connect(Some(config.connect_timeout))
            .timeout_send_request(Some(config.idle_timeout))
            .timeout_recv_response(Some(config.idle_timeout))
            .timeout_per_read(Some(config.idle_timeout));
        let builder = if config.proxy_from_env { builder } else { builder.proxy(None) };
        let agent_config: AgentConfig = builder.build();
        Client {
            agent: agent_config.into(),
            max_redirects: config.max_redirects,
            allow_loopback_http: config.allow_loopback_http,
        }
    }

    /// Sends a request and follows redirects, re-sending `headers` on each hop.
    ///
    /// Every status other than a followed redirect is returned as a reply.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidUrl`] when `url` (or a redirect target) is not an
    /// acceptable address; [`Error::Network`] for connection-level failures
    /// and redirect loops.
    pub(crate) fn send(
        &self,
        method: &Method,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<Reply, Error> {
        let mut current = parse_transport(url, self.allow_loopback_http)?;
        let mut first_headers: Option<HeaderMap> = None;
        for _ in 0..=self.max_redirects {
            let mut builder = Request::builder().method(method.clone()).uri(current.to_url());
            for (name, value) in headers {
                builder = builder.header(*name, *value);
            }
            let request = builder
                .body(())
                .map_err(|_| Error::invalid_url("The web address could not be used."))?;
            let response = self.agent.run(request).map_err(map_error)?;
            let first = first_headers.get_or_insert_with(|| response.headers().clone()).clone();
            let status = response.status().as_u16();
            if !matches!(status, 301 | 302 | 303 | 307 | 308) {
                return Ok(Reply { response, first_headers: first });
            }
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    Error::network(
                        "The download server sent an incomplete redirect. Please try again later.",
                        true,
                        None,
                    )
                })?;
            let next = resolve_location(&current, location);
            current = parse_transport(&next, self.allow_loopback_http).map_err(|_| {
                Error::network(
                    "The download server redirected to an address that is not secure (https) \
                     and was refused.",
                    false,
                    None,
                )
            })?;
        }
        Err(Error::network(
            "The download server redirected too many times. Please try again later.",
            false,
            None,
        ))
    }
}

const MSG_TIMEOUT: &str = "The connection to the download server timed out. Check your internet \
                           connection and try again.";
const MSG_DNS: &str = "Could not find the download server. Check your internet connection and \
                       try again.";
const MSG_CONNECT: &str = "Could not connect to the download server. Check your internet \
                           connection (and any firewall or proxy) and try again.";
const MSG_INTERRUPTED: &str = "The connection to the download server was interrupted. Check your \
                               internet connection and try again.";
const MSG_CERTIFICATE: &str = "A secure connection to the download server could not be \
                               established because its certificate is not trusted. On a company \
                               network, the proxy's certificate may need to be installed on \
                               this computer.";
const MSG_TLS: &str = "A secure connection to the download server could not be established.";
const MSG_PROXY: &str = "The proxy server configured for this computer could not be used.";

/// Message and "retry may help" for a `ureq` error.
fn classify(error: &ureq::Error) -> (&'static str, bool) {
    match error {
        ureq::Error::Timeout(_) | ureq::Error::BodyStalled => (MSG_TIMEOUT, true),
        ureq::Error::HostNotFound => (MSG_DNS, true),
        ureq::Error::ConnectionFailed => (MSG_CONNECT, true),
        ureq::Error::Io(source) => classify_io(source),
        ureq::Error::Rustls(inner) => {
            if inner.to_string().to_ascii_lowercase().contains("certificate") {
                (MSG_CERTIFICATE, false)
            } else {
                (MSG_TLS, true)
            }
        }
        ureq::Error::Tls(_) | ureq::Error::Pem(_) => (MSG_TLS, false),
        ureq::Error::ConnectProxyFailed(_) | ureq::Error::InvalidProxyUrl => (MSG_PROXY, false),
        _ => (MSG_INTERRUPTED, false),
    }
}

fn classify_io(error: &io::Error) -> (&'static str, bool) {
    if let Some(inner) = error.get_ref().and_then(|e| e.downcast_ref::<ureq::Error>()) {
        return classify(inner);
    }
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => (MSG_TIMEOUT, true),
        io::ErrorKind::ConnectionRefused
        | io::ErrorKind::HostUnreachable
        | io::ErrorKind::NetworkUnreachable
        | io::ErrorKind::NetworkDown => (MSG_CONNECT, true),
        _ => (MSG_INTERRUPTED, true),
    }
}

/// Converts a failure of a request into a user-presentable [`Error`].
pub(crate) fn map_error(error: ureq::Error) -> Error {
    match error {
        ureq::Error::BadUri(_) | ureq::Error::RequireHttpsOnly(_) => {
            Error::invalid_url("The web address could not be used; it must start with https://.")
        }
        other => {
            let (message, retry) = classify(&other);
            Error::network(message, retry, Some(Box::new(other)))
        }
    }
}

/// Converts a failure while reading a response body into [`Error`].
pub(crate) fn map_read_error(error: io::Error) -> Error {
    let (message, retry) = classify_io(&error);
    Error::network(message, retry, Some(Box::new(error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_errors_are_classified() {
        let timeout = io::Error::from(io::ErrorKind::TimedOut);
        assert_eq!(classify_io(&timeout), (MSG_TIMEOUT, true));
        let reset = io::Error::from(io::ErrorKind::ConnectionReset);
        assert_eq!(classify_io(&reset), (MSG_INTERRUPTED, true));
        let refused = io::Error::from(io::ErrorKind::ConnectionRefused);
        assert_eq!(classify_io(&refused), (MSG_CONNECT, true));
    }

    #[test]
    fn wrapped_ureq_errors_are_unwrapped() {
        let inner = ureq::Error::Timeout(ureq::Timeout::PerCall);
        let wrapped = io::Error::other(inner);
        assert_eq!(classify_io(&wrapped), (MSG_TIMEOUT, true));
    }

    #[test]
    fn ureq_errors_map_to_network_errors() {
        let error = map_error(ureq::Error::HostNotFound);
        assert!(matches!(&error, Error::Network { retry_may_help: true, .. }));
        assert!(error.to_string().contains("Could not find"));
        let error = map_error(ureq::Error::BadUri("x".into()));
        assert!(matches!(error, Error::InvalidUrl(_)));
    }
}
