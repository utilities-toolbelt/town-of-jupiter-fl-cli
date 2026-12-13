//! Command-line surface for `tojfl`, defined with clap-derive.

use clap::{Args, Parser, Subcommand};
use clap_complete::Shell;
pub use pk_cli_auth::password_guard::RetryArgs;
pub use pk_cli_auth::reset::ResetArgs;
pub use pk_cli_auth::KeyArgs;
use pk_cli_config::profile::command::ProfilesCommand;
use pk_cli_config::profile::ProfileArg;
use pk_cli_core::CommonArgs;
pub use pk_cli_selfupdate::SelfUpdateArgs;

/// tojfl — command-line client for the Town of Jupiter, FL utility portal.
///
/// View account and billing info, review usage, list transactions, and drive
/// the one-time payment lookup. Each portal login is a profile, and every command
/// that reads an account names one with `--profile <NAME>`. Its password is kept in
/// the OS keychain, or encrypted under a key held there. Add `--json` or `--csv` to
/// any command for machine-readable output.
#[derive(Debug, Parser)]
#[command(name = "tojfl", version, about, long_about = None, propagate_version = true)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalOpts,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Args)]
pub struct GlobalOpts {
    #[command(flatten)]
    pub common: CommonArgs,

    /// Emit CSV instead of formatted tables (row commands + single-record views).
    #[arg(long, global = true, conflicts_with = "json")]
    pub csv: bool,

    /// Operate on this account number (overrides config default).
    #[arg(long, global = true, value_name = "ACCOUNT")]
    pub account: Option<String>,

    /// Path to the TOML config file of the settings every profile shares (defaults to
    /// ./tojfl.toml then the OS config dir).
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<String>,

    #[command(flatten)]
    pub profile: ProfileArg,

    /// Override the portal base URL.
    #[arg(long, global = true, value_name = "URL")]
    pub base_url: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Log in, log out, or check session status.
    #[command(subcommand)]
    Auth(AuthCmd),

    /// The profiles, one for each portal login: list, add, rename, remove, adopt,
    /// leftovers. `--profile` picks one for a command.
    #[command(subcommand)]
    Profiles(ProfilesCommand),

    /// Serve read-only tools to Claude over MCP.
    Mcp(pk_cli_mcp::McpArgs),

    /// At-a-glance overview: balance, due, last read/bill/payment, enrollment.
    Summary,

    /// One-call dashboard payload: balance, due/past-due, last payment, usage
    /// stats, and ledger totals (best with `--json`).
    Snapshot {
        /// Snapshot every linked account instead of just the active one.
        #[arg(long)]
        all_accounts: bool,
    },

    /// Show account summary and linked accounts.
    #[command(subcommand)]
    Account(AccountCmd),

    /// Show the current balance due.
    Balance,

    /// Billing history (statements).
    #[command(subcommand)]
    Bills(BillsCmd),

    /// Statement documents: list and download bill PDFs (documents/v1 profile).
    #[command(subcommand)]
    Documents(DocumentsCmd),

    /// Metered water usage / consumption history.
    #[command(subcommand)]
    Usage(UsageCmd),

    /// Meter reading history (date, meter #, previous/current read, consumption).
    Meters {
        /// Only show the most recent N reads.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Only include reads on or after this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        since: Option<String>,
        /// Only include reads on or before this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        until: Option<String>,
    },

    /// Ledger transactions (charges, payments, adjustments).
    #[command(subcommand)]
    Transactions(TransactionsCmd),

    /// One-time payment lookup and hand-off to the hosted payment page.
    #[command(subcommand)]
    Pay(PayCmd),

    /// Account holder profile.
    #[command(subcommand)]
    Profile(ProfileCmd),

    /// Paperless / eBill enrollment status.
    #[command(subcommand)]
    Ebill(EbillCmd),

    /// Service snapshot: last read date, last bill, last payment (active account).
    Service,

    /// Show utility contact and service information.
    Contact,

    /// Open the utility portal in your default browser.
    Open {
        /// Account to note in the hint (defaults to `--account` / config). The
        /// portal requires you to log in and select it in the browser.
        account: Option<String>,
    },

    /// Settings: the shared ones in the TOML file, and each profile's username and
    /// account with `--profile`.
    #[command(subcommand)]
    Config(ConfigCmd),

    /// Update tojfl in place from the latest GitHub release.
    SelfUpdate(SelfUpdateArgs),

    /// Print a shell completion script (e.g. `tojfl completions zsh`).
    Completions {
        /// Shell to generate completions for.
        #[arg(value_enum)]
        shell: Shell,
    },

    /// Machine-readable capability discovery (cli-info/v1).
    Info,
}

#[derive(Debug, Subcommand)]
pub enum AuthCmd {
    /// Sign the profile in and keep its session. A password given is stored with the
    /// try it gets; without one, the stored password is tried, unless its last try did
    /// not sign in.
    Login(LoginArgs),
    /// Clear the profile's session; no command signs it in again by itself until `auth
    /// login`. `--forget` also removes its password.
    Logout {
        /// Also remove the profile's password and what came of its last try, and the `mcp
        /// --http` connector token. A running server keeps the token it started with.
        #[arg(long)]
        forget: bool,
    },
    /// Report the profile's sign-in (auth-status/v1): checks a stored session with the
    /// portal, and never sends the password.
    Status,
    /// Send the stored password once more, after a try that did not sign in stopped
    /// every command from doing so (auth-retry/v1). Asks first.
    Retry(RetryArgs),
    /// Read every keychain item this profile's commands can need, and say what the
    /// keychain did (auth-key/v1). Run it at the screen after an update and answer each
    /// dialog with Always Allow, so that none is left for a run nobody watches.
    Key(KeyArgs),
    /// Remove every entry of the vault and its key, of every profile, and the keychain
    /// item from before profiles (auth-reset/v1): for a key that is lost.
    Reset(ResetArgs),
}

#[derive(Debug, Args)]
pub struct LoginArgs {
    /// The portal username, for a profile that has none yet.
    #[arg(long, value_name = "USERNAME")]
    pub username: Option<String>,
    /// Read the password from stdin instead of prompting (for scripts/pipes).
    #[arg(long)]
    pub password_stdin: bool,
    /// Replace the stored password with the one given.
    #[arg(long)]
    pub overwrite: bool,
    /// Accepted for scripts written for 0.5: the password is always stored now.
    #[arg(long, hide = true)]
    pub save: bool,
}

#[derive(Debug, Subcommand)]
pub enum AccountCmd {
    /// Show the account summary (balance, due date, address). [default]
    Show,
    /// List accounts linked to this login.
    List,
}

#[derive(Debug, Subcommand)]
pub enum BillsCmd {
    /// List all statements in the billing history. [default]
    List {
        /// Only show the most recent N statements.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Only include statements on or after this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        since: Option<String>,
        /// Only include statements on or before this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        until: Option<String>,
    },
    /// Show just the most recent statement.
    Latest,
    /// Download a statement PDF by position (1 = most recent).
    Get(BillsGetArgs),
}

#[derive(Debug, Args)]
pub struct BillsGetArgs {
    /// Which statement, 1-based (1 = most recent).
    #[arg(value_name = "N", default_value = "1")]
    pub index: usize,
    /// Where to write the PDF (default: ./bill-<date>.pdf; use `-` for stdout).
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<String>,
}

/// Statement documents (documents/v1). Town of Jupiter statements are the
/// downloadable bill PDFs; a document's id is its ISO bill date, so
/// `documents download 2026-03-15` fetches that statement.
#[derive(Debug, Subcommand)]
pub enum DocumentsCmd {
    /// List downloadable statement documents, newest first (document-list/v1).
    #[command(alias = "ls")]
    List {
        /// Only show the most recent N statements.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Only include statements on or after this date.
        #[arg(long, value_name = "DATE")]
        since: Option<String>,
        /// Only include statements on or before this date.
        #[arg(long, value_name = "DATE")]
        until: Option<String>,
    },
    /// Download a statement PDF by id (its bill date; omit for the most recent),
    /// or every one with `--all`.
    #[command(alias = "get")]
    Download(DocumentsDownloadArgs),
}

#[derive(Debug, Args)]
pub struct DocumentsDownloadArgs {
    /// Document id from `documents list` — the bill date (YYYY-MM-DD). Omit for
    /// the most recent statement, or pass `--all` for every one.
    pub id: Option<String>,
    /// Download every statement (write to a directory with `-o`).
    #[arg(long, conflicts_with = "id")]
    pub all: bool,
    /// Where to write: a file or `-` for stdout (single id), or a directory
    /// (with `--all`). Default: `./bill-<date>.pdf`.
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum UsageCmd {
    /// List usage periods. [default]
    List {
        /// Only show the most recent N periods.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Only include periods on or after this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        since: Option<String>,
        /// Only include periods on or before this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        until: Option<String>,
    },
    /// Compare consumption. Default: period-over-period. With `--against`,
    /// compares to a street/region/city average from the portal.
    Compare {
        /// Compare to a group average instead of period-over-period.
        #[arg(long, value_enum, value_name = "GROUP")]
        against: Option<CompareAgainst>,
    },
    /// Summary statistics over usage history (total, average, min/max period).
    Stats {
        /// Only include periods on or after this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        since: Option<String>,
        /// Only include periods on or before this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        until: Option<String>,
    },
}

/// Group to compare consumption against (`usage compare --against`).
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum CompareAgainst {
    Street,
    Region,
    City,
}

#[derive(Debug, Subcommand)]
pub enum TransactionsCmd {
    /// List ledger transactions. [default]
    List {
        /// Only show the most recent N transactions.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Only include transactions on or after this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        since: Option<String>,
        /// Only include transactions on or before this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        until: Option<String>,
    },
    /// Total charges, payments/credits, and net over the ledger.
    Summary {
        /// Only include transactions on or after this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        since: Option<String>,
        /// Only include transactions on or before this date (YYYY-MM-DD, MM/DD/YYYY, or "Mon DD, YYYY").
        #[arg(long, value_name = "DATE")]
        until: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PayCmd {
    /// Look up an account and report the amount due (no login required).
    Quote(PayLookupArgs),
    /// Look up an account and print (or open) the hosted payment page URL.
    Open(PayOpenArgs),
}

#[derive(Debug, Args)]
pub struct PayLookupArgs {
    /// 7-digit customer number (with leading zeros). Defaults to your logged-in
    /// account when omitted.
    #[arg(long, short = 'c', value_name = "CUSTOMER")]
    pub customer: Option<String>,
    /// 6-digit account number (with leading zeros). Defaults to your logged-in
    /// account when omitted.
    #[arg(long, short = 'a', value_name = "ACCOUNT")]
    pub account: Option<String>,
}

#[derive(Debug, Args)]
pub struct PayOpenArgs {
    /// 7-digit customer number (with leading zeros). Defaults to your logged-in
    /// account when omitted.
    #[arg(long, short = 'c', value_name = "CUSTOMER")]
    pub customer: Option<String>,
    /// 6-digit account number (with leading zeros). Defaults to your logged-in
    /// account when omitted.
    #[arg(long, short = 'a', value_name = "ACCOUNT")]
    pub account: Option<String>,
    /// Open the hosted payment page in your default browser.
    #[arg(long)]
    pub open: bool,
}

#[derive(Debug, Subcommand)]
pub enum ProfileCmd {
    /// Show the account holder profile. [default]
    Show,
}

#[derive(Debug, Subcommand)]
pub enum EbillCmd {
    /// Show paperless/eBill enrollment status.
    Status,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCmd {
    /// Print the resolved config file path.
    Path,
    /// Write a starter config file to the OS config dir.
    Init,
    /// Show the effective (loaded) configuration.
    Show,
    /// Set a config value. Shared, with no --profile: base_url, output, timeout_secs,
    /// auto_login. The profile's, with --profile: account, username.
    Set {
        /// Config key to set.
        key: String,
        /// Value to store.
        value: String,
    },
    /// Clear a config value, e.g. `config unset account`.
    Unset {
        /// Config key to clear.
        key: String,
    },
    /// Store the profile's password without sending it (from stdin without a
    /// terminal). The next command that signs in tries it.
    SetPassword,
    /// Remove the profile's stored password and what came of its last try.
    ClearPassword,
}
