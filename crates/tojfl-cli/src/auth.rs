//! `tojfl auth`: signing a profile in and out, and what is known of its sign-in. Every
//! password goes out through `Account::send`.

use std::io::{IsTerminal, Read};

use pk_cli_auth::password_guard::{RetryArgs, RetryDone, Sender};
use pk_cli_auth::{AuthMethod, AuthStatus};
use pk_cli_core::{confirm, output, CliError, CommonArgs};
use pk_cli_secrets::Secret;
use serde_json::json;

use crate::cli::LoginArgs;
use crate::config;
use crate::credentials::Credentials;
use crate::errors;
use crate::signin::Account;
use crate::BIN;

fn stdin_is_tty() -> bool {
    std::io::stdin().is_terminal()
}

fn say(common: &CommonArgs, text: impl FnOnce() -> String) {
    if !common.quiet {
        eprintln!("{}", text());
    }
}

fn read_stdin() -> Result<Secret, CliError> {
    let mut buf = String::new();
    std::io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| CliError::Other(format!("reading the password from stdin: {e}")))?;
    Ok(Secret::new(buf.trim_end_matches(['\n', '\r'])))
}

fn prompt_password(prompt: &str) -> Result<Secret, CliError> {
    rpassword::prompt_password(prompt)
        .map(Secret::new)
        .map_err(|e| CliError::Other(format!("reading the password: {e}")))
}

fn prompt_line(prompt: &str) -> Result<String, CliError> {
    use std::io::Write;
    eprint!("{prompt}");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| CliError::Other(format!("reading input: {e}")))?;
    Ok(line.trim().to_string())
}

/// The profile's username: the configured one, or for a profile that has none
/// `--username`, which is kept as its own.
fn username(account: &Account, given: Option<&str>, interactive: bool) -> Result<String, CliError> {
    let given = given.map(str::trim).filter(|u| !u.is_empty());
    let name = account.name();
    match (account.configured_username(), given) {
        (Some(now), Some(given)) if !now.eq_ignore_ascii_case(given) => {
            Err(CliError::Usage(format!(
                "profile `{name}` is for another username; another login is another profile \
                 (`{BIN} profiles add <NAME>`), or change this one's with `{BIN} config set \
                 username <USERNAME> --profile {name}`"
            )))
        }
        (Some(now), _) => Ok(now),
        (None, Some(given)) => keep_username(account, given),
        (None, None) if interactive => keep_username(account, &prompt_line("Portal username: ")?),
        (None, None) => Err(CliError::Usage(format!(
            "no portal username is configured for profile `{name}`: pass --username <USERNAME>"
        ))),
    }
}

fn keep_username(account: &Account, username: &str) -> Result<String, CliError> {
    if username.is_empty() {
        return Err(CliError::Usage("the username is empty".into()));
    }
    config::set_username(&account.profile, Some(username))?;
    account.set_username(username);
    Ok(username.to_string())
}

/// `auth login`: with a password given, it is stored with the try it gets, so a refused
/// one is on record and not sent again. Without one, the stored one is tried, unless an
/// earlier try stopped it.
pub fn login(common: &CommonArgs, args: &LoginArgs, account: &Account) -> Result<(), CliError> {
    // The password goes to this host, so refuse it before asking for the password.
    account.fresh_portal()?;
    let interactive = stdin_is_tty();
    let given = match args.password_stdin {
        true => Some(read_stdin()?),
        false => None,
    };
    account.store.before_signin(&account.profile)?;
    let stored = account.stored()?;
    let username = username(account, args.username.as_deref(), interactive)?;
    let password = match given {
        Some(p) => Some(p),
        None if stored.password.is_none() || args.overwrite => {
            if !interactive {
                return Err(CliError::Usage(
                    "no password: pass --password-stdin, or run at a terminal".into(),
                ));
            }
            Some(prompt_password("Portal password: ")?)
        }
        None => None,
    };
    if password.as_ref().is_some_and(|p| p.expose().is_empty()) {
        return Err(CliError::Usage("empty password — nothing stored".into()));
    }
    if password.is_some() && stored.password.is_some() && !args.overwrite {
        return Err(CliError::Usage(format!(
            "a password is already stored for profile `{}` — pass --overwrite to replace it",
            account.name()
        )));
    }
    account.store.lock.hold(|| {
        let mut latest = account.latest()?;
        match &password {
            Some(new) => latest = Credentials::new_password(&username, new)?,
            None => account.check_owner(&latest)?,
        }
        if let Some(block) = latest.beside.guard.record() {
            return Err(account.blocked(block));
        }
        // A live cookie would keep the portal from showing the login form.
        let portal = account.fresh_portal()?;
        account.send(&mut latest, Sender::Run, &portal)
    })?;
    if common.json {
        output::json(&json!({
            "status": "ok",
            "profile": account.name().as_str(),
            "username": username,
            // The password is always stored now.
            "credentials_saved": true,
        }));
    } else {
        say(common, || {
            format!(
                "signed in as {username}; session stored for profile `{}`",
                account.name()
            )
        });
    }
    Ok(())
}

/// `auth logout`: the session goes, by name, so a lost key is no obstacle. With
/// `--forget` all that is kept for the profile goes. The profile stays listed.
pub fn logout(common: &CommonArgs, forget: bool, account: &Account) -> Result<(), CliError> {
    let name = account.name();
    // First: from here on no command signs the profile in by itself, also one that
    // waits for the lock now.
    config::update_settings(name, |s| s.signed_out = true)?;
    let removed = match forget {
        true => {
            let found = account
                .store
                .lock
                .forget(|| account.store.delete(&account.profile))?;
            account.store.vault.clear_if_empty()?;
            found
        }
        false => account
            .store
            .lock
            .forget(|| account.store.delete_session(&account.profile))?,
    };
    let token = match forget {
        true => Some(account.store.delete_connector_token()),
        false => None,
    };
    let token_removed = matches!(token, Some(Ok(true)));
    if token_removed {
        eprintln!("{}", pk_cli_mcp::stop_note(BIN));
    }
    if let Some(Err(e)) = token {
        return Err(CliError::Keychain(format!(
            "the connector token of `{BIN} mcp --http` could not be removed ({}) and would still \
             open the connector; run `{BIN} auth logout --forget --profile {name}` again",
            e.message()
        )));
    }
    if common.json {
        output::json(&json!({
            "status": "ok",
            "profile": name.as_str(),
            "forgot_password": forget,
            "connector_token_removed": token_removed,
            "removed": removed,
        }));
    } else {
        say(common, || match forget {
            true => format!("signed out; the password of profile `{name}` was removed"),
            false => format!(
                "signed out; the password of profile `{name}` is kept (--forget removes it)"
            ),
        });
    }
    Ok(())
}

/// `auth status`: what is stored, and whether the stored session still opens the
/// portal's pages. It never sends the password.
pub fn status(common: &CommonArgs, account: &Account) -> Result<(), CliError> {
    let stored = account.stored()?;
    let mismatch = account
        .check_owner(&stored)
        .and_then(|()| account.session().map(drop))
        .err();
    let session = match &mismatch {
        Some(_) => None,
        None => account.session()?,
    };
    let valid = match &session {
        None => false,
        Some(session) => tojfl_sdk::Portal::with_session(&account.portal_cfg, &session.cookies())
            .and_then(|portal| portal.is_authenticated())
            .map_err(errors::cli)?,
    };
    let mut st = AuthStatus::new(true, valid, AuthMethod::Password);
    st.username = account.configured_username();
    st.session_valid = Some(valid);
    st.credential_in_keychain = Some(stored.password.is_some());
    let record = stored.beside.guard.record();
    if common.json {
        let mut v = st.to_json();
        v["profile"] = json!(account.name().as_str());
        if let Some(block) = record {
            v["password_block"] = serde_json::to_value(block.status())
                .map_err(|e| CliError::Other(format!("encoding the status: {e}")))?;
        }
        if let Some(e) = &mismatch {
            v["mismatch"] = e.to_json()["error"].clone();
        }
        output::json(&v);
    } else {
        st.render();
    }
    if !common.quiet {
        if let Some(block) = record {
            eprintln!("{}", account.blocked(block));
        }
        if let Some(e) = &mismatch {
            eprintln!("{e}");
        }
    }
    Ok(())
}

/// `auth retry`: a person has the stored password sent once more, after a try that
/// stops every command from doing so.
pub fn retry(common: &CommonArgs, args: &RetryArgs, account: &Account) -> Result<(), CliError> {
    let name = account.name();
    // First: with nothing on record this sends nothing, and needs no confirmation.
    let stored = account.stored()?;
    let Some(block) = stored.beside.guard.record().cloned() else {
        let has_session = account.store.session(&account.profile)?.is_some();
        let done = RetryDone::nothing(has_session, None);
        return said(common, &done, || {
            format!("nothing to retry: no failed try holds back the password of profile `{name}`")
        });
    };
    confirm::require_confirmable(
        args.force,
        common.interactive(),
        "send the stored password once more",
    )?;
    confirm::confirm(
        args.force,
        &format!(
            "The password was sent on {} and the portal {}. Send it once more? Failed sign-ins \
             can lock the account",
            block.at,
            block.why.said()
        ),
    )?;
    account.store.lock.hold(|| {
        let mut latest = account.latest()?;
        account.check_owner(&latest)?;
        let portal = account.fresh_portal()?;
        account.send(&mut latest, Sender::Person(&block), &portal)
    })?;
    said(common, &RetryDone::new(None), || {
        format!("signed in; session stored for profile `{name}`")
    })
}

/// `auth-retry/v1`.
fn said(
    common: &CommonArgs,
    done: &RetryDone,
    text: impl FnOnce() -> String,
) -> Result<(), CliError> {
    if common.json {
        let v = serde_json::to_value(done)
            .map_err(|e| CliError::Other(format!("encoding the answer: {e}")))?;
        output::json(&v);
    } else if !common.quiet {
        eprintln!("{}", text());
    }
    Ok(())
}

/// `config set-password`: a password stored as it is given, tried by the next command
/// that signs in.
pub fn set_password(common: &CommonArgs, account: &Account) -> Result<(), CliError> {
    let username = account.username()?;
    let secret = match stdin_is_tty() {
        true => prompt_password("Portal password: ")?,
        false => read_stdin()?,
    };
    if secret.expose().is_empty() {
        return Err(CliError::Usage("empty password — nothing stored".into()));
    }
    account.store.before_signin(&account.profile)?;
    account.store.lock.hold(|| {
        account.latest()?;
        account.put(&Credentials::new_password(&username, &secret)?)
    })?;
    say(common, || {
        format!("password stored for profile `{}`", account.name())
    });
    Ok(())
}

/// `config clear-password`: the profile's password and its record go; its session stays.
pub fn clear_password(common: &CommonArgs, account: &Account) -> Result<(), CliError> {
    account.store.lock.hold(|| {
        let mut latest = account.latest()?;
        latest.password = None;
        latest.beside = Default::default();
        account.put(&latest)
    })?;
    say(common, || {
        format!("password removed for profile `{}`", account.name())
    });
    Ok(())
}

/// `auth status` and `auth retry` without `--profile` while no profile exists: the
/// extension's login, when what came of its password's last try is kept. `None` when
/// there is no such record, so the command asks for a profile as any other does.
pub fn environment(common: &CommonArgs, retry: Option<&RetryArgs>) -> Result<Option<()>, CliError> {
    use crate::environment::{self, Kept};
    use pk_cli_auth::vault::Held;
    let store = crate::credentials::Store::open()?;
    let Some(args) = retry else {
        let Some(record) = store.load()? else {
            return Ok(None);
        };
        let block = record.guard.record();
        let usable = record.guard.blocked(crate::signin::now()).is_none();
        let mut st = AuthStatus::new(true, usable, AuthMethod::Password);
        st.username = Some(record.username.clone());
        if common.json {
            let mut v = st.to_json();
            // The password is the extension's, in its settings: none is stored here.
            v["method"] = json!("environment");
            v["profile"] = serde_json::Value::Null;
            if let Some(block) = block {
                v["password_block"] = serde_json::to_value(block.status())
                    .map_err(|e| CliError::Other(format!("encoding the status: {e}")))?;
            }
            output::json(&v);
        } else {
            println!(
                "login: {} (the Claude Desktop extension's; no profile)",
                record.username
            );
        }
        if let (Some(block), false) = (block, common.quiet) {
            eprintln!("{}", environment::blocked(&record.username, block));
        }
        return Ok(Some(()));
    };
    let (asked, about) = match store.held()? {
        Held::Nothing => return Ok(None),
        Held::Is(record) => match record.guard.record() {
            Some(block) => (
                format!(
                    "The extension's password for {} was sent on {} and the portal {}.",
                    record.username,
                    block.at,
                    block.why.said()
                ),
                true,
            ),
            None => (String::new(), false),
        },
        Held::Lost(e) => (
            format!("What came of the extension's last try does not read ({e})."),
            true,
        ),
    };
    if !about {
        let done = RetryDone::nothing(false, None);
        said(common, &done, || {
            "nothing to retry: no failed try holds back the extension's password".into()
        })?;
        return Ok(Some(()));
    }
    confirm::require_confirmable(
        args.force,
        common.interactive(),
        "clear the extension's record, so its next tool call sends the password once more",
    )?;
    confirm::confirm(
        args.force,
        &format!(
            "{asked} Clear that record, so that the extension's next tool call sends the \
             password once more? Nothing is sent now. Failed sign-ins can lock the account"
        ),
    )?;
    store.clear_environment()?;
    if common.json {
        let mut v = serde_json::to_value(RetryDone::nothing(false, None)).unwrap_or_default();
        v["cleared"] = json!(true);
        output::json(&v);
    } else {
        say(common, || {
            "cleared the extension's record; nothing was sent. Its next tool call sends the \
             password once more"
                .into()
        });
    }
    Ok(Some(()))
}
