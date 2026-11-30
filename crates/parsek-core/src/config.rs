//! Where the service keeps its files, per platform.
//!
//! The rules are a pure function of the platform and its environment
//! ([`resolve`]) so that every platform's table is unit-tested on every
//! platform; [`ServiceConfig::from_environment`] only feeds it the real
//! process environment.
//!
//! | Platform | Data | Config | Logs |
//! |---|---|---|---|
//! | macOS | `~/Library/Application Support/Parsek` | same as data | `~/Library/Logs/Parsek` |
//! | Linux and other Unix | `$XDG_DATA_HOME/parsek` (`~/.local/share/parsek`) | `$XDG_CONFIG_HOME/parsek` (`~/.config/parsek`) | `$XDG_STATE_HOME/parsek` (`~/.local/state/parsek`) |
//! | Windows | `%LOCALAPPDATA%\Parsek` | `%APPDATA%\Parsek` | `%LOCALAPPDATA%\Parsek\logs` |
//!
//! `PARSEK_DATA_DIR`, `PARSEK_CONFIG_DIR` and `PARSEK_LOG_DIR` override the
//! respective directory (portable installs, tests). As the XDG Base Directory
//! specification demands for its variables, an empty or relative value of any
//! of these variables is ignored, so a stray `PARSEK_DATA_DIR=` cannot make the
//! application write into whatever directory it was started from.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::error::Error;

/// Where the service keeps its files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceConfig {
    /// Downloaded models and the append ledger.
    pub data_dir: PathBuf,
    /// The settings file.
    pub config_dir: PathBuf,
    /// Log files.
    pub log_dir: PathBuf,
}

impl ServiceConfig {
    /// The platform's conventional per-user locations for an application named "Parsek".
    ///
    /// See the table in this module's documentation; the `PARSEK_*_DIR`
    /// environment variables take precedence.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoHomeDirectory`] when the platform offers no per-user directory.
    pub fn from_environment() -> Result<Self, Error> {
        resolve(Platform::current(), &|name| std::env::var_os(name))
    }

    /// Directory of the model store inside [`ServiceConfig::data_dir`].
    pub(crate) fn models_dir(&self) -> PathBuf {
        self.data_dir.join("models")
    }
}

/// The directory conventions a platform follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    /// macOS: `~/Library`.
    MacOs,
    /// Windows: known folders from `%LOCALAPPDATA%` and `%APPDATA%`.
    Windows,
    /// Linux and other Unix systems: XDG Base Directory specification.
    Xdg,
}

impl Platform {
    /// The platform this binary runs on.
    pub(crate) fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Xdg
        }
    }
}

/// Resolves the service directories for `platform`, reading variables through `env`.
pub(crate) fn resolve(
    platform: Platform,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Result<ServiceConfig, Error> {
    // Only absolute, non-empty values count (XDG rule, applied to every variable).
    let var = |name: &str| env(name).map(PathBuf::from).filter(|path| path.is_absolute());
    let data = var("PARSEK_DATA_DIR");
    let config = var("PARSEK_CONFIG_DIR");
    let log = var("PARSEK_LOG_DIR");
    if let (Some(data_dir), Some(config_dir), Some(log_dir)) = (&data, &config, &log) {
        return Ok(ServiceConfig {
            data_dir: data_dir.clone(),
            config_dir: config_dir.clone(),
            log_dir: log_dir.clone(),
        });
    }
    let defaults = match platform {
        Platform::MacOs => {
            let library = var("HOME").ok_or(Error::NoHomeDirectory)?.join("Library");
            let support = library.join("Application Support").join("Parsek");
            ServiceConfig {
                data_dir: support.clone(),
                config_dir: support,
                log_dir: library.join("Logs").join("Parsek"),
            }
        }
        Platform::Windows => {
            let profile = var("USERPROFILE").map(|home| home.join("AppData"));
            let local = var("LOCALAPPDATA")
                .or_else(|| profile.as_ref().map(|p| p.join("Local")))
                .ok_or(Error::NoHomeDirectory)?
                .join("Parsek");
            let roaming = var("APPDATA")
                .or_else(|| profile.as_ref().map(|p| p.join("Roaming")))
                .ok_or(Error::NoHomeDirectory)?
                .join("Parsek");
            ServiceConfig { log_dir: local.join("logs"), data_dir: local, config_dir: roaming }
        }
        Platform::Xdg => {
            let home = var("HOME");
            let base = |variable: &str, fallback: &[&str]| {
                var(variable)
                    .or_else(|| {
                        home.as_ref().map(|h| fallback.iter().fold(h.clone(), |p, c| p.join(c)))
                    })
                    .map(|p| p.join("parsek"))
                    .ok_or(Error::NoHomeDirectory)
            };
            ServiceConfig {
                data_dir: base("XDG_DATA_HOME", &[".local", "share"])?,
                config_dir: base("XDG_CONFIG_HOME", &[".config"])?,
                log_dir: base("XDG_STATE_HOME", &[".local", "state"])?,
            }
        }
    };
    Ok(ServiceConfig {
        data_dir: data.unwrap_or(defaults.data_dir),
        config_dir: config.unwrap_or(defaults.config_dir),
        log_dir: log.unwrap_or(defaults.log_dir),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use super::*;

    /// Absolute paths in the host's syntax, so `is_absolute` behaves.
    fn abs(path: &str) -> String {
        if cfg!(windows) { format!("C:{}", path.replace('/', "\\")) } else { path.to_owned() }
    }

    fn run(platform: Platform, vars: &[(&str, &str)]) -> Result<ServiceConfig, Error> {
        let map: HashMap<String, OsString> =
            vars.iter().map(|(k, v)| ((*k).to_owned(), OsString::from(*v))).collect();
        resolve(platform, &|name| map.get(name).cloned())
    }

    fn paths(config: &ServiceConfig) -> [&Path; 3] {
        [&config.data_dir, &config.config_dir, &config.log_dir]
    }

    #[test]
    fn macos_uses_library() {
        let home = abs("/Users/a");
        let config = run(Platform::MacOs, &[("HOME", &home)]).unwrap();
        let support = Path::new(&home).join("Library/Application Support/Parsek");
        assert_eq!(
            paths(&config),
            [support.as_path(), support.as_path(), &Path::new(&home).join("Library/Logs/Parsek")]
        );
    }

    #[test]
    fn xdg_defaults_and_variables() {
        let home = abs("/home/a");
        let config = run(Platform::Xdg, &[("HOME", &home)]).unwrap();
        let h = Path::new(&home);
        assert_eq!(config.data_dir, h.join(".local/share/parsek"));
        assert_eq!(config.config_dir, h.join(".config/parsek"));
        assert_eq!(config.log_dir, h.join(".local/state/parsek"));

        let (data, conf, state) = (abs("/d"), abs("/c"), abs("/s"));
        let config = run(
            Platform::Xdg,
            &[
                ("HOME", &home),
                ("XDG_DATA_HOME", &data),
                ("XDG_CONFIG_HOME", &conf),
                ("XDG_STATE_HOME", &state),
            ],
        )
        .unwrap();
        assert_eq!(config.data_dir, Path::new(&data).join("parsek"));
        assert_eq!(config.config_dir, Path::new(&conf).join("parsek"));
        assert_eq!(config.log_dir, Path::new(&state).join("parsek"));
    }

    #[test]
    fn relative_and_empty_values_are_ignored() {
        let home = abs("/home/a");
        let config = run(
            Platform::Xdg,
            &[("HOME", &home), ("XDG_DATA_HOME", "relative"), ("PARSEK_DATA_DIR", "")],
        )
        .unwrap();
        assert_eq!(config.data_dir, Path::new(&home).join(".local/share/parsek"));
        assert!(matches!(run(Platform::Xdg, &[("HOME", "")]), Err(Error::NoHomeDirectory)));
        assert!(matches!(run(Platform::MacOs, &[]), Err(Error::NoHomeDirectory)));
    }

    #[test]
    fn windows_known_folders() {
        let (local, roaming) = (abs("/L"), abs("/R"));
        let config =
            run(Platform::Windows, &[("LOCALAPPDATA", &local), ("APPDATA", &roaming)]).unwrap();
        assert_eq!(config.data_dir, Path::new(&local).join("Parsek"));
        assert_eq!(config.config_dir, Path::new(&roaming).join("Parsek"));
        assert_eq!(config.log_dir, Path::new(&local).join("Parsek").join("logs"));

        let profile = abs("/U");
        let config = run(Platform::Windows, &[("USERPROFILE", &profile)]).unwrap();
        assert_eq!(config.data_dir, Path::new(&profile).join("AppData/Local/Parsek"));
        assert_eq!(config.config_dir, Path::new(&profile).join("AppData/Roaming/Parsek"));
        assert!(matches!(run(Platform::Windows, &[]), Err(Error::NoHomeDirectory)));
    }

    #[test]
    fn overrides_win_and_need_no_home() {
        let (d, c, l) = (abs("/d"), abs("/c"), abs("/l"));
        for platform in [Platform::MacOs, Platform::Windows, Platform::Xdg] {
            let config = run(
                platform,
                &[("PARSEK_DATA_DIR", &d), ("PARSEK_CONFIG_DIR", &c), ("PARSEK_LOG_DIR", &l)],
            )
            .unwrap();
            assert_eq!(paths(&config), [Path::new(&d), Path::new(&c), Path::new(&l)]);
        }
        let home = abs("/home/a");
        let config = run(Platform::Xdg, &[("HOME", &home), ("PARSEK_LOG_DIR", &l)]).unwrap();
        assert_eq!(config.log_dir, Path::new(&l));
        assert_eq!(config.data_dir, Path::new(&home).join(".local/share/parsek"));
    }
}
