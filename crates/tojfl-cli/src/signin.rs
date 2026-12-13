//! One profile's portal login as one command uses it: its stored session, and the one
//! place that sends its password ([`Account::send`]).
//!
//! A command reads with the session the profile kept. When the portal has ended it,
//! the SDK asks [`Account`] (its [`Renew`]) to sign in again: once in the run
//! (`RunRenewal`), under the refresh lock, and never with a password whose last try did
//! not sign in (`pk_cli_auth::password_guard`).

use std::cell::RefCell;

use pk_cli_auth::password_guard::{send_password, PasswordBlock, Sender, Unsigned, Why};
use pk_cli_auth::profile::store_renewal;
use pk_cli_auth::reauth::RunRenewal;
use pk_cli_config::profile::{ProfileName, Profiles, StoredProfile};
use pk_cli_core::{CliError, Reason};
use tojfl_sdk::auth::Failed;
use tojfl_sdk::{Portal, Renew};

use crate::config::{self, Config};
use crate::credentials::{adopted, Credentials, Sensitive, Session, Store};
use crate::errors;
use crate::BIN;

/// Seconds since 1970.
pub fn now() -> u64 {
    // The tests' clock, to reach the pause after an unknown outcome; in a build with the
    // feature `test-keys` alone, which no release has.
    #[cfg(feature = "test-keys")]
    if let Some(t) = std::env::var("TOJFL_TEST_NOW")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return t;
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The account of the profile a command was started with.
pub struct Account {
    pub store: Store,
    pub profile: StoredProfile,
    /// The TOML's shared settings, with the profile's account as `default_account`.
    pub portal_cfg: tojfl_sdk::Config,
    username: RefCell<Option<String>>,
    /// Whose an adopted password is that does not say: the TOML's username when the
    /// command started.
    earlier: Option<String>,
    /// The sign-in as this command read or wrote it last, under the lock.
    written: RefCell<Credentials>,
    /// The session this command reads with.
    used: RefCell<Option<Vec<String>>>,
    /// This command's one renewal: one that failed is not tried again.
    renewal: RunRenewal,
}

impl Account {
    /// The account of `profile`. `toml` is the shared settings as this command loaded
    /// them; `account` is `--account`, which wins over the profile's own.
    pub fn new(
        cfg: &Config,
        profile: StoredProfile,
        toml: &tojfl_sdk::Config,
        account: Option<&str>,
    ) -> Result<Self, CliError> {
        let username = config::username(cfg, &profile)?;
        let earlier = username.clone().filter(|_| adopted(&profile));
        let mut portal_cfg = toml.clone();
        portal_cfg.username = None;
        portal_cfg.password = None;
        portal_cfg.default_account = match account.filter(|a| !a.trim().is_empty()) {
            Some(a) => Some(a.to_string()),
            None => config::default_account(cfg, &profile)?,
        };
        Ok(Self {
            store: Store::open()?,
            profile,
            portal_cfg,
            username: RefCell::new(username),
            earlier,
            written: RefCell::default(),
            used: RefCell::default(),
            renewal: RunRenewal::new(),
        })
    }

    pub fn name(&self) -> &ProfileName {
        self.profile.name()
    }

    pub fn configured_username(&self) -> Option<String> {
        self.username.borrow().clone()
    }

    /// A username the profile was given while this command runs.
    pub fn set_username(&self, username: &str) {
        *self.username.borrow_mut() = Some(username.to_string());
    }

    /// The portal username, for a command that signs in.
    pub fn username(&self) -> Result<String, CliError> {
        self.configured_username().ok_or_else(|| {
            let name = self.name();
            CliError::Usage(format!(
                "no portal username is configured for profile `{name}`"
            ))
            .with_remedy(format!(
                "run `{BIN} auth login --username <USERNAME> --profile {name}`"
            ))
        })
    }

    fn profiles(&self) -> Result<Profiles, CliError> {
        Ok(Config::load()?.profiles)
    }

    /// Refuse a sign-in stored for another username than the one configured now: its
    /// password would go out under the wrong name, and its session is another login's.
    pub fn check_owner(&self, stored: &Credentials) -> Result<(), CliError> {
        let theirs = stored.beside.username.as_ref().or(self.earlier.as_ref());
        self.same_login(theirs.filter(|_| stored.password.is_some()))
    }

    fn same_login(&self, theirs: Option<&String>) -> Result<(), CliError> {
        let now = self.configured_username();
        let (Some(theirs), Some(now)) = (theirs, &now) else {
            return Ok(());
        };
        if theirs.eq_ignore_ascii_case(now) {
            return Ok(());
        }
        let name = self.name();
        Err(CliError::Auth(format!(
            "the sign-in stored for profile `{name}` is of another username than the one \
             configured for it now; nothing was sent"
        ))
        .because(Reason::AccountMismatch)
        .with_remedy(format!(
            "store the password of this username with `{BIN} auth login --overwrite --profile \
             {name}`, or set the earlier username again with `{BIN} config set username \
             <USERNAME> --profile {name}`"
        )))
    }

    /// Write into an adopted entry whose it is, before `config` changes the name that
    /// says so now.
    pub fn record_owner(&self) -> Result<(), CliError> {
        let Some(owner) = &self.earlier else {
            return Ok(());
        };
        let stored = self.stored()?;
        if stored.beside.username.is_some() || stored.password.is_none() {
            return Ok(());
        }
        self.store.lock.hold(|| {
            let mut latest = self.latest()?;
            latest.beside.username.get_or_insert_with(|| owner.clone());
            self.put(&latest)
        })
    }

    /// All that is stored, without the lock: to look at.
    pub fn stored(&self) -> Result<Credentials, CliError> {
        self.store.get(&self.profile)
    }

    /// All that is stored, to change. The lock is held.
    pub fn latest(&self) -> Result<Credentials, CliError> {
        let latest = self.stored()?;
        *self.written.borrow_mut() = latest.clone();
        Ok(latest)
    }

    /// Write what differs from the last read or write, while the profile is still there.
    /// The lock is held.
    pub fn put(&self, creds: &Credentials) -> Result<(), CliError> {
        store_renewal(
            || self.profiles(),
            &self.profile,
            |_| self.store.put(&self.profile, &self.written.borrow(), creds),
        )?;
        *self.written.borrow_mut() = creds.clone();
        Ok(())
    }

    /// The stored session that this command may read with: this profile's username's,
    /// for this portal. Another login's is an error; one for another portal is none.
    pub fn session(&self) -> Result<Option<Session>, CliError> {
        let Some(session) = self.store.session(&self.profile)? else {
            return Ok(None);
        };
        self.same_login(Some(&session.username))?;
        Ok(Some(session).filter(|s| s.base_url == self.base_url()))
    }

    fn base_url(&self) -> String {
        self.portal_cfg
            .base_url
            .clone()
            .unwrap_or_else(|| tojfl_sdk::pages::BASE_URL.to_string())
    }

    /// The portal with the stored session, which signs in again when it has ended.
    pub fn portal(&self) -> Result<Portal<'_>, CliError> {
        // First, so a refused URL costs no keychain read.
        Portal::without_session(&self.portal_cfg).map_err(errors::cli)?;
        let cookies = self.session()?.map(|s| s.cookies()).unwrap_or_default();
        let portal = Portal::with_session(&self.portal_cfg, &cookies).map_err(errors::cli)?;
        *self.used.borrow_mut() = Some(cookies);
        Ok(portal.renewing(self))
    }

    /// The portal with no session, to sign in on.
    pub fn fresh_portal(&self) -> Result<Portal<'static>, CliError> {
        Portal::without_session(&self.portal_cfg).map_err(errors::cli)
    }

    /// A new session from the stored password, for a command that nobody has to watch.
    fn sign_in_again(&self, portal: &Portal<'_>) -> Result<(), CliError> {
        let name = self.name();
        let login = format!("run `{BIN} auth login --profile {name}`");
        if self.portal_cfg.auto_login == Some(false) {
            return Err(CliError::Auth(
                "the portal session has ended, and auto_login is off".into(),
            )
            .with_remedy(login));
        }
        self.username()?;
        self.store.lock.hold(|| {
            let profiles = self.profiles()?;
            let current = profiles.holder(&self.profile)?;
            if profiles.settings::<config::Settings>(&current)?.signed_out {
                return Err(CliError::Auth(format!(
                    "profile `{name}` was signed out with `{BIN} auth logout`, so no command \
                     signs it in by itself"
                ))
                .because(Reason::NoCredential)
                .with_remedy(login.clone()));
            }
            // Another command signed in while this one waited.
            if let Some(session) = self.session()? {
                let cookies = session.cookies();
                if Some(&cookies) != self.used.borrow().as_ref() {
                    portal.seed_session(&cookies);
                    *self.used.borrow_mut() = Some(cookies);
                    return Ok(());
                }
            }
            let mut latest = self.latest()?;
            self.check_owner(&latest)?;
            self.send(&mut latest, Sender::Run, portal)
        })
    }

    /// Send the stored password, once, on `portal`, and store what came of it and the
    /// session it got. The lock is held and `latest` was read under it. Every password
    /// goes through here.
    pub fn send(
        &self,
        latest: &mut Credentials,
        sender: Sender<'_>,
        portal: &Portal<'_>,
    ) -> Result<(), CliError> {
        let username = self.username()?;
        if latest.password.is_none() {
            let name = self.name();
            return Err(
                CliError::Auth(format!("no password is stored for profile `{name}`"))
                    .because(Reason::NoCredential)
                    .with_remedy(format!("run `{BIN} auth login --profile {name}`")),
            );
        }
        send_password(
            latest,
            |l| &mut l.beside.guard,
            now(),
            sender,
            |l| self.put(l),
            |block| self.blocked(block),
            |l| {
                let password = l.password.as_ref().map_or("", Sensitive::expose);
                portal.sign_in(&username, password).map_err(unsigned)
            },
        )?;
        // The portal took it: nothing that fails from here on speaks against it.
        latest.beside.username = Some(username.clone());
        self.put(latest)?;
        let session = Session {
            cookies: portal
                .session_cookies()
                .into_iter()
                .map(Sensitive::new)
                .collect(),
            base_url: self.base_url(),
            username,
            saved_at: now(),
        };
        store_renewal(
            || self.profiles(),
            &self.profile,
            |_| self.store.put_session(&self.profile, &session),
        )?;
        *self.used.borrow_mut() = Some(session.cookies());
        // A signed-out profile is signed in again. The session is stored: a failure here
        // costs the sign-in nothing, and the next `auth login` clears the mark.
        let clear = || -> Result<(), CliError> {
            let profiles = self.profiles()?;
            let name = profiles.holder(&self.profile)?;
            if profiles.settings::<config::Settings>(&name)?.signed_out {
                config::update_settings(&name, |s| s.signed_out = false)?;
            }
            Ok(())
        };
        if let Err(e) = clear() {
            eprintln!("warning: signed in, but the profile still reads as signed out: {e}");
        }
        Ok(())
    }

    /// The error of a command that sends nothing, since of what came of an earlier try.
    pub fn blocked(&self, block: &PasswordBlock) -> CliError {
        let name = self.name();
        CliError::Auth(format!(
            "the password stored for profile `{name}` was sent on {}, and the portal {}; it \
             was not sent again, since failed sign-ins can lock the account",
            block.at,
            block.why.said()
        ))
        .because(block.why.reason())
        .with_remedy(self.way_on(block))
    }

    /// What a person can do about `block`.
    fn way_on(&self, block: &PasswordBlock) -> String {
        let name = self.name();
        let new = format!("`{BIN} auth login --overwrite --profile {name}`");
        let retry = format!("`{BIN} auth retry --profile {name}`");
        // The release before profiles writes the password this profile reads, and knows
        // nothing of the record.
        let changed = match adopted(&self.profile) {
            true => format!(
                ". If a release before 0.6.0 stored another password since, {retry} sends that one"
            ),
            false => String::new(),
        };
        match (block.why, &block.again_at) {
            (Why::OutcomeUnknown, Some(_)) => {
                format!("a command after that sends it once more by itself, and {retry} now")
            }
            (Why::OutcomeUnknown, None) => {
                format!("{retry} sends it once more; with another password, {new}")
            }
            (Why::Refused, _) => {
                format!("with the password you use at the portal, {new}{changed}")
            }
            (Why::Locked, _) => format!(
                "have the town unlock the account first; then {retry}, or with another \
                 password {new}"
            ),
            (Why::NeedsPerson, _) => format!(
                "sign in at utilitybill.jupiter.fl.us and do what it asks; then {new} with the \
                 password it ends with"
            ),
        }
    }
}

impl Renew for Account {
    fn renew(&self, portal: &Portal<'_>) -> tojfl_sdk::Result<()> {
        self.renewal
            .renew(|| self.sign_in_again(portal))
            .map_err(tojfl_sdk::Error::Caller)
    }
}

/// What a failed sign-in says of the password.
pub fn unsigned(failed: Failed) -> Unsigned {
    let judged =
        |why: Why, m: String| Unsigned::because(why, CliError::Auth(m).because(why.reason()));
    match failed {
        Failed::NotSent(e) => Unsigned::untried(errors::cli(e)),
        Failed::Unknown(e) => Unsigned::because(
            Why::OutcomeUnknown,
            CliError::Upstream(format!(
                "the password was sent and no answer says whether it was right: {e}"
            ))
            .because(Why::OutcomeUnknown.reason()),
        ),
        Failed::Refused(m) => judged(Why::Refused, m),
        Failed::Locked(m) => judged(Why::Locked, m),
        Failed::NeedsPerson(m) => judged(Why::NeedsPerson, m),
    }
}
