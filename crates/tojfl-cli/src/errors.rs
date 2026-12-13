//! The SDK's errors as the family's (SPEC v1 §1.5): exit codes, and the reason and
//! remedy of an error the CLI made itself, kept as they are.

use pk_cli_core::CliError;
use tojfl_sdk::Error as E;

/// An SDK error as the family's.
pub fn cli(e: E) -> CliError {
    match e {
        E::Caller(e) => e,
        E::Auth(m) => CliError::Auth(m),
        E::NotAuthenticated => CliError::Auth(E::NotAuthenticated.to_string()),
        E::Http(e) => CliError::Upstream(e.to_string()),
        E::Portal(m) | E::Parse(m) | E::MissingFormField(m) => CliError::Upstream(m),
        E::Invalid(m) | E::Config(m) => CliError::Usage(m),
        E::NotFound(m) => CliError::NotFound(m),
        E::Keychain(m) => CliError::Keychain(m),
        other => CliError::Other(other.to_string()),
    }
}

/// Any error of a command as the family's.
pub fn to_cli_error(err: anyhow::Error) -> CliError {
    let err = match err.downcast::<CliError>() {
        Ok(e) => return e,
        Err(err) => err,
    };
    match err.downcast::<E>() {
        Ok(e) => cli(e),
        Err(err) => CliError::Other(format!("{err:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pk_cli_core::Reason;

    fn code(e: E) -> i32 {
        to_cli_error(anyhow::Error::from(e)).exit_code()
    }

    #[test]
    fn sdk_errors_map_to_family_exit_codes() {
        assert_eq!(code(E::NotFound("no account".into())), 4);
        assert_eq!(code(E::NotAuthenticated), 3);
        assert_eq!(code(E::Auth("bad creds".into())), 3);
        assert_eq!(code(E::Invalid("bad flag".into())), 2);
        assert_eq!(code(E::Config("bad file".into())), 2);
        assert_eq!(code(E::Portal("rejected".into())), 5);
        assert_eq!(code(E::Keychain("locked".into())), 1);
    }

    /// The reason of an error the CLI made, as a sign-in that sent nothing, reaches the
    /// JSON error.
    #[test]
    fn an_error_of_the_cli_keeps_its_reason() {
        let ours = CliError::Auth("dummy refusal".into()).because(Reason::PasswordRefused);
        for e in [
            anyhow::Error::from(E::Caller(ours.clone())),
            anyhow::Error::from(ours.clone()),
        ] {
            let e = to_cli_error(e);
            assert_eq!(
                (e.exit_code(), e.reason()),
                (3, Some(Reason::PasswordRefused))
            );
        }
    }
}
