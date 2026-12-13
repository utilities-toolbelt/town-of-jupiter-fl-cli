//! `tojfl-sdk` — a client for the Town of Jupiter, FL utility billing portal.
//!
//! The portal is a Harris **eCARE** application hosted on **DotNetNuke (DNN)**,
//! an ASP.NET WebForms stack. There is no documented API, so this SDK drives
//! the same pages a browser would: it performs the DNN forms-authentication
//! postback to log in, hands the resulting session cookies to its caller, and scrapes the
//! eCARE data pages (billing history, usage, transactions, profile) into typed
//! models. It also automates the public one-time-payment lookup.
//!
//! ## Layers
//! - [`client::Client`] — cookie-aware HTTP with manual redirect handling.
//! - [`dnn`] — WebForms hidden-field extraction and postback assembly.
//! - [`auth`], [`scrape`], [`payment`] — flows built on the above.
//! - [`Portal`] — the ergonomic facade the CLI uses.
//!
//! ## Credentials
//! The SDK reads no credential and stores nothing. The caller gives a
//! [`Portal`] the session it kept, and a [`Renew`] that signs in again when that
//! session has ended: the CLI's one place that sends a stored password, which
//! keeps what came of each try so a refused password is not sent again.

pub mod accounts;
pub mod auth;
pub mod client;
pub mod config;
pub mod date;
pub mod dnn;
pub mod error;
pub mod model;
pub mod pages;
pub mod payment;
pub mod scrape;
pub mod usage;

use std::cell::Cell;
use std::time::Duration;

pub use error::{Error, Result};
pub use model::{
    Account, Bill, Contact, Enrollment, LinkedAccount, MeterRead, Money, PaymentQuote, Profile,
    ServiceInfo, Snapshot, Summary, Transaction, TransactionSummary, UsageComparison, UsageRecord,
    UsageStats,
};
pub use usage::CompareTarget;

use client::Client;
pub use config::Config;

/// What a [`Portal`] leaves to its caller: signing in with a stored password,
/// which only the caller may decide to send.
pub trait Renew {
    /// There is no session, or the portal ended it. Sign `portal` in again
    /// ([`Portal::sign_in`]) or give it a session another command stored
    /// ([`Portal::seed_session`]), or say why not ([`Error::Caller`]).
    fn renew(&self, portal: &Portal<'_>) -> Result<()>;
}

/// The ergonomic entry point: an (optionally authenticated) portal handle.
pub struct Portal<'a> {
    client: Client,
    base_url: String,
    /// Whether the client holds session cookies. With none we are definitely
    /// logged out, so we can reject authenticated calls without a network
    /// round-trip (and without risking a scrape of a public page that merely
    /// looks empty).
    has_session: Cell<bool>,
    /// Account to activate before account-scoped reads (from `--account` /
    /// the profile's `default_account`). `None` uses whatever account is active.
    active_account: Option<String>,
    /// The config this handle was built from, for the guest client's timeout.
    cfg: Config,
    /// Who signs in again when the session has ended. Without one, an ended
    /// session is [`Error::NotAuthenticated`].
    renew: Option<&'a dyn Renew>,
}

/// Find the linked account whose number matches `account_number`, tolerant of
/// leading-zero differences between how the landing page and the accounts grid
/// render it.
fn find_linked<'a>(
    accounts: &'a [LinkedAccount],
    account_number: &str,
) -> Option<&'a LinkedAccount> {
    let key = account_number.trim_start_matches('0');
    accounts
        .iter()
        .find(|a| a.account_number.trim_start_matches('0') == key)
}

/// Whether a balance is owed *and* the due date has already passed as of
/// `today`. An unparseable/absent due date, or a zero/credit balance, is not
/// past due.
fn is_past_due(balance: Option<Money>, due_date: Option<&str>, today: date::Ymd) -> bool {
    let owed = balance.map(|b| b.cents > 0).unwrap_or(false);
    let overdue = due_date
        .and_then(date::parse)
        .map(|due| today > due)
        .unwrap_or(false);
    owed && overdue
}

impl Portal<'static> {
    /// A handle with the session cookies a caller kept, so authenticated calls
    /// work at once if the session is still valid.
    pub fn with_session(cfg: &Config, cookies: &[String]) -> Result<Self> {
        let portal = Self::without_session(cfg)?;
        portal.seed_session(cookies);
        Ok(portal)
    }

    /// A handle with no session: for signing in, and for public pages.
    pub fn without_session(cfg: &Config) -> Result<Self> {
        let base_url = cfg
            .base_url
            .clone()
            .unwrap_or_else(|| pages::BASE_URL.to_string());
        let timeout = Duration::from_secs(cfg.timeout_secs.unwrap_or(30));
        let client = Client::new(&base_url, timeout)?;
        Ok(Portal {
            client,
            base_url,
            has_session: Cell::new(false),
            active_account: cfg.default_account.clone(),
            cfg: cfg.clone(),
            renew: None,
        })
    }
}

impl<'a> Portal<'a> {
    /// This handle, with `renew` to sign in again when the session has ended.
    pub fn renewing<'b>(self, renew: &'b dyn Renew) -> Portal<'b> {
        Portal {
            client: self.client,
            base_url: self.base_url,
            has_session: self.has_session,
            active_account: self.active_account,
            cfg: self.cfg,
            renew: Some(renew),
        }
    }

    /// Base URL this handle talks to.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Whether the handle holds session cookies, whatever their state.
    pub fn has_session(&self) -> bool {
        self.has_session.get()
    }

    // --- authentication ---------------------------------------------------

    /// Post `password` once. On success the handle holds a session, which
    /// [`session_cookies`](Self::session_cookies) gives for keeping.
    pub fn sign_in(&self, username: &str, password: &str) -> std::result::Result<(), auth::Failed> {
        auth::login(&self.client, username, password)?;
        self.has_session.set(true);
        Ok(())
    }

    /// Take session cookies that were kept, another command's sign-in among them.
    pub fn seed_session(&self, cookies: &[String]) {
        if !cookies.is_empty() {
            self.client.seed_cookies(cookies);
            self.has_session.set(true);
        }
    }

    /// The session cookies as `name=value` strings, for keeping.
    pub fn session_cookies(&self) -> Vec<String> {
        self.client.snapshot_cookies()
    }

    /// Whether the session is still authenticated.
    ///
    /// Short-circuits to `false` with no network call when there is no session;
    /// otherwise confirms with the portal that the cookies are still good.
    pub fn is_authenticated(&self) -> Result<bool> {
        if !self.has_session.get() {
            return Ok(false);
        }
        auth::verify(&self.client)
    }

    fn ensure_authenticated(&self) -> Result<()> {
        if self.is_authenticated()? {
            return Ok(());
        }
        match self.renew {
            Some(renew) => renew.renew(self),
            None => Err(Error::NotAuthenticated),
        }
    }

    /// Gate for account-scoped reads: require a session, then activate the
    /// requested account (if any) so the following page reports its data.
    fn ready(&self) -> Result<()> {
        self.ensure_authenticated()?;
        if let Some(acct) = &self.active_account {
            if !accounts::select(&self.client, acct)? {
                return Err(accounts::not_linked(
                    acct,
                    &accounts::numbers(&self.client)?,
                ));
            }
        }
        Ok(())
    }

    // --- linked accounts --------------------------------------------------

    /// List the accounts linked to the current login.
    pub fn list_accounts(&self) -> Result<Vec<LinkedAccount>> {
        self.ensure_authenticated()?;
        accounts::list(&self.client)
    }

    /// Activate a specific linked account for the session.
    pub fn select_account(&self, account_number: &str) -> Result<()> {
        self.ensure_authenticated()?;
        if accounts::select(&self.client, account_number)? {
            Ok(())
        } else {
            Err(accounts::not_linked(
                account_number,
                &accounts::numbers(&self.client)?,
            ))
        }
    }

    // --- authenticated data ----------------------------------------------

    /// Account summary from the post-login landing page (balance, due date, ...),
    /// enriched with the account holder name + service address (which come from
    /// the linked-accounts list, not the landing page).
    pub fn account_summary(&self) -> Result<Account> {
        self.ready()?;
        let mut acct = self.fetch_account()?;
        if acct.name.is_none() || acct.service_address.is_none() {
            let accounts = accounts::list(&self.client)?;
            if let Some(l) = find_linked(&accounts, &acct.account_number) {
                if acct.name.is_none() {
                    acct.name = l.name.clone();
                }
                if acct.service_address.is_none() {
                    acct.service_address = l.service_address.clone();
                }
            }
        }
        Ok(acct)
    }

    /// An at-a-glance overview (account summary + service snapshot + enrollment),
    /// activating the account and authenticating once for the whole set.
    pub fn summary(&self) -> Result<Summary> {
        self.ready()?;
        Ok(Summary {
            account: self.fetch_account()?,
            service: self.fetch_service()?,
            enrollment: self.fetch_enrollment()?,
        })
    }

    /// A compact machine-readable snapshot for dashboards: balance, due/past-due,
    /// last payment, usage stats, and ledger totals — one authenticated call.
    pub fn snapshot(&self) -> Result<Snapshot> {
        self.ready()?;
        let snap = self.build_snapshot(None)?;
        // Attach human identity (name / service address) for the active account.
        let accounts = accounts::list(&self.client)?;
        if let Some(l) = snap
            .account
            .as_deref()
            .and_then(|n| find_linked(&accounts, n))
        {
            return Ok(Snapshot {
                name: l.name.clone(),
                service_address: l.service_address.clone(),
                ..snap
            });
        }
        Ok(snap)
    }

    /// A snapshot for every linked account. Authenticates once, then activates
    /// and snapshots each account in turn. Ignores `--account`/`default_account`
    /// (the point is all of them); a single-account login yields one entry.
    pub fn snapshot_all(&self) -> Result<Vec<Snapshot>> {
        self.ensure_authenticated()?;
        let accounts = accounts::list(&self.client)?;
        let mut out = Vec::with_capacity(accounts.len());
        for a in &accounts {
            if !accounts::select(&self.client, &a.account_number)? {
                return Err(accounts::not_linked(
                    &a.account_number,
                    &accounts::numbers(&self.client)?,
                ));
            }
            out.push(self.build_snapshot(Some(a))?);
        }
        Ok(out)
    }

    /// Build a snapshot of the currently-active account. Assumes the caller has
    /// already authenticated and activated the desired account. `identity` (the
    /// matching linked account, if known) supplies the name / service address.
    fn build_snapshot(&self, identity: Option<&LinkedAccount>) -> Result<Snapshot> {
        let account = self.fetch_account()?;
        let service = self.fetch_service()?;
        let usage_records = usage::fetch(&self.client)?;
        let txns = scrape::parse_transactions(&self.client.get_text(pages::TRANSACTION_HISTORY)?);
        // A just-submitted payment shows in the ledger as "Pending" before the
        // balance reflects it; surface that so callers see the effective owed.
        let pending = model::pending_payment_total(&txns);
        let (pending_payments, effective_balance) = if pending.cents > 0 {
            let eff = account
                .balance
                .map(|b| Money::from_cents(b.cents - pending.cents));
            (Some(pending), eff)
        } else {
            (None, None)
        };
        Ok(Snapshot {
            account: (!account.account_number.is_empty()).then(|| account.account_number.clone()),
            name: identity.and_then(|l| l.name.clone()),
            service_address: identity.and_then(|l| l.service_address.clone()),
            past_due: is_past_due(account.balance, account.due_date.as_deref(), date::today()),
            balance: account.balance,
            due_date: account.due_date,
            pending_payments,
            effective_balance,
            last_payment_amount: service.last_payment_amount,
            last_payment_date: service.last_payment_date,
            usage: UsageStats::from_records(&usage_records),
            ledger: TransactionSummary::from_transactions(&txns),
        })
    }

    // Fetch helpers assume the caller already ran `ready()`, so `summary()` can
    // compose several without repeating the auth/account-activation round-trips.
    /// The account number the portal now reports, without selecting one first.
    /// `None` when the page does not state it, as the login page a lapsed session
    /// lands on does not.
    pub fn reported_account(&self) -> Result<Option<String>> {
        let number = self.fetch_account()?.account_number;
        Ok((!number.trim().is_empty()).then_some(number))
    }

    fn fetch_account(&self) -> Result<Account> {
        let html = self.client.get_text(pages::HOME)?;
        Ok(scrape::parse_account_summary(&html))
    }

    fn fetch_service(&self) -> Result<ServiceInfo> {
        let html = self.client.get_text(pages::SERVICE_INFORMATION)?;
        Ok(scrape::parse_service_info(&html))
    }

    fn fetch_enrollment(&self) -> Result<Enrollment> {
        let ebill_html = self.client.get_text(pages::EBILL_REGISTRATION)?;
        let account_number = scrape::account_number_from_page(&ebill_html);
        let (paperless, ebill_email) = match &account_number {
            Some(a) => scrape::parse_ebill(&ebill_html, a),
            None => (None, None),
        };
        let autopay_html = self.client.get_text(pages::AUTOPAY)?;
        let (autopay_plan, autopay_draw_day, autopay_draw_amount) =
            scrape::parse_autopay(&autopay_html);
        Ok(Enrollment {
            account_number,
            paperless,
            ebill_email,
            autopay: Some(autopay_plan.is_some()),
            autopay_plan,
            autopay_draw_day,
            autopay_draw_amount,
        })
    }

    /// Billing history (statements).
    pub fn bills(&self) -> Result<Vec<Bill>> {
        self.ready()?;
        let html = self.client.get_text(pages::BILLING_HISTORY)?;
        Ok(scrape::parse_bills(&html))
    }

    /// Metered usage / consumption history (submits the service form if needed).
    pub fn usage(&self) -> Result<Vec<UsageRecord>> {
        self.ready()?;
        usage::fetch(&self.client)
    }

    /// Compare your consumption to a street/region/city average.
    pub fn usage_compare(&self, target: CompareTarget) -> Result<Vec<UsageComparison>> {
        self.ready()?;
        usage::compare(&self.client, target)
    }

    /// Meter-reading history (date, meter #, prev/current read, consumption).
    pub fn meter_reads(&self) -> Result<Vec<MeterRead>> {
        self.ready()?;
        usage::fetch_meter_reads(&self.client)
    }

    /// Service snapshot for the active account (last read/bill/payment).
    pub fn service_info(&self) -> Result<ServiceInfo> {
        self.ready()?;
        self.fetch_service()
    }

    /// Paperless (eBill) and autopay enrollment status for the active account.
    pub fn enrollment(&self) -> Result<Enrollment> {
        self.ready()?;
        self.fetch_enrollment()
    }

    /// Download a bill's statement PDF bytes. Errors if the bill carries no
    /// eBill link, or if the portal returns something that isn't a PDF (e.g. an
    /// expired session bouncing to a login page).
    pub fn download_bill(&self, bill: &Bill) -> Result<Vec<u8>> {
        self.ready()?;
        let url = bill.document_url.as_deref().ok_or_else(|| {
            Error::invalid("this statement has no downloadable PDF (no Web Bill link)")
        })?;
        let bytes = self.client.get_bytes(url)?;
        if !bytes.starts_with(b"%PDF") {
            return Err(Error::Portal(
                "expected a PDF but got something else (session may have expired)".into(),
            ));
        }
        Ok(bytes)
    }

    /// Ledger transaction history (charges, payments, adjustments).
    pub fn transactions(&self) -> Result<Vec<Transaction>> {
        self.ready()?;
        let html = self.client.get_text(pages::TRANSACTION_HISTORY)?;
        Ok(scrape::parse_transactions(&html))
    }

    /// Account holder profile (from the DNN ManageUsers "Change Profile" page).
    /// Profile is per-login, so it isn't account-scoped.
    pub fn profile(&self) -> Result<Profile> {
        self.ensure_authenticated()?;
        let html = self.client.get_text(pages::CHANGE_PROFILE)?;
        Ok(scrape::parse_profile(&html))
    }

    /// Convenience: current balance due, if the summary exposes it.
    pub fn balance(&self) -> Result<Option<Money>> {
        Ok(self.account_summary()?.balance)
    }

    // --- public payment flow ---------------------------------------------

    /// Validate a customer/account pair and read the amount due (no login).
    ///
    /// This runs through a fresh **guest** client with no session cookies:
    /// `OnlinePayment.aspx` 302-redirects an authenticated session to an
    /// "Access Denied" page (the public one-time-payment form is for guests),
    /// so reusing the logged-in client would break the lookup.
    pub fn payment_quote(
        &self,
        customer_number: &str,
        account_number: &str,
    ) -> Result<PaymentQuote> {
        payment::quote(&self.guest_client()?, customer_number, account_number)
    }

    /// A fresh client with no seeded session cookies, for public/guest flows.
    fn guest_client(&self) -> Result<Client> {
        let timeout = Duration::from_secs(self.cfg.timeout_secs.unwrap_or(30));
        Client::new(&self.base_url, timeout)
    }

    /// Static contact / service information (no network call).
    pub fn contact(&self) -> Contact {
        Contact::default()
    }
}

#[cfg(test)]
mod tests {
    use super::{find_linked, is_past_due};
    use crate::model::{LinkedAccount, Money};

    #[test]
    fn find_linked_matches_tolerating_leading_zeros() {
        let accounts = vec![
            LinkedAccount {
                account_number: "001234".into(),
                name: Some("A".into()),
                service_address: Some("1 St".into()),
                ..Default::default()
            },
            LinkedAccount {
                account_number: "567890".into(),
                service_address: Some("2 Ave".into()),
                ..Default::default()
            },
        ];
        assert_eq!(
            find_linked(&accounts, "1234").map(|l| l.account_number.as_str()),
            Some("001234"),
            "leading zeros on either side still match"
        );
        assert_eq!(
            find_linked(&accounts, "567890").map(|l| l.service_address.as_deref()),
            Some(Some("2 Ave"))
        );
        assert!(find_linked(&accounts, "999999").is_none());
    }

    #[test]
    fn past_due_needs_both_a_balance_and_a_passed_due_date() {
        let today = (2026, 7, 17);
        let owed = Some(Money::from_cents(5676));
        // Owed + due date already passed → past due.
        assert!(is_past_due(owed, Some("6/1/2026"), today));
        // Owed but due date is still in the future → not past due.
        assert!(!is_past_due(owed, Some("8/5/2026"), today));
        // Nothing owed → never past due, even with an old due date.
        assert!(!is_past_due(Some(Money::ZERO), Some("6/1/2026"), today));
        assert!(!is_past_due(
            Some(Money::from_cents(-100)),
            Some("6/1/2026"),
            today
        ));
        // Missing/unparseable due date → not past due.
        assert!(!is_past_due(owed, None, today));
        assert!(!is_past_due(owed, Some("n/a"), today));
    }
}

#[cfg(test)]
mod portal_tests {
    use super::*;

    #[test]
    fn a_handle_without_a_session_needs_no_network_to_know_it() {
        let cfg = Config {
            base_url: Some("http://127.0.0.1:9".into()),
            ..Config::default()
        };
        let portal = Portal::without_session(&cfg).unwrap();
        assert!(!portal.has_session());
        assert!(!portal.is_authenticated().unwrap());
        assert!(matches!(
            portal.list_accounts(),
            Err(Error::NotAuthenticated)
        ));
    }
}
