//! Tunables of the downloader, collected in one place.
//!
//! The defaults are what the app uses; the in-crate tests shrink the delays
//! and enable loopback `http` so they can run against a local server without
//! waiting. The type is crate-private on purpose: the public contract is the
//! behaviour documented on [`Store`](crate::Store), not these numbers.

use std::time::Duration;

/// Retry behaviour for transient failures.
#[derive(Clone, Debug)]
pub(crate) struct RetryPolicy {
    /// How many consecutive attempts may fail without making meaningful
    /// progress before the error is reported.
    pub(crate) max_stalled_attempts: u32,
    /// An attempt that received at least this many new bytes counts as
    /// progress and resets the failure count.
    pub(crate) progress_threshold: u64,
    /// Delay before the first retry; doubled for each following one.
    pub(crate) base_delay: Duration,
    /// Upper bound of the backoff delay.
    pub(crate) max_delay: Duration,
    /// Upper bound of a server-requested `Retry-After` wait. A longer request
    /// is not honoured: the error is reported instead of stalling the user.
    pub(crate) retry_after_cap: Duration,
}

/// Everything configurable about a [`Store`](crate::Store).
#[derive(Clone, Debug)]
pub(crate) struct Config {
    /// Accept `http://` addresses that point at the loopback interface.
    /// Only the tests turn this on.
    pub(crate) allow_loopback_http: bool,
    /// Honour `HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY`. Only the tests turn this
    /// off, so that a developer's proxy cannot intercept the loopback server.
    pub(crate) proxy_from_env: bool,
    /// Budget for DNS, TCP connect and TLS handshake.
    pub(crate) connect_timeout: Duration,
    /// Longest silence tolerated on an established connection (headers or body).
    /// There is deliberately no overall timeout: a model is gigabytes.
    pub(crate) idle_timeout: Duration,
    /// Redirects followed per request.
    pub(crate) max_redirects: u32,
    pub(crate) retry: RetryPolicy,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            allow_loopback_http: false,
            proxy_from_env: true,
            connect_timeout: Duration::from_secs(15),
            idle_timeout: Duration::from_secs(30),
            max_redirects: 8,
            retry: RetryPolicy {
                max_stalled_attempts: 5,
                progress_threshold: 1 << 20,
                base_delay: Duration::from_secs(1),
                max_delay: Duration::from_secs(30),
                retry_after_cap: Duration::from_secs(60),
            },
        }
    }
}

impl RetryPolicy {
    /// The wait before retry number `retry` (1-based): exponential, capped.
    pub(crate) fn backoff(&self, retry: u32) -> Duration {
        let factor = 1u32.checked_shl(retry.saturating_sub(1)).unwrap_or(u32::MAX);
        self.base_delay.saturating_mul(factor).min(self.max_delay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_is_capped() {
        let policy = Config::default().retry;
        let secs: Vec<u64> = (1..=8).map(|n| policy.backoff(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(policy.backoff(0).as_secs(), 1);
        assert_eq!(policy.backoff(500).as_secs(), 30);
    }
}
