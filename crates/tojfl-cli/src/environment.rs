//! The Claude Desktop extension's login, used while no profile exists: what came of its
//! password's last try, kept in the vault so that a refusal outlives the server. Claude
//! Desktop starts a new server at each launch, and one kept in memory would be sent
//! again at every start.
//!
//! The entry names the username and holds an HMAC-SHA256 of the password, under a
//! random key kept in the same entry, never the password or a plain hash of it. The
//! entry is encrypted under the vault's key, so neither the key nor the hash can be
//! read without it. Another username or password starts a new record.

use hmac::{Hmac, Mac};
use pk_cli_auth::password_guard::{send_password, PasswordBlock, PasswordGuard, Sender, Unsigned};
use pk_cli_auth::vault::Held;
use pk_cli_core::CliError;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::credentials::{Sensitive, Store};
use crate::BIN;
use pk_cli_secrets::Secret;

/// The vault entry of the extension's login. No profile's entry has this name: those
/// are `<storage name>/credentials`.
pub const ENTRY: &str = "environment-login";

/// What is kept of the extension's login.
#[derive(Serialize, Deserialize)]
pub struct Record {
    pub username: String,
    /// The HMAC key, 32 random bytes as hex.
    mac_key: Sensitive,
    /// HMAC-SHA256 of the password under `mac_key`, as hex.
    mac: String,
    #[serde(flatten)]
    pub guard: PasswordGuard,
}

impl Record {
    fn new(username: &str, password: &Secret) -> Result<Record, CliError> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key)
            .map_err(|e| CliError::Other(format!("the system random source failed: {e}")))?;
        let mac_key = Sensitive::new(hex(&key));
        key.fill(0);
        Ok(Record {
            username: username.to_string(),
            mac: mac(&mac_key, password),
            mac_key,
            guard: PasswordGuard::for_new_password()?,
        })
    }

    /// Whether this is the record of `username` with `password`.
    fn is_of(&self, username: &str, password: &Secret) -> bool {
        let given = mac(&self.mac_key, password);
        self.username == username && constant_eq(given.as_bytes(), self.mac.as_bytes())
    }
}

fn mac(key: &Sensitive, password: &Secret) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key.expose().as_bytes())
        .expect("HMAC takes a key of any length");
    m.update(password.expose().as_bytes());
    hex(&m.finalize().into_bytes())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

impl Store {
    /// The extension's record as the vault holds it: also one that does not read.
    pub fn held(&self) -> Result<Held<Record>, CliError> {
        self.vault.held_json::<Record>(ENTRY)
    }

    /// Remove the extension's record, under the lock every send holds. Whether there
    /// was one.
    pub fn clear_environment(&self) -> Result<bool, CliError> {
        self.lock.hold(|| self.vault.delete(ENTRY))
    }
}

/// Where the record is kept: the vault, or a test's memory.
pub trait Kept {
    /// `f` under the lock every send of a password holds.
    fn locked<T>(&self, f: impl FnOnce() -> Result<T, CliError>) -> Result<T, CliError>;
    fn load(&self) -> Result<Option<Record>, CliError>;
    fn save(&self, record: &Record) -> Result<(), CliError>;
}

impl Kept for Store {
    fn locked<T>(&self, f: impl FnOnce() -> Result<T, CliError>) -> Result<T, CliError> {
        self.lock.hold(f)
    }

    /// A record that does not read is an error, as a profile's is: whether the password
    /// may go out again is a person's to say, not a damaged file's.
    fn load(&self) -> Result<Option<Record>, CliError> {
        self.held()?.into_result().map_err(|e| {
            CliError::Auth(format!(
                "what came of the extension's last try could not be read, so its password is \
                 not sent: {}",
                e.message()
            ))
            .because(pk_cli_core::Reason::CredentialUnreadable)
            .with_remedy(format!(
                "`{BIN} auth retry` asks, then removes it so that the extension's next tool \
                     call sends the password once more; `{BIN} auth reset` removes everything \
                     tojfl keeps"
            ))
        })
    }

    fn save(&self, record: &Record) -> Result<(), CliError> {
        self.vault.put_json(ENTRY, record)
    }
}

/// Send the extension's password once, unless an earlier try of the same username and
/// password stops it.
pub fn send<S>(
    kept: &impl Kept,
    username: &str,
    password: &Secret,
    now: u64,
    login: impl FnOnce(&Secret) -> Result<S, Unsigned>,
) -> Result<S, CliError> {
    kept.locked(|| {
        let mut record = match kept.load()? {
            Some(record) if record.is_of(username, password) => record,
            _ => Record::new(username, password)?,
        };
        let done = send_password(
            &mut record,
            |r| &mut r.guard,
            now,
            Sender::Run,
            |r| kept.save(r),
            |block| blocked(username, block),
            |_| login(password),
        );
        if done.is_ok() {
            kept.save(&record)?;
        }
        done
    })
}

/// The error of a tool call that sends nothing.
pub fn blocked(username: &str, block: &PasswordBlock) -> CliError {
    CliError::Auth(format!(
        "the portal password in the extension's settings for {username} was sent on {}, and the portal \
         {}; it is not sent again, also after a restart, since failed sign-ins can lock the \
         account",
        block.at,
        block.why.said()
    ))
    .because(block.why.reason())
    .with_remedy(format!(
        "put the right password in the extension's settings, which starts afresh, or run \
         `{BIN} auth retry` to let it be sent once more. Better: run `{BIN} profiles adopt \
         <NAME>` or `{BIN} profiles add <NAME>` with `{BIN} auth login --profile <NAME>`, and \
         put <NAME> in the extension's profile field"
    ))
}

#[cfg(test)]
pub mod tests {
    use std::cell::RefCell;

    use super::*;

    /// The record in memory, as JSON, as the vault would hold it.
    #[derive(Default)]
    pub struct Memory(pub RefCell<Option<String>>);

    impl Kept for Memory {
        fn locked<T>(&self, f: impl FnOnce() -> Result<T, CliError>) -> Result<T, CliError> {
            f()
        }
        fn load(&self) -> Result<Option<Record>, CliError> {
            Ok(self
                .0
                .borrow()
                .as_ref()
                .map(|t| serde_json::from_str(t).unwrap()))
        }
        fn save(&self, record: &Record) -> Result<(), CliError> {
            *self.0.borrow_mut() = Some(serde_json::to_string(record).unwrap());
            Ok(())
        }
    }

    #[test]
    fn the_record_holds_neither_the_password_nor_a_plain_hash_of_it() {
        let password = Secret::new("dummy-password");
        let record = Record::new("me@example.com", &password).unwrap();
        let text = serde_json::to_string(&record).unwrap();
        assert!(!text.contains("dummy-password"), "{text}");
        assert!(record.is_of("me@example.com", &password));
        assert!(!record.is_of("me@example.com", &Secret::new("another")));
        assert!(!record.is_of("you@example.com", &password));
        // Two records of one password do not match each other's hash.
        let other = Record::new("me@example.com", &password).unwrap();
        assert_ne!(record.mac, other.mac);
    }

    /// A refused password of the extension is not sent again, also by a server started
    /// later; another password is.
    #[test]
    fn a_refused_extension_password_is_sent_once() {
        use pk_cli_auth::password_guard::Why;
        let kept = Memory::default();
        let sent = std::cell::Cell::new(0);
        let refuse = |_: &Secret| -> Result<(), Unsigned> {
            sent.set(sent.get() + 1);
            let e = CliError::Auth("no".into()).because(Why::Refused.reason());
            Err(Unsigned::because(Why::Refused, e))
        };
        let password = Secret::new("dummy-one");
        for _ in 0..3 {
            let e = send(&kept, "someone", &password, 1_800_000_000, refuse).unwrap_err();
            assert_eq!(e.reason(), Some(Why::Refused.reason()));
        }
        assert_eq!(sent.get(), 1);
        let text = kept.0.borrow().clone().unwrap();
        assert!(!text.contains("dummy-one"), "{text}");
        let other = Secret::new("dummy-two");
        send(&kept, "someone", &other, 1_800_000_000, |_| Ok(())).unwrap();
        assert_eq!(sent.get(), 1);
        assert!(kept.load().unwrap().unwrap().guard.record().is_none());
    }
}
