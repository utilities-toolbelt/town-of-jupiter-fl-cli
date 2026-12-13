//! `tojfl mcp`: the shared `utility/v1` tools (`pk_cli_utility::mcp`) over the
//! Town of Jupiter portal.
//!
//! This module supplies what is the town's own: [`Reads`], the SDK reads the
//! commands already make, and [`JupiterSource`], which maps them with the
//! commands' mappers. Tests put fixtures behind [`Reads`], so nothing here needs
//! a network or a login to test.
//!
//! With `--profile` the server reads as that profile, also after a rename: its stored
//! session, and when that has ended its stored password, sent through the commands'
//! one place for it (`signin`), so a password the portal refused is not sent again,
//! also after a restart, until a person acts. Without `--profile`, and only while no
//! profile exists at all, it uses the Claude Desktop extension's `$TOJFL_USERNAME` and
//! `$TOJFL_PASSWORD`, keeps the session in memory, and keeps what came of each try of
//! the password in the vault ([`environment`]). Each call reads the config, so listing
//! the tools touches no file and a server left running sees the sign-in the user does
//! next. The shared settings are `--config` or the OS config path, never
//! `./tojfl.toml`: a client can start this server in any project, and a file there
//! could send the password to another host.
//!
//! Which account the portal reports is state on the session, which commands and
//! other servers of the profile share through its stored session. So every read names its account,
//! is checked against the account the portal then reports, and leaves the session
//! on the account it found ([`scoped`]).
//!
//! The commands' mappers are best-effort, for a person who can see the page. A
//! tool's answer goes to a model as fact, so here an answer the portal did not
//! give (a balance the page does not state, rows none of which can be read) is an
//! upstream error, never 0.00 or an empty list. The scrapers return no rows for a
//! page they cannot recognize, so an empty list is checked against the dates the
//! service page states.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use pk_cli_config::profile::{Pinned, ProfileArg};
use pk_cli_core::CliError as AppError;
use pk_cli_mcp::Server;
use pk_cli_secrets::Secret;
use pk_cli_utility::mcp::{UtilityAccount, UtilitySource, UtilityTools};
use pk_cli_utility::{Payment, Statement, UsagePeriod, UtilitySummary};
use tojfl_sdk::accounts::same_number;
use tojfl_sdk::{
    Bill, Config, Error as SdkError, LinkedAccount, Money, Portal, Renew, ServiceInfo, Summary,
    Transaction, UsageRecord,
};

use crate::cli::GlobalOpts;
use crate::commands;
use crate::config::Config as Profiles;
use crate::credentials::Store;
use crate::environment;
use crate::signin::{self, Account};
use crate::BIN;

/// The extension's password, passed from its settings.
const PASSWORD_ENV: &str = "TOJFL_PASSWORD";
/// The extension's username, passed beside it.
const USERNAME_ENV: &str = "TOJFL_USERNAME";

/// The username of the extension's login, when `tojfl mcp` without `--profile` would
/// act for it: both variables set, and no profile in the config at all.
fn environment_login() -> Result<Option<String>, AppError> {
    let set = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    match (set(USERNAME_ENV), set(PASSWORD_ENV)) {
        (Some(username), Some(_)) if Profiles::load()?.profiles.is_empty() => Ok(Some(username)),
        _ => Ok(None),
    }
}

/// The tools `tojfl mcp` serves, for the login of `--profile`. Without one, and only
/// while no profile exists at all, for the login `$TOJFL_USERNAME` and `$TOJFL_PASSWORD`
/// give: the Claude Desktop extension's, which passes `--profile` empty when its field
/// is.
pub fn tools(global: &GlobalOpts) -> Result<UtilityTools<JupiterSource<LivePortal>>, AppError> {
    let present = |value: &Option<String>| value.clone().filter(|v| !v.trim().is_empty());
    let given = present(&global.profile.profile);
    let profiles = Profiles::load()?.profiles;
    let login = match (given, environment_login()?) {
        (None, Some(username)) => Login::Environment(username),
        (given, _) => Login::Profile(Pinned::at_start(given.as_deref(), || {
            Ok(Profiles::load()?.profiles)
        })),
    };
    let acting = match &login {
        Login::Environment(username) => Some(format!(
            "These tools act for the portal login {username}, from the settings of the program \
             that started this server."
        )),
        Login::Profile(pinned) => pinned.name(&profiles).map(|name| {
            format!("These tools act for the portal login of the tojfl profile `{name}`.")
        }),
    };
    let environment = matches!(login, Login::Environment(_));
    let source = JupiterSource {
        portal: LivePortal {
            config_path: present(&global.config),
            base_url: present(&global.base_url),
            account: present(&global.account),
            login,
            session: Mutex::default(),
        },
    };
    Ok(with_source(source, environment, acting))
}

fn with_source<R: Reads>(
    source: JupiterSource<R>,
    password_in_env: bool,
    acting: Option<String>,
) -> UtilityTools<JupiterSource<R>> {
    let about = "Town of Jupiter utility access here is read-only: no tool can make a payment \
                 or change anything. Bills are statements, whose paid state is not reported. \
                 Payments come from the portal's ledger and may be marked pending. Usage is by \
                 the periods the portal reports, in its units. On a login with several accounts \
                 and no default, a call that names no account reads the first one linked.";
    let about = match acting {
        Some(acting) => format!("{acting} {about}"),
        None => about.to_string(),
    };
    let mut server = Server::new(
        "tojfl",
        env!("CARGO_PKG_VERSION"),
        "Town of Jupiter Utilities",
        "jupiter",
    )
    .sign_in_command(format!("{BIN} auth login --profile <NAME>"))
    .instructions(about)
    .with_profiles();
    // The password is the extension's, and a Claude Desktop extension bundles its
    // binary, so `tojfl auth login` would fix nothing.
    if password_in_env {
        server = server.hosted(
            "through the open-source `tojfl` tool; the password stays on the user's machine, in \
             the settings of the program that started this server",
            "ask the user to update the portal password where it is set: for the Claude Desktop \
             extension, in its settings; otherwise $TOJFL_PASSWORD. A password the portal \
             refused is not sent again, also after a restart, until it changes or the user runs \
             `tojfl auth retry`. Better, the user adopts a tojfl profile (`tojfl profiles adopt \
             <NAME>`) and puts its name in the extension's profile field",
        );
    }
    UtilityTools::new(server, source).metering("water use")
}

/// The portal reads the tools need. `account` is the one to activate first.
pub trait Reads {
    /// `--account`, or the profile's default account.
    fn default_account(&self) -> Result<Option<String>, AppError>;
    fn accounts(&self) -> Result<Vec<LinkedAccount>, AppError>;
    fn summary(&self, account: &str) -> Result<Summary, AppError>;
    fn service(&self, account: &str) -> Result<ServiceInfo, AppError>;
    fn bills(&self, account: &str) -> Result<Vec<Bill>, AppError>;
    fn transactions(&self, account: &str) -> Result<Vec<Transaction>, AppError>;
    fn usage(&self, account: &str) -> Result<Vec<UsageRecord>, AppError>;
}

/// Whose login the tools use.
pub enum Login {
    /// The login of a tojfl profile, the one `--profile` names, also after a rename.
    Profile(Pinned),
    /// The extension's: `$TOJFL_USERNAME` with `$TOJFL_PASSWORD`. Only what came of the
    /// password's last try is stored ([`environment`]).
    Environment(String),
}

/// `Reads` over the portal. An SDK [`Portal`] is built per call from the config as it
/// stands.
pub struct LivePortal {
    /// `--config`.
    config_path: Option<String>,
    /// `--base-url`.
    base_url: Option<String>,
    /// `--account`.
    account: Option<String>,
    login: Login,
    /// The extension's session, with the username it is for. Held across every read,
    /// not just a sign-in: which account the portal reports is state on the session, so
    /// one call must not select an account while another is reading.
    session: Mutex<Option<(String, Vec<String>)>>,
}

/// The commands' mapping, but for a config error, which the commands call a
/// usage error: here no tool argument can fix it.
fn cli_error(e: SdkError) -> AppError {
    match e {
        SdkError::Config(message) => AppError::Other(message),
        other => crate::errors::cli(other),
    }
}

/// The extension's sign-in: its password from the variable alone, sent through the
/// record in the vault.
struct EnvironmentRenew<'a> {
    username: &'a str,
    store: &'a Store,
}

impl Renew for EnvironmentRenew<'_> {
    fn renew(&self, portal: &Portal<'_>) -> tojfl_sdk::Result<()> {
        let password = match std::env::var(PASSWORD_ENV) {
            Ok(v) if !v.is_empty() => Secret::new(v),
            // A credential problem, which no tool argument can fix.
            _ => {
                return Err(SdkError::Caller(AppError::Auth(format!(
                    "{PASSWORD_ENV} is not set, or empty"
                ))))
            }
        };
        environment::send(
            self.store,
            self.username,
            &password,
            signin::now(),
            |password| {
                portal
                    .sign_in(self.username, password.expose())
                    .map_err(signin::unsigned)
            },
        )
        .map_err(SdkError::Caller)
    }
}

impl LivePortal {
    /// The shared settings, with `--base-url`; no account is selected by the SDK.
    fn config(&self) -> Result<Config, SdkError> {
        let mut cfg = match &self.config_path {
            Some(path) => Config::load_from(Path::new(path))?,
            None => Config::load_default()?,
        };
        if self.base_url.is_some() {
            cfg.base_url.clone_from(&self.base_url);
        }
        // Commands treat a blank in the file as a value; here it would only be
        // a confusing error from the portal.
        cfg.base_url.take_if(|v| v.trim().is_empty());
        crate::credentials::test_portal_only(cfg.base_url.as_deref()).map_err(SdkError::Caller)?;
        Ok(cfg)
    }

    fn read<T>(&self, op: impl Fn(&Portal<'_>) -> Result<T, SdkError>) -> Result<T, AppError> {
        let mut kept = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        let cfg = self.config().map_err(cli_error)?;
        let profiles = Profiles::load()?;
        let pinned = match &self.login {
            Login::Profile(pinned) => pinned,
            Login::Environment(username) => {
                // A profile made since the server started ends the extension's login: the
                // record of its password went with it, so nothing may be sent on it now.
                if !profiles.profiles.is_empty() {
                    ProfileArg::new(None).require(&profiles.profiles, BIN)?;
                }
                let mut cfg = cfg;
                // Off: `scoped` selects, only when it has to, and selects back.
                cfg.default_account = None;
                let cookies = match kept.as_ref() {
                    Some((u, cookies)) if u == username => cookies.clone(),
                    _ => Vec::new(),
                };
                // A session for another username must not outlive a switch.
                *kept = None;
                let store = Store::open()?;
                let renew = EnvironmentRenew {
                    username,
                    store: &store,
                };
                let portal = Portal::with_session(&cfg, &cookies)
                    .map_err(cli_error)?
                    .renewing(&renew);
                let done = op(&portal).map_err(cli_error);
                if portal.has_session() {
                    *kept = Some((username.clone(), portal.session_cookies()));
                }
                return done;
            }
        };
        let profile = pinned.now(&profiles.profiles, BIN)?;
        let mut account = Account::new(&profiles, profile, &cfg, None)?;
        // Off: `scoped` selects, only when it has to, and selects back.
        account.portal_cfg.default_account = None;
        let portal = account.portal()?;
        op(&portal).map_err(cli_error)
    }
}

/// What [`scoped`] needs of a portal session.
trait ActiveAccount {
    /// The account the portal now reports; `None` when the page states none.
    fn reported(&self) -> Result<Option<String>, SdkError>;
    fn select(&self, account: &str) -> Result<(), SdkError>;
}

impl ActiveAccount for Portal<'_> {
    fn reported(&self) -> Result<Option<String>, SdkError> {
        self.reported_account()
    }

    fn select(&self, account: &str) -> Result<(), SdkError> {
        self.select_account(account).map_err(without_numbers)
    }
}

/// The SDK's "not linked" error lists every linked number, which is for a person at
/// a terminal. Concise output holds them back, and a default in the config, the one
/// way here to an unlinked account, is no reason to send them.
fn without_numbers(e: SdkError) -> SdkError {
    match e {
        SdkError::NotFound(_) => SdkError::NotFound(
            "the account asked for is not linked to this login; a default comes from \
             `default_account` in the config or --account"
                .into(),
        ),
        other => other,
    }
}

/// `read` with `account` active. It selects only when the portal is on another
/// account, confirms afterwards that the portal still reports this one, and selects
/// the account it found again, which commands with no `--account` go on reading. A
/// session that moved during the read is another process's choice, so it stays.
fn scoped<T>(
    session: &impl ActiveAccount,
    account: &str,
    read: impl FnOnce() -> Result<T, SdkError>,
) -> Result<T, SdkError> {
    let found = session.reported()?;
    let on_it = found.as_deref().is_some_and(|f| same_number(account, f));
    if !on_it {
        session.select(account)?;
    }
    let restore = || {
        if let Some(found) = found.as_deref().filter(|_| !on_it) {
            if session.select(found).is_err() {
                eprintln!("warning: could not return the portal session to the account it was on");
            }
        }
    };
    let value = read().inspect_err(|_| restore())?;
    match session.reported().inspect_err(|_| restore())? {
        Some(reported) if same_number(account, &reported) => {
            restore();
            Ok(value)
        }
        Some(_) => Err(SdkError::Portal(
            "the portal reported a different account from the one asked for".into(),
        )),
        None => {
            restore();
            Err(SdkError::Portal(
                "the portal's home page did not state an account number, so this read cannot be \
                 confirmed as the account asked for"
                    .into(),
            ))
        }
    }
}

impl LivePortal {
    fn read_account<T>(
        &self,
        account: &str,
        op: impl Fn(&Portal<'_>) -> Result<T, SdkError>,
    ) -> Result<T, AppError> {
        self.read(|portal| scoped(portal, account, || op(portal)))
    }
}

impl Reads for LivePortal {
    fn default_account(&self) -> Result<Option<String>, AppError> {
        if let Some(account) = &self.account {
            return Ok(Some(account.clone()));
        }
        match &self.login {
            Login::Environment(_) => Ok(None),
            Login::Profile(pinned) => {
                let profiles = Profiles::load()?;
                let profile = pinned.now(&profiles.profiles, BIN)?;
                crate::config::default_account(&profiles, &profile)
            }
        }
    }

    fn accounts(&self) -> Result<Vec<LinkedAccount>, AppError> {
        self.read(|p| p.list_accounts())
    }

    fn summary(&self, account: &str) -> Result<Summary, AppError> {
        self.read_account(account, |p| p.summary())
    }

    fn service(&self, account: &str) -> Result<ServiceInfo, AppError> {
        self.read_account(account, |p| p.service_info())
    }

    fn bills(&self, account: &str) -> Result<Vec<Bill>, AppError> {
        self.read_account(account, |p| p.bills())
    }

    fn transactions(&self, account: &str) -> Result<Vec<Transaction>, AppError> {
        self.read_account(account, |p| p.transactions())
    }

    fn usage(&self, account: &str) -> Result<Vec<UsageRecord>, AppError> {
        self.read_account(account, |p| p.usage())
    }
}

fn shape_error(what: &str) -> AppError {
    AppError::Upstream(format!(
        "the portal's {what} did not have the expected shape, so it is not reported here"
    ))
}

/// `date`, a date the service page states, means a list that came back empty did
/// not find what is there.
fn empty_is_an_error(date: Option<&String>, what: &str) -> Result<(), AppError> {
    match date {
        Some(d) if !d.trim().is_empty() => Err(shape_error(what)),
        _ => Ok(()),
    }
}

/// Whether `date` falls within the dates of these rows, so a ledger that goes back
/// that far should show what happened on it.
fn ledger_covers(rows: &[Transaction], date: Option<&str>) -> bool {
    let oldest = rows
        .iter()
        .filter_map(|t| tojfl_sdk::date::parse(&t.date))
        .min();
    date.and_then(tojfl_sdk::date::parse)
        .zip(oldest)
        .is_some_and(|(date, oldest)| date >= oldest)
}

/// A ledger row as a payment: a credit the portal calls a payment. Adjustments are
/// credits too, and a reversal is a charge.
fn payment_of(t: &Transaction) -> Option<Payment> {
    let cents = t.amount?.cents;
    if cents >= 0 || !t.description.to_lowercase().contains("payment") {
        return None;
    }
    Some(Payment {
        date: commands::iso_date(&t.date),
        amount: commands::pk_money(Money::from_cents(-cents)),
        method: None,
        status: t.is_pending().then(|| "pending".to_string()),
        confirmation: None,
    })
}

/// A usage row with its period in the form the shared date filter reads: a date,
/// or `YYYY-MM` for a month the portal names ("Jun 2026"). Anything else stays as
/// the portal wrote it.
fn usage_of(u: &UsageRecord) -> Option<UsagePeriod> {
    let mut period = commands::usage_of(u)?;
    let label = period.period.trim();
    if let Some((y, m, d)) = tojfl_sdk::date::parse(label) {
        period.period = format!("{y:04}-{m:02}-{d:02}");
    } else if let Some((y, m)) = tojfl_sdk::date::parse_month_year(label) {
        period.period = format!("{y:04}-{m:02}");
    }
    Some(period)
}

/// [`UtilitySource`] over [`Reads`].
pub struct JupiterSource<R> {
    portal: R,
}

impl<R: Reads> JupiterSource<R> {
    /// The named account, else the default, else the login's first, the order the
    /// family's other CLIs use. Never "whichever the session has active", which an
    /// earlier call may have left on another account.
    fn account(&self, named: Option<&str>) -> Result<String, AppError> {
        if let Some(account) = named {
            return Ok(account.to_string());
        }
        if let Some(account) = self.portal.default_account()? {
            return Ok(account);
        }
        self.linked()?
            .into_iter()
            .next()
            .map(|a| a.account_number)
            .ok_or_else(|| shape_error("list of linked accounts"))
    }

    /// Every login has an account, so an empty list is a page this could not read.
    fn linked(&self) -> Result<Vec<LinkedAccount>, AppError> {
        let linked = self.portal.accounts()?;
        if linked.is_empty() {
            return Err(shape_error("list of linked accounts"));
        }
        Ok(linked)
    }
}

impl<R: Reads> UtilitySource for JupiterSource<R> {
    async fn accounts(&self) -> Result<Vec<UtilityAccount>, AppError> {
        Ok(self
            .linked()?
            .into_iter()
            .map(|a| UtilityAccount {
                id: a.account_number,
                // The address, not the account holder's name.
                name: a.service_address.filter(|s| !s.trim().is_empty()),
            })
            .collect())
    }

    async fn summary(&self, account: Option<&str>) -> Result<UtilitySummary, AppError> {
        let account = self.account(account)?;
        let summary = self.portal.summary(&account)?;
        if summary.account.balance.is_none() {
            return Err(shape_error("account page"));
        }
        Ok(commands::summary_dto(&summary))
    }

    async fn statements(&self, account: Option<&str>) -> Result<Vec<Statement>, AppError> {
        let account = self.account(account)?;
        let rows = self.portal.bills(&account)?;
        if rows.is_empty() {
            let service = self.portal.service(&account)?;
            empty_is_an_error(service.last_bill_date.as_ref(), "billing history")?;
            return Ok(Vec::new());
        }
        // `statement_of` shows a row with no amount as 0.00.
        let mut statements: Vec<Statement> = rows
            .iter()
            .enumerate()
            .filter(|(_, b)| b.amount.is_some() && !b.date.trim().is_empty())
            .map(|(i, b)| commands::statement_of(i + 1, b))
            .collect();
        if statements.is_empty() {
            return Err(shape_error("billing history"));
        }
        statements.sort_by(|a, b| b.date.cmp(&a.date));
        Ok(statements)
    }

    async fn payments(
        &self,
        account: Option<&str>,
        _since: Option<&str>,
    ) -> Result<Vec<Payment>, AppError> {
        let account = self.account(account)?;
        let rows = self.portal.transactions(&account)?;
        if rows.is_empty() {
            let service = self.portal.service(&account)?;
            empty_is_an_error(service.last_payment_date.as_ref(), "transaction history")?;
            return Ok(Vec::new());
        }
        // Rows that no longer say what they are would all read as "not a payment".
        let readable = |t: &Transaction| {
            t.amount.is_some() && !t.description.trim().is_empty() && !t.date.trim().is_empty()
        };
        if !rows.iter().any(readable) {
            return Err(shape_error("transaction history"));
        }
        let mut payments: Vec<Payment> = rows
            .iter()
            .filter(|t| readable(t))
            .filter_map(payment_of)
            .collect();
        if payments.is_empty() {
            // Payments that no longer read as credits called payments would look
            // the same as none. The service page dates the latest one.
            let service = self.portal.service(&account)?;
            if ledger_covers(&rows, service.last_payment_date.as_deref()) {
                return Err(shape_error("transaction history"));
            }
        }
        payments.sort_by(|a, b| b.date.cmp(&a.date));
        Ok(payments)
    }

    async fn usage(&self, account: Option<&str>) -> Result<Vec<UsagePeriod>, AppError> {
        let account = self.account(account)?;
        let rows = self.portal.usage(&account)?;
        if rows.is_empty() {
            let service = self.portal.service(&account)?;
            empty_is_an_error(service.last_read_date.as_ref(), "usage history")?;
            return Ok(Vec::new());
        }
        let mut usage: Vec<UsagePeriod> = rows.iter().filter_map(usage_of).collect();
        if usage.is_empty() {
            return Err(shape_error("usage history"));
        }
        usage.sort_by(|a, b| b.period.cmp(&a.period));
        Ok(usage)
    }
}

#[cfg(test)]
mod tests;
