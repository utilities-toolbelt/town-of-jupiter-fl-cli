//! Where each profile's password, the record of its last try, and its portal session
//! are kept.
//!
//! - The profile that adopted the password from before profiles keeps it in the keychain
//!   item it was in, service `tojfl`, account `portal-password`, so the release before
//!   profiles still finds it. What that item has no room for (whose password it is, what
//!   came of its last try) is in the vault entry `<storage name>/credentials`.
//! - Every other profile keeps its password with its record in that one vault entry.
//! - Each profile's portal session (its cookies) is the vault entry
//!   `<storage name>/session`. The `session.json` of releases before profiles is never
//!   read or written.

use std::fmt;
use std::sync::Arc;

use pk_cli_auth::key::{self, KeyArgs, KeyCheck};
use pk_cli_auth::password_guard::PasswordGuard;
use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::vault::{Held, KeyStore, Vault, KEY_UNUSABLE};
use pk_cli_config::profile::{ProfileName, Profiles, StoredProfile};
use pk_cli_core::{output, CliError, Reason};
use pk_cli_secrets::{CredentialStore, QuietRead, Secret};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::BIN;

/// The keychain service of the password from before profiles.
pub const LEGACY_SERVICE: &str = "tojfl";
/// Its account: one password, not keyed by username.
pub const LEGACY_ITEM: &str = "portal-password";

/// A secret string field: a [`Secret`] (redacted `Debug`, zeroized on drop) that
/// serialises as a plain JSON string. Read it only at the point of use.
pub struct Sensitive(Secret);

impl Sensitive {
    pub fn new(value: impl Into<String>) -> Self {
        Sensitive(Secret::new(value))
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl Clone for Sensitive {
    fn clone(&self) -> Self {
        Sensitive::new(self.expose())
    }
}

impl PartialEq for Sensitive {
    fn eq(&self, other: &Self) -> bool {
        self.expose() == other.expose()
    }
}

impl Eq for Sensitive {}

impl fmt::Debug for Sensitive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl Serialize for Sensitive {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.expose())
    }
}

impl<'de> Deserialize<'de> for Sensitive {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Sensitive::new)
    }
}

/// One profile's password, and what is kept beside it.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Credentials {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Sensitive>,
    #[serde(flatten)]
    pub beside: Beside,
}

/// What is kept beside the password.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Beside {
    /// Whose password it is. Absent for the adopted one until the first sign-in or
    /// username change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// What came of the last try of the password, which can stop the next one
    /// (`pk_cli_auth::password_guard`).
    #[serde(flatten)]
    pub guard: PasswordGuard,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let presence = if self.password.is_some() {
            "set"
        } else {
            "absent"
        };
        f.debug_struct("Credentials")
            .field("password", &presence)
            .field("beside", &self.beside)
            .finish()
    }
}

impl Credentials {
    /// A password a person gave for `username`: what came of an earlier one says
    /// nothing about it.
    pub fn new_password(username: &str, password: &Secret) -> Result<Self, CliError> {
        Ok(Credentials {
            password: Some(Sensitive::new(password.expose())),
            beside: Beside {
                username: Some(username.to_string()),
                guard: PasswordGuard::for_new_password()?,
            },
        })
    }
}

/// A portal session: the cookies a sign-in got, and where and whose they are.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub cookies: Vec<Sensitive>,
    /// The portal the cookies are for.
    pub base_url: String,
    /// The username that signed in.
    pub username: String,
    /// Unix seconds.
    pub saved_at: u64,
}

impl Session {
    pub fn cookies(&self) -> Vec<String> {
        self.cookies
            .iter()
            .map(|c| c.expose().to_string())
            .collect()
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("cookies", &self.cookies.len())
            .field("base_url", &self.base_url)
            .finish()
    }
}

/// The last part of a profile's entry of the password and its record.
const CREDENTIALS: &str = "credentials";
/// The last part of a profile's session entry.
const SESSION: &str = "session";

/// Where the passwords and sessions are kept.
pub struct Store {
    /// The keychain item of the password from before profiles.
    items: Arc<dyn KeyStore>,
    /// The items of `piekstra.tojfl`: the connector token of `tojfl mcp --http`.
    own: Arc<dyn KeyStore>,
    pub vault: Vault,
    /// Held around every write of a password or session, and every send of a password.
    pub lock: RefreshLock,
}

impl Store {
    /// The store every command uses. It opens nothing yet.
    pub fn open() -> Result<Store, CliError> {
        #[cfg(feature = "test-keys")]
        if let Some(dir) = test_keys::dir()? {
            return Ok(Self::at(Arc::new(test_keys::Files::at(&dir)), &dir));
        }
        Ok(Store {
            // A read without a terminal ends after tojfl's wait, as the vault key's does.
            items: Arc::new(CredentialStore::new(LEGACY_SERVICE).bound_reads_for(BIN)),
            own: Arc::new(CredentialStore::for_binary(BIN)),
            vault: Vault::for_binary(BIN)?,
            lock: RefreshLock::for_binary(BIN)?,
        })
    }

    /// A store over `keys` with its vault and its lock in `dir`: a test's.
    #[cfg(any(test, feature = "test-keys"))]
    pub fn at(keys: Arc<dyn KeyStore>, dir: &std::path::Path) -> Store {
        Store {
            vault: Vault::new(Arc::clone(&keys), dir.join("vault")),
            lock: RefreshLock::at(dir.join("token-refresh.lock")),
            own: Arc::clone(&keys),
            items: keys,
        }
    }

    fn entry(profile: &StoredProfile, part: &str) -> String {
        profile.storage().entry(part)
    }

    /// The password and its record. An error that is not of a lost entry means the
    /// keychain did not give it, and nothing is lost.
    pub fn get(&self, profile: &StoredProfile) -> Result<Credentials, CliError> {
        let failed = |e| in_commands(e, profile.name());
        let entry = Self::entry(profile, CREDENTIALS);
        if !adopted(profile) {
            let held: Held<Credentials> = self.vault.held_json(&entry).map_err(failed)?;
            return Ok(held.map_lost(failed).into_result()?.unwrap_or_default());
        }
        let beside: Held<Beside> = self.vault.held_json(&entry).map_err(failed)?;
        let beside = beside.map_lost(failed).into_result()?.unwrap_or_default();
        let password = self.items.get(LEGACY_ITEM).map_err(failed)?;
        Ok(Credentials {
            password: password.map(|s| Sensitive::new(s.expose())),
            beside,
        })
    }

    /// Write `new` where `before`, as it was read under the lock, differs.
    ///
    /// For the adopted profile the record is in the vault and the password in the
    /// keychain, so a write cut short between them must never leave a password with a
    /// record that lets it go out when it should not:
    /// - another password: the item first, the record last. Without the item written the
    ///   old record stays, so a refused password stays stopped.
    /// - the same password with a record: the record first, so a try is on record before
    ///   anything else of it.
    /// - the same password with its record cleared: the record last.
    pub fn put(
        &self,
        profile: &StoredProfile,
        before: &Credentials,
        new: &Credentials,
    ) -> Result<(), CliError> {
        let failed = |e| in_commands(e, profile.name());
        let entry = Self::entry(profile, CREDENTIALS);
        if !adopted(profile) {
            return match new.password {
                None => self.vault.delete(&entry).map(drop),
                Some(_) => self.vault.put_json(&entry, new),
            }
            .map_err(failed);
        }
        let record = || -> Result<(), CliError> {
            if new.beside != before.beside {
                self.vault.put_json(&entry, &new.beside).map_err(failed)?;
            }
            Ok(())
        };
        let record_first = new.password == before.password && new.beside.guard.record().is_some();
        if record_first {
            record()?;
        }
        match (&before.password, &new.password) {
            (old, Some(now)) if old.as_ref() != Some(now) => {
                self.items.set(LEGACY_ITEM, &Secret::new(now.expose()))?;
            }
            (Some(_), None) => drop(self.items.delete(LEGACY_ITEM)?),
            _ => {}
        }
        if !record_first {
            record()?;
        }
        Ok(())
    }

    /// The profile's portal session, when one is stored.
    pub fn session(&self, profile: &StoredProfile) -> Result<Option<Session>, CliError> {
        let failed = |e| in_commands(e, profile.name());
        let held: Held<Session> = self
            .vault
            .held_json(&Self::entry(profile, SESSION))
            .map_err(failed)?;
        held.map_lost(failed).into_result()
    }

    /// Store `session` for `profile`. The lock is held.
    pub fn put_session(&self, profile: &StoredProfile, session: &Session) -> Result<(), CliError> {
        self.vault
            .put_json(&Self::entry(profile, SESSION), session)
            .map_err(|e| in_commands(e, profile.name()))
    }

    /// Remove the profile's session, by name, so no key is needed. Whether there was one.
    pub fn delete_session(&self, profile: &StoredProfile) -> Result<bool, CliError> {
        self.vault.delete(&Self::entry(profile, SESSION))
    }

    /// The keychain item of the password from before profiles, removed with `auth reset`:
    /// its record is in the vault that goes, and a refused password must not outlive it.
    pub fn delete_items(&self, profiles: &Profiles) -> Result<usize, CliError> {
        let adopted = profiles
            .names()
            .any(|name| profiles.legacy_credential(name).is_some());
        match adopted {
            true => Ok(usize::from(self.items.delete(LEGACY_ITEM)?)),
            false => Ok(0),
        }
    }

    /// Whether a password could be stored, asked before one is asked for or sent.
    pub fn before_signin(&self, profile: &StoredProfile) -> Result<(), CliError> {
        self.vault
            .before_signin()
            .map_err(|e| in_commands(e, profile.name()))?;
        self.lock.before_signin()
    }

    /// Delete everything kept for `profile`, by name, so no key is needed. Whether there
    /// was a password or a session.
    pub fn delete(&self, profile: &StoredProfile) -> Result<bool, CliError> {
        let mut found = self.delete_session(profile)?;
        if adopted(profile) {
            found |= self.items.delete(LEGACY_ITEM)?;
            self.vault.delete(&Self::entry(profile, CREDENTIALS))?;
        } else {
            found |= self.vault.delete(&Self::entry(profile, CREDENTIALS))?;
        }
        Ok(found)
    }

    /// Remove the connector token of `tojfl mcp --http`. Whether there was one.
    pub fn delete_connector_token(&self) -> Result<bool, CliError> {
        self.own.delete(pk_cli_mcp::HTTP_TOKEN_ACCOUNT)
    }

    /// The keychain account of the password from before profiles, when it is there.
    pub fn password_before_profiles(&self) -> Result<Option<String>, CliError> {
        if let Some(e) = self.items.reach().failure() {
            return Err(e);
        }
        let found = match self.items.get_quiet(LEGACY_ITEM)? {
            QuietRead::Found(_) => true,
            QuietRead::Absent => false,
            _ => self.items.get(LEGACY_ITEM)?.is_some(),
        };
        Ok(found.then(|| LEGACY_ITEM.to_string()))
    }

    /// `auth key`: read every keychain item `profile`'s commands can need, so that each
    /// dialog of a new build is answered now and none is left for a run nobody watches.
    /// It stops at the first one that was not given.
    pub fn check_keys(&self, profile: &StoredProfile, args: &KeyArgs) -> Result<Keys, CliError> {
        let name = profile.name();
        let mut checks = vec![self.vault.check_key(args)?];
        if adopted(profile) && checks[0].failure().is_none() {
            checks.push(key::check_item(&self.items, LEGACY_ITEM, args, |_| Ok(()))?);
        }
        Ok(Keys(
            checks
                .into_iter()
                .map(|check| {
                    check
                        .in_command(&format!("{BIN} auth key --profile {name}"))
                        .map_failure(|e| in_commands(e, name))
                })
                .collect(),
        ))
    }
}

/// What the keychain did with each item ([`Store::check_keys`]).
pub struct Keys(Vec<KeyCheck>);

impl Keys {
    /// `auth-key/v1` of the first item that was not given, or else of the vault's key,
    /// with `items` for all that were asked for. The exit code.
    pub fn emit(&self, json: bool) -> i32 {
        let failed = self.0.iter().find(|c| c.failure().is_some());
        let shown = failed.unwrap_or(&self.0[0]);
        if json {
            let mut v = shown.to_json();
            let items = self.0.iter().map(|c| {
                let mut item = c.to_json();
                if let Some(item) = item.as_object_mut() {
                    item.retain(|k, _| {
                        ["account", "read", "outcome", "dialog_needed", "grant"]
                            .contains(&k.as_str())
                    });
                }
                item
            });
            v["items"] = Value::Array(items.collect());
            output::json(&v);
        } else {
            for check in &self.0 {
                check.render();
            }
        }
        match failed.and_then(KeyCheck::failure) {
            Some(e) => {
                if !json {
                    eprintln!("error: {e}");
                }
                e.exit_code()
            }
            None => 0,
        }
    }
}

/// In a tests' run (`TOJFL_TEST_KEYS`, feature `test-keys`), refuse a portal off this
/// machine, so that no test can reach the town's: a TOML a test forgot is the default
/// portal. Every other build allows any portal the config names.
pub fn test_portal_only(base_url: Option<&str>) -> Result<(), CliError> {
    #[cfg(feature = "test-keys")]
    if test_keys::dir()?.is_some() {
        let local = base_url.is_some_and(|u| u.starts_with("http://127.0.0.1:"));
        if !local {
            return Err(CliError::Usage(
                "a run with TOJFL_TEST_KEYS talks to a portal on 127.0.0.1 alone".into(),
            ));
        }
    }
    let _ = base_url;
    Ok(())
}

/// Whether `profile` adopted the password from before profiles.
pub fn adopted(profile: &StoredProfile) -> bool {
    profile.legacy_credential().is_some()
}

/// The error of a lost entry or a lost key, with tojfl's own command as the way out.
pub fn in_commands(e: CliError, profile: &ProfileName) -> CliError {
    match e.reason() {
        Some(KEY_UNUSABLE) => e.with_remedy(format!(
            "`{BIN} auth reset` removes every entry of the vault and its key, for every \
             profile, and the password from before profiles with them; then store the \
             passwords again with `{BIN} auth login --overwrite --profile <NAME>`"
        )),
        Some(Reason::CredentialUnreadable) => e.with_remedy(format!(
            "`{BIN} auth logout --forget --profile {profile}` removes it; then store the \
             password again with `{BIN} auth login --profile {profile}`"
        )),
        _ => e,
    }
}

/// The keychain of the black-box tests: files under their own home. Each `tojfl` a test
/// runs is a new build, which a keychain item would make macOS ask about. In a build with
/// the feature `test-keys` alone, which no release has, so no variable moves a secret of
/// an installed `tojfl` into a file.
#[cfg(feature = "test-keys")]
mod test_keys {
    use std::path::{Path, PathBuf};

    use pk_cli_auth::vault::KeyStore;
    use pk_cli_core::private_file::{self, Replace};
    use pk_cli_core::CliError;
    use pk_cli_secrets::{Reach, Secret};

    /// The test's `tojfl` directory, when `$TOJFL_TEST_KEYS` is set.
    pub fn dir() -> Result<Option<PathBuf>, CliError> {
        let set = |name| std::env::var_os(name).filter(|v| !v.is_empty());
        if set("TOJFL_TEST_KEYS").is_none() {
            return Ok(None);
        }
        match set("XDG_CONFIG_HOME") {
            Some(base) => Ok(Some(PathBuf::from(base).join(crate::BIN))),
            None => Err(CliError::Usage(
                "TOJFL_TEST_KEYS goes with XDG_CONFIG_HOME, so a test's sign-ins are never the \
                 owner's"
                    .into(),
            )),
        }
    }

    /// Owner-only files in an owner-only directory, one for each item.
    pub struct Files(PathBuf);

    impl Files {
        pub fn at(dir: &Path) -> Self {
            Self(dir.join("test-keys"))
        }
    }

    fn failed(e: std::io::Error) -> CliError {
        CliError::Keychain(format!("the test's key file: {e}"))
    }

    impl KeyStore for Files {
        fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
            match std::fs::read_to_string(self.0.join(account)) {
                Ok(v) => Ok(Some(Secret::new(v))),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(failed(e)),
            }
        }
        fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
            private_file::create_dir_all(&self.0).map_err(failed)?;
            let bytes = value.expose().as_bytes();
            private_file::write(&self.0.join(account), bytes, Replace::Always).map_err(failed)
        }
        fn delete(&self, account: &str) -> Result<bool, CliError> {
            match std::fs::remove_file(self.0.join(account)) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(failed(e)),
            }
        }
        fn reach(&self) -> Reach {
            Reach::Reachable
        }
    }

    #[cfg(all(test, unix))]
    #[test]
    fn the_files_are_the_owners_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let keys = Files::at(dir.path());
        keys.set("portal-password", &Secret::new("dummy")).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&keys.0), 0o700);
        assert_eq!(mode(&keys.0.join("portal-password")), 0o600);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pk_cli_auth::password_guard::{send_password, Sender, Unsigned, Why};
    use pk_cli_auth::vault::MemoryKeys;

    /// `old`, which adopted the password from before profiles, and `new`.
    fn profiles() -> (StoredProfile, StoredProfile) {
        let mut profiles = Profiles::default();
        let name = |n: &str| ProfileName::parse(n).unwrap();
        profiles.adopt_legacy(name("old"), LEGACY_ITEM).unwrap();
        profiles.add(name("new"));
        let stored = |n: &str| profiles.stored(&name(n)).unwrap();
        (stored("old"), stored("new"))
    }

    fn store() -> (Arc<MemoryKeys>, Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(MemoryKeys::new());
        (keys.clone(), Store::at(keys, dir.path()), dir)
    }

    fn session() -> Session {
        Session {
            cookies: vec![Sensitive::new(".DOTNETNUKE=dummy")],
            base_url: "https://portal.invalid".into(),
            username: "someone".into(),
            saved_at: 1,
        }
    }

    #[test]
    fn the_adopted_password_stays_in_its_item_and_the_rest_goes_to_the_vault() {
        let (keys, store, _dir) = store();
        let (old, new) = profiles();
        assert_eq!(store.password_before_profiles().unwrap(), None);
        keys.set(LEGACY_ITEM, &Secret::new("dummy-one")).unwrap();
        assert_eq!(
            store.password_before_profiles().unwrap().as_deref(),
            Some(LEGACY_ITEM)
        );
        let before = store.get(&old).unwrap();
        assert_eq!(
            before.password.as_ref().map(Sensitive::expose),
            Some("dummy-one")
        );
        let now = Credentials::new_password("someone", &Secret::new("dummy-two")).unwrap();
        store.put(&old, &before, &now).unwrap();
        assert_eq!(
            keys.get(LEGACY_ITEM).unwrap().unwrap().expose(),
            "dummy-two"
        );
        store.put_session(&old, &session()).unwrap();
        assert_eq!(store.vault.entry_count().unwrap(), 2);
        assert!(store.get(&old).unwrap() == now);
        assert!(store.get(&new).unwrap() == Credentials::default());
        assert!(store.session(&new).unwrap().is_none());
        assert!(store.delete(&old).unwrap());
        assert!(keys.get(LEGACY_ITEM).unwrap().is_none());
        assert_eq!(store.vault.entry_count().unwrap(), 0);
    }

    #[test]
    fn another_profile_has_entries_of_its_own() {
        let (keys, store, _dir) = store();
        let (_, new) = profiles();
        let creds = Credentials::new_password("another", &Secret::new("dummy")).unwrap();
        store.put(&new, &Credentials::default(), &creds).unwrap();
        store.put_session(&new, &session()).unwrap();
        assert!(store.get(&new).unwrap() == creds);
        assert!(keys.get(LEGACY_ITEM).unwrap().is_none());
        assert!(store.delete(&new).unwrap());
        assert_eq!(store.vault.entry_count().unwrap(), 0);
        assert!(!store.delete(&new).unwrap());
    }

    /// A keychain that refuses to store the password, as a person can.
    struct NoPassword(MemoryKeys);

    impl KeyStore for NoPassword {
        fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
            self.0.get(account)
        }
        fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
            match account {
                LEGACY_ITEM => Err(CliError::Keychain("denied".into())),
                _ => self.0.set(account, value),
            }
        }
        fn delete(&self, account: &str) -> Result<bool, CliError> {
            self.0.delete(account)
        }
    }

    /// A new password whose item could not be written leaves the old one's record: a
    /// refused password stays stopped.
    #[test]
    fn a_record_outlives_a_password_that_was_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(NoPassword(MemoryKeys::new()));
        keys.0.set(LEGACY_ITEM, &Secret::new("refused")).unwrap();
        let store = Store::at(keys.clone(), dir.path());
        let (old, _) = profiles();
        let before = store.get(&old).unwrap();
        let mut refused = before.clone();
        let _ = send_password(
            &mut refused,
            |c| &mut c.beside.guard,
            1_800_000_000,
            Sender::Run,
            |_| Ok(()),
            |_| unreachable!(),
            |_| -> Result<(), _> {
                Err(Unsigned::because(Why::Refused, CliError::Auth("no".into())))
            },
        );
        store.put(&old, &before, &refused).unwrap();
        let new = Credentials::new_password("someone", &Secret::new("fresh")).unwrap();
        assert!(store.put(&old, &refused, &new).is_err());
        let now = store.get(&old).unwrap();
        assert!(now.beside.guard.record().is_some(), "the record went");
        assert_eq!(
            now.password.as_ref().map(Sensitive::expose),
            Some("refused")
        );
    }

    #[test]
    fn no_secret_is_debug_printed() {
        let creds = Credentials::new_password("u", &Secret::new("dummy-secret")).unwrap();
        let mut s = session();
        s.cookies = vec![Sensitive::new("dummy-cookie")];
        let dbg = format!("{creds:?} {s:?}");
        assert!(
            !dbg.contains("dummy-secret") && !dbg.contains("dummy-cookie"),
            "{dbg}"
        );
    }

    /// `auth key` asks for the item the adopted profile's password is in, after the
    /// vault's key.
    #[test]
    fn a_key_check_asks_for_every_item() {
        let (keys, store, _dir) = store();
        let (old, new) = profiles();
        keys.set(LEGACY_ITEM, &Secret::new("dummy")).unwrap();
        let asked = |p: &StoredProfile| -> Vec<String> {
            let keys = store.check_keys(p, &KeyArgs::default()).unwrap();
            keys.0.iter().map(|c| c.account.clone()).collect()
        };
        assert_eq!(asked(&old), ["vault-key", LEGACY_ITEM]);
        assert_eq!(asked(&new), ["vault-key"]);
    }
}
