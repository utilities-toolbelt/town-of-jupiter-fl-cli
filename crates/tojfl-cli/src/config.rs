//! The profiles, in `${XDG_CONFIG_HOME:-~/.config}/tojfl/config.json`, and what each
//! keeps: its username and its default account. Every profile shares the TOML
//! (`config.toml`): the portal's address, the timeout, the output format, `auto_login`.
//!
//! The profile that adopted the password from before profiles reads its username and
//! account from the TOML at the OS path, where the release before profiles keeps them
//! and still finds them; a change to them is written there too. No other profile reads
//! them.

use pk_cli_config::profile::{ProfileName, Profiles, StoredProfile};
use pk_cli_config::ConfigStore;
use pk_cli_core::CliError;
use serde::{Deserialize, Serialize};

use crate::credentials::adopted;
use crate::BIN;

/// The profiles' file.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Config {
    /// One for each portal login.
    #[serde(default, skip_serializing_if = "Profiles::is_empty")]
    pub profiles: Profiles,
}

/// What `config.json` keeps for one profile.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    /// The portal login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The account to read when a login has several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_account: Option<String>,
    /// `auth logout` signed the profile out: no command signs it in again by itself
    /// until `auth login` does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signed_out: bool,
}

pub fn store() -> ConfigStore {
    ConfigStore::new(BIN)
}

impl Config {
    pub fn load() -> Result<Config, CliError> {
        store().load()
    }

    pub fn settings(&self, name: &ProfileName) -> Result<Settings, CliError> {
        self.profiles.settings(name)
    }
}

/// The TOML at the OS path, the one the release before profiles wrote.
pub fn legacy_toml() -> Result<tojfl_sdk::Config, CliError> {
    tojfl_sdk::Config::load_default().map_err(crate::errors::cli)
}

/// `profile`'s username: for the adopted one the TOML's, else its own.
pub fn username(cfg: &Config, profile: &StoredProfile) -> Result<Option<String>, CliError> {
    let found = match adopted(profile) {
        true => legacy_toml()?.username,
        false => cfg.settings(profile.name())?.username,
    };
    Ok(found.filter(|u| !u.trim().is_empty()))
}

/// `profile`'s default account: for the adopted one the TOML's, else its own.
pub fn default_account(cfg: &Config, profile: &StoredProfile) -> Result<Option<String>, CliError> {
    let found = match adopted(profile) {
        true => legacy_toml()?.default_account,
        false => cfg.settings(profile.name())?.default_account,
    };
    Ok(found.filter(|a| !a.trim().is_empty()))
}

/// Change the TOML at the OS path, under the lock of `config.json`, so two writers do
/// not undo each other. The JSON file itself is not changed.
pub fn update_toml(change: impl FnOnce(&mut tojfl_sdk::Config)) -> Result<(), CliError> {
    store().update(|_: &mut serde_json::Value| {
        let mut toml = legacy_toml()?;
        change(&mut toml);
        toml.save().map(drop).map_err(crate::errors::cli)
    })
}

/// Change `name`'s settings in `config.json`, as they are now.
pub fn update_settings(
    name: &ProfileName,
    change: impl FnOnce(&mut Settings),
) -> Result<(), CliError> {
    store().update(|cfg: &mut Config| {
        let mut settings = cfg.settings(name)?;
        change(&mut settings);
        cfg.profiles.set_settings(name, &settings)
    })
}

/// Set `profile`'s username (`None` removes it): for the adopted one in the TOML, else
/// in its settings.
pub fn set_username(profile: &StoredProfile, username: Option<&str>) -> Result<(), CliError> {
    let value = username.map(str::to_string);
    match adopted(profile) {
        true => update_toml(|t| t.username = value),
        false => update_settings(profile.name(), |s| s.username = value),
    }
}

/// Set `profile`'s default account, as [`set_username`] does.
pub fn set_default_account(profile: &StoredProfile, account: Option<&str>) -> Result<(), CliError> {
    let value = account.map(str::to_string);
    match adopted(profile) {
        true => update_toml(|t| t.default_account = value),
        false => update_settings(profile.name(), |s| s.default_account = value),
    }
}
