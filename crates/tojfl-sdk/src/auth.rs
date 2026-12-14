//! DNN forms authentication against `Login.aspx`.
//!
//! Flow:
//!   1. GET `Login.aspx` to obtain the WebForms hidden fields.
//!   2. Locate the username/password inputs (their DNN-prefixed names vary).
//!   3. POST the fields back once with our credentials and the login button as
//!      the `__EVENTTARGET`.
//!   4. The login form shown again is a refusal. Any other page is a session,
//!      unless a protected page then bounces back to the login form
//!      ([`Failed::Unknown`]). A check that fails for no connection or a 5xx
//!      says nothing about the password: the session is kept and the next
//!      read decides.
//!
//! What came of the post is told apart ([`Failed`]), since a password that the
//! portal refused must not be sent again by a run nobody watches: the caller
//! keeps that record (see the CLI's `signin` module). Nothing here stores a
//! password or a session.

use crate::client::{Client, Posted};
use crate::dnn::{find_input_name_ending_with, find_postback_target, FormState};
use crate::error::Error;
use crate::pages;

/// A sign-in that did not work, and what that says of the password.
#[derive(Debug)]
pub enum Failed {
    /// The password did not reach the portal, or was not judged there: no page,
    /// no form, no connection, or 400, 403, 404, 429, 502, 503 or 504 on the post.
    NotSent(Error),
    /// The password went out and no answer says what came of it: no page after the
    /// post, or a 500 or another 5xx but 502-504 on it.
    Unknown(Error),
    /// The login form came back: the username or password is wrong.
    Refused(String),
    /// The login form came back saying that the account is locked.
    Locked(String),
    /// The login form came back asking for more than the password: an expired
    /// or temporary one that must be changed on the site.
    NeedsPerson(String),
}

impl Failed {
    /// The error to show, whatever the judgment.
    pub fn into_error(self) -> Error {
        match self {
            Failed::NotSent(e) | Failed::Unknown(e) => e,
            Failed::Refused(m) | Failed::Locked(m) | Failed::NeedsPerson(m) => Error::Auth(m),
        }
    }
}

/// Sign in on `client`: one post of the password. On success the client holds
/// the session cookies, which the caller may keep.
pub fn login(client: &Client, username: &str, password: &str) -> Result<(), Failed> {
    let page = client.get_text(pages::LOGIN).map_err(Failed::NotSent)?;
    let mut form = FormState::from_html(&page);

    let missing = |what: &str| Failed::NotSent(Error::MissingFormField(what.to_string()));
    let user_field = find_input_name_ending_with(&page, "txtUsername")
        .ok_or_else(|| missing("txtUsername (login username input)"))?;
    let pass_field = find_input_name_ending_with(&page, "txtPassword")
        .ok_or_else(|| missing("txtPassword (login password input)"))?;

    form.set(&user_field, username);
    form.set(&pass_field, password);

    // The login button is a DNN LinkButton that posts back via
    // WebForm_DoPostBackWithOptions. Use the exact `$`-delimited event target
    // from that call (NOT the element id, whose `_` separators can't be mapped
    // back to `$` because names like `Login_DNN` contain literal underscores).
    // Fall back to an input-submit name for deployments that render one.
    if let Some(login_target) = find_postback_target(&page, "cmdLogin")
        .or_else(|| find_input_name_ending_with(&page, "cmdLogin"))
    {
        form.with_event(&login_target, "");
    }

    let action = form
        .action
        .clone()
        .unwrap_or_else(|| pages::LOGIN.to_string());
    let body = match client.post_login(&action, &form.to_pairs()) {
        Posted::Answered(body) => body,
        Posted::NotSent(e) => return Err(Failed::NotSent(e)),
        Posted::Unanswered(e) => return Err(Failed::Unknown(e)),
    };
    judge(&body)?;
    // A post the portal took is no sign-in when a protected page then bounces to the
    // login form: one that did not would have every later command post the password
    // again. A failure of that read itself (no connection, a 5xx) says nothing of the
    // password: the session is kept, and the next read decides.
    match verify(client) {
        Ok(false) => Err(Failed::Unknown(Error::Auth(
            "the portal took the password, but a protected page sent the session back to the \
             login form"
                .into(),
        ))),
        Ok(true) | Err(_) => Ok(()),
    }
}

/// The words that say an account is locked, each matched whole.
const LOCK_WORDS: [&str; 5] = ["lock", "locks", "locked", "locking", "lockout"];

/// What the page a login post ended on says. Any page but the login form may be a
/// session, which [`verify`] then checks: the forms-auth cookie's name varies between
/// deployments.
fn judge(body: &str) -> Result<(), Failed> {
    if !pages::looks_like_login(body) {
        return Ok(());
    }
    let said = extract_login_error(body);
    let lower = said.as_deref().unwrap_or("").to_lowercase();
    let message = said.unwrap_or_else(|| {
        "invalid username or password (portal returned the login form again)".to_string()
    });
    // A word of its own, split at every character that is no letter or digit: "blocked",
    // "unlocked" or "clock" is no lock.
    let locked = lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| LOCK_WORDS.contains(&word));
    if locked {
        Err(Failed::Locked(message))
    } else if lower.contains("expired") || lower.contains("change your password") {
        Err(Failed::NeedsPerson(message))
    } else {
        Err(Failed::Refused(message))
    }
}

/// Verify an existing session is still valid by fetching a protected page and
/// checking we weren't bounced to login.
pub fn verify(client: &Client) -> crate::error::Result<bool> {
    let body = client.get_text(pages::USER_PROFILE)?;
    Ok(!pages::looks_like_login(&body))
}

/// Pull a human-readable error message out of a failed DNN login response.
fn extract_login_error(html: &str) -> Option<String> {
    use scraper::{Html, Selector};
    let doc = Html::parse_document(html);
    // DNN renders login failures in a label with id ending in `lblMessage`
    // or in a `.dnnFormMessage`/`.NormalRed` element.
    for sel in [
        "[id$=lblMessage]",
        ".dnnFormMessage",
        ".NormalRed",
        ".dnnFormValidationSummary",
        "span[id*=Error]",
    ] {
        if let Ok(s) = Selector::parse(sel) {
            if let Some(el) = doc.select(&s).next() {
                let text = el.text().collect::<String>().trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORM: &str = r#"<input name="dnn$ctr1$Login$Login_DNN$txtPassword" type="password">"#;

    fn with_message(text: &str) -> String {
        format!(r#"{FORM}<span id="dnn_ctr1_Login_lblMessage">{text}</span>"#)
    }

    #[test]
    fn the_page_after_the_post_says_what_came_of_the_password() {
        assert!(judge("<table>Welcome</table>").is_ok());
        assert!(matches!(judge(FORM), Err(Failed::Refused(_))));
        let wrong =
            with_message("Login Failed. Please remember that passwords are case sensitive.");
        assert!(matches!(judge(&wrong), Err(Failed::Refused(_))));
        let locked = with_message("This account has been Locked Out after too many attempts.");
        assert!(matches!(judge(&locked), Err(Failed::Locked(_))));
        let expired = with_message("Your password has expired.");
        assert!(matches!(judge(&expired), Err(Failed::NeedsPerson(_))));
        // A lock word of its own, next to punctuation, bare or in capitals, in each form.
        for said in [
            "Your account is locked.",
            "Account locked: try later",
            "ACCOUNT LOCKED!",
            "lock",
            "account-lock",
            "Too many tries: lockout for 30 minutes.",
            "The portal locks the account after five tries.",
            "Locking your account for your safety.",
        ] {
            assert!(
                matches!(judge(&with_message(said)), Err(Failed::Locked(_))),
                "{said}"
            );
        }
        // Only the word: these are refusals.
        for said in [
            "Requests are blocked.",
            "Your account was unlocked.",
            "Clock skew.",
        ] {
            assert!(
                matches!(judge(&with_message(said)), Err(Failed::Refused(_))),
                "{said}"
            );
        }
    }
}
