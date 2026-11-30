//! Application identity, defined once.

/// Display name of the application.
pub(crate) const NAME: &str = "Parsek";

/// Reverse-DNS application identifier.
pub(crate) const IDENTIFIER: &str = "io.github.koraytaylan.parsek";

/// Version of this build.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Source code repository.
pub(crate) const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");

/// Licence of the application.
pub(crate) const LICENSE: &str = env!("CARGO_PKG_LICENSE");
