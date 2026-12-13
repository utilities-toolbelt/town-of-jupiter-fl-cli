//! The TOML configuration: the portal's address, the timeout, the output format
//! and `auto_login`, which every profile shares.
//!
//! It lives in the OS config dir (see [`Config::default_path`]) or a local
//! `tojfl.toml`. Releases before 0.6.0 also kept the login's `username`,
//! `default_account` and possibly a `password` here. The SDK reads no
//! credential: the CLI keeps each profile's sign-in and passes the SDK what one
//! command needs.

use crate::error::{Error, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// On-disk configuration (TOML). All fields optional so an empty file works.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    /// The portal login of releases before 0.6.0: the profile that adopted their
    /// password reads it, and no other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// A password releases before 0.6.0 read as a last resort. No longer read: kept
    /// so the file still parses, and so `profiles adopt` can name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// The account of releases before 0.6.0, for the profile that adopted their
    /// password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_account: Option<String>,
    /// Override the portal base URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Default output format ("table" | "json" | "csv").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// HTTP timeout in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Sign in again with a profile's stored password when its session has ended,
    /// instead of erroring. Defaults to enabled; set `false` to require an
    /// explicit `tojfl auth login --profile <NAME>` after a session ages out. A
    /// password the portal refused is never sent again either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_login: Option<bool>,
}

impl Config {
    /// The default OS-specific config file path (created lazily on save).
    pub fn default_path() -> Result<PathBuf> {
        let dirs = ProjectDirs::from("us", "piekstra", "tojfl")
            .ok_or_else(|| Error::Config("could not determine config directory".into()))?;
        Ok(dirs.config_dir().join("config.toml"))
    }

    /// The OS-specific state dir for sessions/cache.
    pub fn state_dir() -> Result<PathBuf> {
        let dirs = ProjectDirs::from("us", "piekstra", "tojfl")
            .ok_or_else(|| Error::Config("could not determine state directory".into()))?;
        // data_local_dir is the most broadly available "state" location.
        Ok(dirs.data_local_dir().to_path_buf())
    }

    /// Load config, checking `./tojfl.toml` first, then the OS config path.
    /// A missing file is not an error — you get defaults.
    pub fn load() -> Result<Config> {
        let local = Path::new("tojfl.toml");
        if local.exists() {
            return Self::load_from(local);
        }
        Self::load_default()
    }

    /// Load config from the OS config path alone, whatever the working directory
    /// holds. A missing file is not an error.
    pub fn load_default() -> Result<Config> {
        let path = Self::default_path()?;
        if path.exists() {
            return Self::load_from(&path);
        }
        Ok(Config::default())
    }

    /// Load config from a specific file.
    pub fn load_from(path: &Path) -> Result<Config> {
        let raw = std::fs::read_to_string(path)?;
        toml::from_str(&raw).map_err(|e| Error::Config(format!("{}: {e}", path.display())))
    }

    /// Persist config to the default path, creating parent dirs.
    pub fn save(&self) -> Result<PathBuf> {
        let path = Self::default_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let toml = toml::to_string_pretty(self)
            .map_err(|e| Error::Config(format!("serialize config: {e}")))?;
        std::fs::write(&path, toml)?;
        Ok(path)
    }
}
