//! `tojfl profiles`: what the shared command needs to know of this CLI.

use pk_cli_auth::profile::{remove_vault_leftover, vault_leftovers};
use pk_cli_config::profile::command::{update_in, Change, DropEntry, ProfileHost};
use pk_cli_config::profile::leftovers::{Leftover, Leftovers, LeftoversArgs};
use pk_cli_config::profile::{DefaultHelp, Profiles, StoredProfile};
use pk_cli_core::CliError;

use crate::config::{self, Config};
use crate::credentials::Store;
use crate::environment::ENTRY as ENVIRONMENT;
use crate::BIN;

pub struct Host<'a> {
    pub store: &'a Store,
}

impl ProfileHost for Host<'_> {
    type Help = DefaultHelp;

    fn bin(&self) -> &str {
        BIN
    }

    fn load(&self) -> Result<Profiles, CliError> {
        Ok(Config::load()?.profiles)
    }

    fn save(&self, profiles: &Profiles) -> Result<(), CliError> {
        self.update(&mut |now| {
            *now = profiles.clone();
            Ok(())
        })
    }

    /// Once a profile exists, the extension's login is no longer used (`tojfl mcp`
    /// without `--profile` then refuses), so a record of its last try that holds no
    /// block goes. One that holds a block stays: the last profile can be removed again,
    /// and the refused password must stay stopped. `auth retry`, `auth reset` or other
    /// credentials in the extension remove it.
    fn update(&self, change: Change<'_>) -> Result<(), CliError> {
        update_in(
            &config::store(),
            |cfg: &mut Config| &mut cfg.profiles,
            change,
        )?;
        // Not under the refresh lock: `remove_data` runs this while it holds it. A server
        // writing the record meanwhile leaves one more unused entry, nothing more.
        // After the config was written, so best effort: the next profile change tries again.
        let unused = || -> Result<(), CliError> {
            if Config::load()?.profiles.is_empty() || !self.store.vault.contains(ENVIRONMENT)? {
                return Ok(());
            }
            let clear = match self.store.held()? {
                pk_cli_auth::vault::Held::Is(record) => record.guard.record().is_none(),
                _ => false,
            };
            if clear {
                self.store.vault.delete(ENVIRONMENT)?;
            }
            Ok(())
        };
        if let Err(e) = unused() {
            eprintln!(
                "warning: the Claude Desktop extension's record ({ENVIRONMENT}), unused now, was \
                 not removed: {e}; the next profile change tries again"
            );
        }
        Ok(())
    }

    /// By name, so it needs no key. The username and account from before profiles go
    /// with the profile that adopted that password: they are that login's.
    fn remove_data(&self, gone: &StoredProfile, drop_entry: DropEntry<'_>) -> Result<(), CliError> {
        self.store.vault.reachable()?;
        self.store.lock.forget_then(
            || self.store.delete(gone),
            || {
                if gone.legacy_credential().is_some() {
                    config::update_toml(|toml| {
                        toml.username = None;
                        toml.default_account = None;
                    })?;
                }
                drop_entry()
            },
        )?;
        Ok(())
    }

    fn leftovers(&self, args: &LeftoversArgs, found: &mut Leftovers) -> Result<(), CliError> {
        vault_leftovers(&self.store.vault, args, &[], found)
    }

    fn remove_leftover(&self, left: &Leftover) -> Result<(), CliError> {
        self.store
            .lock
            .forget(|| remove_vault_leftover(&self.store.vault, left))?;
        Ok(())
    }

    /// The keychain item of the password from before profiles. A password in the TOML is
    /// no longer read, and is named so that it is stored where it is.
    fn legacy_credential(&self) -> Result<Option<String>, CliError> {
        let toml = config::legacy_toml()?;
        if toml.password.as_deref().is_some_and(|p| !p.is_empty()) {
            let path = tojfl_sdk::Config::default_path().map_err(crate::errors::cli)?;
            eprintln!(
                "note: the password in {} is no longer read. Store it with `{BIN} auth login \
                 --profile <NAME>`, then delete it from that file",
                path.display()
            );
        }
        self.store.password_before_profiles()
    }
}
