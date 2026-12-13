//! Command handlers. Each returns `anyhow::Result<()>` and prints its own
//! output (table, JSON, or CSV) via [`Format`].

use crate::cli::*;
use crate::config::{self, Config as Profiles};
use crate::output::{opt, Format};
use crate::signin::Account;
use crate::BIN;
use anyhow::{anyhow, Context, Result};
use pk_cli_core::{CliError, CommonArgs};
use pk_cli_utility::{Paged, Statement, UsagePeriod, UtilitySummary};
use std::cell::OnceCell;
use tojfl_sdk::{CompareTarget, Config, Portal};

/// Shared context threaded through handlers.
pub struct Ctx<'a> {
    pub fmt: Format,
    /// The TOML's shared settings, with `--base-url` applied.
    pub cfg: Config,
    pub verbose: bool,
    pub common: &'a CommonArgs,
    pub global: &'a GlobalOpts,
    /// The profile of `--profile`, built the first time a command needs it.
    account: OnceCell<Account>,
}

impl<'a> Ctx<'a> {
    pub fn new(fmt: Format, cfg: Config, global: &'a GlobalOpts) -> Self {
        Ctx {
            fmt,
            cfg,
            verbose: global.common.verbose,
            common: &global.common,
            global,
            account: OnceCell::new(),
        }
    }

    /// The account of `--profile`, which must be given and configured: the first thing
    /// a command that touches an account does, before the keychain is read.
    pub fn account(&self) -> std::result::Result<&Account, CliError> {
        if let Some(account) = self.account.get() {
            return Ok(account);
        }
        let profiles = Profiles::load()?;
        let name = self.global.profile.require(&profiles.profiles, BIN)?;
        let stored = profiles.profiles.stored(&name)?;
        let account = Account::new(&profiles, stored, &self.cfg, self.global.account.as_deref())?;
        Ok(self.account.get_or_init(|| account))
    }

    /// The portal with the profile's session, which signs in again when it has ended.
    fn portal(&self) -> Result<Portal<'_>> {
        let account = self.account()?;
        let portal = account.portal()?;
        if self.verbose {
            eprintln!(
                "[tojfl] base_url={} profile={}",
                portal.base_url(),
                account.name()
            );
        }
        Ok(portal)
    }

    /// The profile's name in a hint, or `<NAME>`.
    fn profile_hint(&self) -> String {
        match self.account.get() {
            Some(account) => account.name().to_string(),
            None => "<NAME>".into(),
        }
    }
}

// --- utility/v1 profile mapping -------------------------------------------

/// SDK cents → profile `Money` (string-decimal dollars, utility/v1).
pub(crate) fn pk_money(m: tojfl_sdk::Money) -> pk_cli_core::Money {
    let c = m.cents;
    pk_cli_core::Money::usd(format!(
        "{}{}.{:02}",
        if c < 0 { "-" } else { "" },
        (c / 100).abs(),
        (c % 100).abs()
    ))
}

/// Portal date text (`MM/DD/YYYY`, `Mon DD, YYYY`) → ISO `YYYY-MM-DD` per the
/// profile contract; unrecognized text passes through verbatim.
pub(crate) fn iso_date(s: &str) -> String {
    match tojfl_sdk::date::parse(s) {
        Some((y, m, d)) => format!("{y:04}-{m:02}-{d:02}"),
        None => s.to_string(),
    }
}

/// The `utility-summary/v1` card for a summary.
pub(crate) fn summary_dto(s: &tojfl_sdk::Summary) -> UtilitySummary {
    let mut dto = UtilitySummary::new(pk_money(
        s.account.balance.unwrap_or(tojfl_sdk::Money::ZERO),
    ));
    dto.due_date = s.account.due_date.as_deref().map(iso_date);
    let acct = if s.account.account_number.is_empty() {
        s.enrollment.account_number.clone()
    } else {
        Some(s.account.account_number.clone())
    };
    dto.account = acct.filter(|a| !a.is_empty());
    dto.autopay = s.enrollment.autopay;
    dto
}

/// A bill as `statement/v1`; `pos` is its 1-based position in the full history,
/// the id `bills get <N>` takes.
pub(crate) fn statement_of(pos: usize, b: &tojfl_sdk::Bill) -> Statement {
    Statement {
        id: pos.to_string(),
        date: Some(iso_date(&b.date)),
        amount: pk_money(b.amount.unwrap_or(tojfl_sdk::Money::ZERO)),
        due_date: b.due_date.as_deref().map(iso_date),
        paid: None,
    }
}

/// A usage row as `usage-period/v1`. A row without a parseable quantity is
/// unusable for consumers and skipped (same rule the SDK's stats use).
pub(crate) fn usage_of(u: &tojfl_sdk::UsageRecord) -> Option<UsagePeriod> {
    Some(UsagePeriod {
        period: u.period.clone(),
        quantity: u.quantity?,
        unit: u.unit.clone().unwrap_or_default(),
        cost: None,
    })
}

/// `info` — cli-info/v1 capability discovery.
pub fn info(_ctx: &Ctx) -> Result<()> {
    use pk_cli_core::info::{AuthInfo, CliInfo};
    let info = CliInfo::new(
        "tojfl",
        env!("CARGO_PKG_VERSION"),
        "https://github.com/utilities-toolbelt/town-of-jupiter-fl-cli",
        AuthInfo {
            required: true,
            method: "password".into(),
            login_hint: Some(format!("{BIN} auth login --profile <NAME>")),
        },
        &[
            "profiles",
            "summary",
            "snapshot",
            "account",
            "balance",
            "bills",
            "documents",
            "usage",
            "meters",
            "transactions",
            "pay",
            "profile",
            "ebill",
            "service",
            "mcp",
            "contact",
        ],
    )
    .with_profiles(&[pk_cli_utility::PROFILE, pk_cli_documents::PROFILE]);
    pk_cli_core::output::json(&serde_json::to_value(&info)?);
    Ok(())
}

// --- summary --------------------------------------------------------------

pub fn summary(ctx: &Ctx) -> Result<()> {
    let portal = ctx.portal()?;
    let s = portal.summary()?;
    if ctx.fmt.json {
        // utility/v1: the canonical card DTO. The full provider payload
        // stays available via `snapshot --json`.
        ctx.fmt.print_json(&summary_dto(&s))?;
    } else {
        let acct = if s.account.account_number.is_empty() {
            opt(&s.enrollment.account_number)
        } else {
            s.account.account_number.clone()
        };
        let last_payment = match (&s.service.last_payment_amount, &s.service.last_payment_date) {
            (None, None) => "—".to_string(),
            (a, d) => format!("{} on {}", opt(a), opt(d)),
        };
        ctx.fmt.print_kv(
            "Account Overview",
            &[
                ("Account #", acct),
                ("Balance", opt(&s.account.balance)),
                ("Due date", opt(&s.account.due_date)),
                ("Last read date", opt(&s.service.last_read_date)),
                ("Last bill", opt(&s.service.last_bill_amount)),
                ("Last payment", last_payment),
                ("Paperless", tri_state(s.enrollment.paperless).into()),
                ("Autopay", tri_state(s.enrollment.autopay).into()),
            ],
        );
    }
    Ok(())
}

// --- snapshot -------------------------------------------------------------

pub fn snapshot(ctx: &Ctx, all_accounts: bool) -> Result<()> {
    let portal = ctx.portal()?;
    if all_accounts {
        let snaps = portal.snapshot_all()?;
        if ctx.fmt.json {
            // An array keeps the shape stable regardless of account count.
            ctx.fmt.print_json(&snaps)?;
        } else {
            // Row-oriented (one row per account) so CSV stays a single valid
            // table and each account is self-describing.
            let rows: Vec<Vec<String>> = snaps.iter().map(snapshot_row).collect();
            ctx.fmt.print_table(&SNAPSHOT_COLUMNS, &rows);
        }
    } else {
        let s = portal.snapshot()?;
        if ctx.fmt.json {
            ctx.fmt.print_json(&s)?;
        } else {
            print_snapshot_kv(ctx, &s);
        }
    }
    Ok(())
}

const SNAPSHOT_COLUMNS: [&str; 13] = [
    "Account #",
    "Name",
    "Service address",
    "Balance",
    "Pending",
    "Effective",
    "Due date",
    "Past due",
    "Last payment",
    "Usage",
    "Charges",
    "Payments",
    "Net",
];

/// A single snapshot as a row aligned to [`SNAPSHOT_COLUMNS`].
fn snapshot_row(s: &tojfl_sdk::Snapshot) -> Vec<String> {
    vec![
        opt(&s.account),
        opt(&s.name),
        opt(&s.service_address),
        opt(&s.balance),
        opt(&s.pending_payments),
        opt(&s.effective_balance),
        opt(&s.due_date),
        if s.past_due { "yes" } else { "no" }.into(),
        snapshot_last_payment(s),
        snapshot_usage(s),
        s.ledger.charges.to_string(),
        s.ledger.payments.to_string(),
        s.ledger.net.to_string(),
    ]
}

fn snapshot_last_payment(s: &tojfl_sdk::Snapshot) -> String {
    match (&s.last_payment_amount, &s.last_payment_date) {
        (None, None) => "—".to_string(),
        (a, d) => format!("{} on {}", opt(a), opt(d)),
    }
}

fn snapshot_usage(s: &tojfl_sdk::Snapshot) -> String {
    match &s.usage {
        Some(u) => format!(
            "{} avg over {} periods{}",
            fmt_num(u.average),
            u.periods,
            u.unit
                .as_deref()
                .map(|x| format!(" ({x})"))
                .unwrap_or_default()
        ),
        None => "—".to_string(),
    }
}

/// Render one snapshot as a flattened key/value block (single-account view).
fn print_snapshot_kv(ctx: &Ctx, s: &tojfl_sdk::Snapshot) {
    // Always shown (matching `account show` and the --all-accounts table),
    // "—" when absent — unlike the genuinely-optional pending rows below.
    let mut pairs: Vec<(&str, String)> = vec![
        ("Account #", opt(&s.account)),
        ("Name", opt(&s.name)),
        ("Service address", opt(&s.service_address)),
        ("Balance", opt(&s.balance)),
    ];
    // Only present when a payment is still pending (otherwise balance is final).
    if let Some(p) = &s.pending_payments {
        pairs.push(("Pending payments", p.to_string()));
    }
    if let Some(e) = &s.effective_balance {
        pairs.push(("Effective balance", e.to_string()));
    }
    pairs.extend([
        ("Due date", opt(&s.due_date)),
        ("Past due", if s.past_due { "yes" } else { "no" }.into()),
        ("Last payment", snapshot_last_payment(s)),
        ("Usage", snapshot_usage(s)),
        ("Ledger charges", s.ledger.charges.to_string()),
        ("Ledger payments", s.ledger.payments.to_string()),
        ("Ledger net", s.ledger.net.to_string()),
    ]);
    ctx.fmt.print_kv("Account Snapshot", &pairs);
}

// --- account --------------------------------------------------------------

pub fn account(ctx: &Ctx, cmd: &AccountCmd) -> Result<()> {
    match cmd {
        AccountCmd::Show => account_show(ctx),
        AccountCmd::List => account_list(ctx),
    }
}

fn account_show(ctx: &Ctx) -> Result<()> {
    let portal = ctx.portal()?;
    let acct = portal.account_summary()?;
    if ctx.fmt.json {
        ctx.fmt.print_json(&acct)?;
    } else {
        ctx.fmt.print_kv(
            "Account Summary",
            &[
                ("Name", opt(&acct.name)),
                ("Service address", opt(&acct.service_address)),
                ("Balance", opt(&acct.balance)),
                ("Due date", opt(&acct.due_date)),
                (
                    "Account #",
                    if acct.account_number.is_empty() {
                        "—".into()
                    } else {
                        acct.account_number.clone()
                    },
                ),
            ],
        );
    }
    Ok(())
}

fn account_list(ctx: &Ctx) -> Result<()> {
    let portal = ctx.portal()?;
    let accounts = portal.list_accounts()?;
    if ctx.fmt.json {
        ctx.fmt.print_json(&accounts)?;
    } else {
        let rows: Vec<Vec<String>> = accounts
            .iter()
            .map(|a| {
                vec![
                    a.account_number.clone(),
                    opt(&a.name),
                    opt(&a.service_address),
                    opt(&a.past_due),
                    opt(&a.balance),
                ]
            })
            .collect();
        ctx.fmt.print_table(
            &[
                "Account #",
                "Name",
                "Service address",
                "Past due",
                "Balance",
            ],
            &rows,
        );
        if accounts.len() > 1 {
            eprintln!(
                "Tip: target one with `tojfl --profile {} --account <ACCOUNT#> <command>`.",
                ctx.profile_hint()
            );
        }
    }
    Ok(())
}

pub fn balance(ctx: &Ctx) -> Result<()> {
    let portal = ctx.portal()?;
    let bal = portal.balance()?;
    if ctx.fmt.json {
        // utility/v1: same DTO as `summary` — the profile's second entry
        // point (no due date without the full summary fetch).
        let dto = UtilitySummary::new(pk_money(bal.unwrap_or(tojfl_sdk::Money::ZERO)));
        ctx.fmt.print_json(&dto)?;
    } else {
        match bal {
            Some(b) => println!("Balance due: {b}"),
            None => println!("Balance not available."),
        }
    }
    Ok(())
}

// --- bills ----------------------------------------------------------------

pub fn bills(ctx: &Ctx, cmd: &BillsCmd) -> Result<()> {
    let portal = ctx.portal()?;
    let items = portal.bills()?;

    if let BillsCmd::Get(args) = cmd {
        return bills_get(ctx, &portal, &items, args);
    }

    // Keep each bill's 1-based position in the full history — that position
    // is the id `bills get <N>` takes, so it must survive filtering.
    let mut indexed: Vec<(usize, tojfl_sdk::Bill)> = items
        .into_iter()
        .enumerate()
        .map(|(i, b)| (i + 1, b))
        .collect();
    match cmd {
        BillsCmd::Latest => indexed.truncate(1),
        BillsCmd::List {
            limit,
            since,
            until,
        } => {
            let (since, until) = date_bounds(since, until)?;
            indexed.retain(|(_, b)| tojfl_sdk::date::in_range(&b.date, since, until));
            if let Some(n) = limit {
                indexed.truncate(*n);
            }
        }
        BillsCmd::Get(_) => unreachable!("handled above"),
    }
    let items: Vec<tojfl_sdk::Bill> = indexed.iter().map(|(_, b)| b.clone()).collect();
    if ctx.fmt.json {
        // utility/v1: statement-list/v1 envelope.
        let statements: Vec<Statement> = indexed
            .iter()
            .map(|(pos, b)| statement_of(*pos, b))
            .collect();
        ctx.fmt.print_json(&Paged::new("statement", statements))?;
    } else {
        let rows: Vec<Vec<String>> = items
            .iter()
            .map(|b| {
                vec![
                    b.date.clone(),
                    opt(&b.current_charges),
                    opt(&b.amount),
                    opt(&b.balance_forward),
                    opt(&b.due_date),
                    if b.document_url.is_some() {
                        "✓".into()
                    } else {
                        "—".into()
                    },
                ]
            })
            .collect();
        ctx.fmt.print_table(
            &["Date", "Current", "Total", "Fwd", "Due date", "PDF"],
            &rows,
        );
        if items.iter().any(|b| b.document_url.is_some()) {
            eprintln!(
                "Tip: download a statement with `tojfl bills get <N> --profile {}` (1 = most recent).",
                ctx.profile_hint()
            );
        }
    }
    Ok(())
}

/// `tojfl documents` — statement PDFs as the documents/v1 profile.
///
/// Town of Jupiter statements are the downloadable bill PDFs; only bills with a
/// `document_url` are fetchable. A document's id is its ISO bill date, so
/// `documents download 2026-03-15` fetches that statement — the same PDF
/// `bills get <N>` produces. Reuses `portal.bills()` / `portal.download_bill`.
pub fn documents(ctx: &Ctx, cmd: &DocumentsCmd) -> Result<()> {
    // Alias so the documents/v1 envelope is never confused with the utility/v1
    // `Paged` imported at module scope.
    use pk_cli_documents::{Document, Paged as DocumentPaged};
    let portal = ctx.portal()?;
    let bills = portal.bills()?;
    match cmd {
        DocumentsCmd::List {
            limit,
            since,
            until,
        } => {
            let (since, until) = date_bounds(since, until)?;
            let mut docs: Vec<Document> = bills
                .iter()
                .filter(|b| b.document_url.is_some())
                .filter(|b| tojfl_sdk::date::in_range(&b.date, since, until))
                .map(document_of)
                .collect();
            if let Some(n) = limit {
                docs.truncate(*n);
            }
            if ctx.fmt.json {
                ctx.fmt.print_json(&DocumentPaged::new("document", docs))?;
            } else {
                let rows: Vec<Vec<String>> = docs
                    .iter()
                    .map(|d| {
                        vec![
                            d.date.clone().unwrap_or_default(),
                            d.name.clone(),
                            d.id.clone(),
                        ]
                    })
                    .collect();
                ctx.fmt.print_table(&["DATE", "NAME", "ID"], &rows);
            }
            Ok(())
        }
        DocumentsCmd::Download(args) => {
            if args.all {
                documents_download_all(ctx, &portal, &bills, args)
            } else {
                documents_download_one(ctx, &portal, &bills, args)
            }
        }
    }
}

/// One downloadable bill → a documents/v1 [`Document`] (id = ISO bill date; no
/// financial fields — an `amount` is the utility/v1 statement's concern).
fn document_of(b: &tojfl_sdk::Bill) -> pk_cli_documents::Document {
    let date = iso_date(&b.date);
    let mut d =
        pk_cli_documents::Document::new(date.clone(), format!("Town of Jupiter statement {date}"));
    d.date = Some(date);
    d.category = Some("statement".into());
    d
}

fn documents_download_one(
    ctx: &Ctx,
    portal: &Portal,
    bills: &[tojfl_sdk::Bill],
    args: &DocumentsDownloadArgs,
) -> Result<()> {
    if ctx.fmt.json && args.output.as_deref() == Some("-") {
        return Err(anyhow!(
            "--json and `-o -` are mutually exclusive: a binary PDF can't be JSON-encoded"
        ));
    }
    let bill = find_statement(bills, args.id.as_deref())?;
    let pdf = portal
        .download_bill(bill)
        .context("downloading statement PDF")?;
    let iso = iso_date(&bill.date);

    if args.output.as_deref() == Some("-") {
        use std::io::Write;
        return std::io::stdout()
            .write_all(&pdf)
            .context("writing PDF to stdout");
    }
    let path = resolve_doc_path(args.output.as_deref(), &iso);
    std::fs::write(&path, &pdf).with_context(|| format!("writing {path}"))?;
    let saved = saved_doc(bill, &path, pdf.len());
    if ctx.fmt.json {
        ctx.fmt.print_json(&saved)?;
    } else {
        println!("{path}");
        eprintln!("saved statement {iso} ({} KB) to {path}", pdf.len() / 1024);
    }
    Ok(())
}

fn documents_download_all(
    ctx: &Ctx,
    portal: &Portal,
    bills: &[tojfl_sdk::Bill],
    args: &DocumentsDownloadArgs,
) -> Result<()> {
    if args.output.as_deref() == Some("-") {
        return Err(anyhow!(
            "--all can't stream to stdout; give a directory with -o, or omit it"
        ));
    }
    let dir = args.output.clone().unwrap_or_default();
    if !dir.is_empty() && !std::path::Path::new(&dir).exists() {
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {dir}"))?;
    }
    let mut saved = Vec::new();
    for b in bills.iter().filter(|b| b.document_url.is_some()) {
        let iso = iso_date(&b.date);
        let name = format!("bill-{iso}.pdf");
        let path = if dir.is_empty() {
            name
        } else {
            std::path::Path::new(&dir).join(&name).display().to_string()
        };
        let pdf = portal
            .download_bill(b)
            .context("downloading statement PDF")?;
        std::fs::write(&path, &pdf).with_context(|| format!("writing {path}"))?;
        saved.push(saved_doc(b, &path, pdf.len()));
    }
    let where_to = if dir.is_empty() { ".".to_string() } else { dir };
    let batch = pk_cli_documents::DownloadBatch::new(where_to, saved);
    if ctx.fmt.json {
        ctx.fmt.print_json(&batch)?;
    } else {
        for it in &batch.items {
            println!("{}", it.path);
        }
        eprintln!(
            "saved {} statement(s), {} bytes → {}",
            batch.count, batch.bytes_total, batch.dir
        );
    }
    Ok(())
}

fn resolve_doc_path(output: Option<&str>, iso: &str) -> String {
    let default_name = format!("bill-{iso}.pdf");
    match output {
        None => default_name,
        Some(o) if std::path::Path::new(o).is_dir() => std::path::Path::new(o)
            .join(&default_name)
            .display()
            .to_string(),
        Some(o) => o.to_string(),
    }
}

/// Find the statement to download: the downloadable bill whose ISO date matches
/// `id`, or (with no id) the most recent downloadable one — mirroring
/// `bills get`'s default-to-latest.
fn find_statement<'a>(
    bills: &'a [tojfl_sdk::Bill],
    id: Option<&str>,
) -> Result<&'a tojfl_sdk::Bill> {
    match id {
        Some(id) => bills
            .iter()
            .find(|b| b.document_url.is_some() && iso_date(&b.date) == id)
            .ok_or_else(|| {
                tojfl_sdk::Error::NotFound(format!(
                    "no downloadable statement dated {id} — see `tojfl documents list --profile <NAME>`"
                ))
                .into()
            }),
        None => bills
            .iter()
            .find(|b| b.document_url.is_some())
            .ok_or_else(|| {
                tojfl_sdk::Error::NotFound("no downloadable statements found".into()).into()
            }),
    }
}

/// The download result, built from the same [`document_of`] mapping the list
/// path uses, so `documents list` and `documents download --json` never diverge.
fn saved_doc(b: &tojfl_sdk::Bill, path: &str, bytes: usize) -> pk_cli_documents::SavedDocument {
    pk_cli_documents::SavedDocument::from_document(&document_of(b), path.to_string(), bytes as u64)
}

fn bills_get(
    ctx: &Ctx,
    portal: &Portal,
    items: &[tojfl_sdk::Bill],
    args: &BillsGetArgs,
) -> Result<()> {
    // A raw PDF stream can't also be JSON — reject the conflict up front rather
    // than silently ignoring --json (every other command honors it).
    if ctx.fmt.json && args.output.as_deref() == Some("-") {
        return Err(anyhow!(
            "--json and `-o -` are mutually exclusive: a binary PDF can't be JSON-encoded"
        ));
    }
    if args.index == 0 || args.index > items.len() {
        return Err(tojfl_sdk::Error::NotFound(format!(
            "no statement at position {} — the billing history has {} statement(s)",
            args.index,
            items.len()
        ))
        .into());
    }
    let bill = &items[args.index - 1];
    let pdf = portal
        .download_bill(bill)
        .context("downloading statement PDF")?;

    if args.output.as_deref() == Some("-") {
        use std::io::Write;
        return std::io::stdout()
            .write_all(&pdf)
            .context("writing PDF to stdout");
    }

    let path = args.output.clone().unwrap_or_else(|| {
        let safe: String = bill
            .date
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let stem = safe.trim_matches('-');
        format!(
            "bill-{}.pdf",
            if stem.is_empty() {
                args.index.to_string()
            } else {
                stem.to_string()
            }
        )
    });
    std::fs::write(&path, &pdf).with_context(|| format!("writing {path}"))?;

    if ctx.fmt.json {
        ctx.fmt.print_json(&serde_json::json!({
            "saved": path,
            "bytes": pdf.len(),
            "date": bill.date,
        }))?;
    } else {
        println!(
            "✓ Saved statement {} ({} bytes) to {}",
            bill.date,
            pdf.len(),
            path
        );
    }
    Ok(())
}

// --- usage ----------------------------------------------------------------

pub fn usage(ctx: &Ctx, cmd: &UsageCmd) -> Result<()> {
    let portal = ctx.portal()?;
    match cmd {
        UsageCmd::Compare {
            against: Some(group),
        } => usage_compare_group(ctx, &portal, *group),
        UsageCmd::Compare { against: None } => {
            let items = portal.usage()?;
            usage_compare(ctx, &items)
        }
        UsageCmd::Stats { since, until } => usage_stats(ctx, &portal, since, until),
        UsageCmd::List {
            limit,
            since,
            until,
        } => {
            let mut items = portal.usage()?;
            let (since, until) = date_bounds(since, until)?;
            items.retain(|u| tojfl_sdk::date::in_range(&u.period, since, until));
            if let Some(n) = limit {
                items.truncate(*n);
            }
            if ctx.fmt.json {
                // utility/v1: usage-period-list/v1 envelope.
                let periods: Vec<UsagePeriod> = items.iter().filter_map(usage_of).collect();
                ctx.fmt.print_json(&Paged::new("usage-period", periods))?;
            } else {
                let rows: Vec<Vec<String>> = items
                    .iter()
                    .map(|u| {
                        vec![
                            u.period.clone(),
                            u.quantity.map(fmt_num).unwrap_or_else(|| "—".into()),
                            opt(&u.unit),
                            u.days.map(|d| d.to_string()).unwrap_or_else(|| "—".into()),
                            u.average_per_day.map(fmt_num).unwrap_or_else(|| "—".into()),
                        ]
                    })
                    .collect();
                ctx.fmt
                    .print_table(&["Period", "Usage", "Unit", "Days", "Avg/day"], &rows);
            }
            Ok(())
        }
    }
}

fn usage_compare(ctx: &Ctx, items: &[tojfl_sdk::UsageRecord]) -> Result<()> {
    #[derive(serde::Serialize)]
    struct Delta {
        period: String,
        quantity: Option<f64>,
        change: Option<f64>,
        percent: Option<f64>,
    }
    let mut deltas = Vec::new();
    for (i, u) in items.iter().enumerate() {
        let prev = items.get(i + 1).and_then(|p| p.quantity);
        let change = match (u.quantity, prev) {
            (Some(c), Some(p)) => Some(c - p),
            _ => None,
        };
        let percent = match (change, prev) {
            (Some(d), Some(p)) if p != 0.0 => Some(d / p * 100.0),
            _ => None,
        };
        deltas.push(Delta {
            period: u.period.clone(),
            quantity: u.quantity,
            change,
            percent,
        });
    }
    if ctx.fmt.json {
        ctx.fmt.print_json(&deltas)?;
    } else {
        let rows: Vec<Vec<String>> = deltas
            .iter()
            .map(|d| {
                vec![
                    d.period.clone(),
                    d.quantity.map(fmt_num).unwrap_or_else(|| "—".into()),
                    d.change
                        .map(|c| format!("{}{}", if c >= 0.0 { "+" } else { "" }, fmt_num(c)))
                        .unwrap_or_else(|| "—".into()),
                    d.percent
                        .map(|p| format!("{p:+.1}%"))
                        .unwrap_or_else(|| "—".into()),
                ]
            })
            .collect();
        ctx.fmt
            .print_table(&["Period", "Usage", "Δ vs prior", "Δ %"], &rows);
    }
    Ok(())
}

fn usage_stats(
    ctx: &Ctx,
    portal: &Portal,
    since: &Option<String>,
    until: &Option<String>,
) -> Result<()> {
    let mut items = portal.usage()?;
    let (since, until) = date_bounds(since, until)?;
    items.retain(|u| tojfl_sdk::date::in_range(&u.period, since, until));

    let stats = tojfl_sdk::UsageStats::from_records(&items);
    if ctx.fmt.json {
        // Emit an object (or `null` for no data) — stable shape for scripts.
        ctx.fmt.print_json(&stats)?;
        return Ok(());
    }
    let Some(s) = stats else {
        println!("(no usage with a numeric quantity in range)");
        return Ok(());
    };
    let unit = s.unit.as_deref().unwrap_or("");
    let with_unit = |n: f64| {
        if unit.is_empty() {
            fmt_num(n)
        } else {
            format!("{} {unit}", fmt_num(n))
        }
    };
    ctx.fmt.print_kv(
        "Usage Statistics",
        &[
            ("Periods", s.periods.to_string()),
            ("Total", with_unit(s.total)),
            ("Average", with_unit(s.average)),
            ("Min", format!("{} ({})", with_unit(s.min), s.min_period)),
            ("Max", format!("{} ({})", with_unit(s.max), s.max_period)),
        ],
    );
    Ok(())
}

fn usage_compare_group(ctx: &Ctx, portal: &Portal, group: CompareAgainst) -> Result<()> {
    let (target, label) = match group {
        CompareAgainst::Street => (CompareTarget::Street, "street"),
        CompareAgainst::Region => (CompareTarget::Region, "region"),
        CompareAgainst::City => (CompareTarget::City, "city"),
    };
    let rows = portal.usage_compare(target)?;
    if ctx.fmt.json {
        ctx.fmt.print_json(&rows)?;
    } else {
        let avg_header = format!("{label} avg");
        let table: Vec<Vec<String>> = rows
            .iter()
            .map(|r| {
                let delta = match (r.consumption, r.average) {
                    (Some(c), Some(a)) if a != 0.0 => format!("{:+.1}%", (c - a) / a * 100.0),
                    _ => "—".into(),
                };
                vec![
                    r.period.clone(),
                    r.consumption.map(fmt_num).unwrap_or_else(|| "—".into()),
                    r.average.map(fmt_num).unwrap_or_else(|| "—".into()),
                    opt(&r.unit),
                    delta,
                ]
            })
            .collect();
        ctx.fmt.print_table(
            &["Period", "Yours", &avg_header, "Unit", "Δ vs avg"],
            &table,
        );
    }
    Ok(())
}

// --- meters ---------------------------------------------------------------

pub fn meters(
    ctx: &Ctx,
    limit: Option<usize>,
    since: &Option<String>,
    until: &Option<String>,
) -> Result<()> {
    let portal = ctx.portal()?;
    let mut reads = portal.meter_reads()?;
    let (since, until) = date_bounds(since, until)?;
    reads.retain(|r| tojfl_sdk::date::in_range(&r.date, since, until));
    if let Some(n) = limit {
        reads.truncate(n);
    }
    if ctx.fmt.json {
        ctx.fmt.print_json(&reads)?;
    } else {
        let rows: Vec<Vec<String>> = reads
            .iter()
            .map(|r| {
                let n = |v: &Option<f64>| v.map(fmt_num).unwrap_or_else(|| "—".into());
                vec![
                    r.date.clone(),
                    opt(&r.meter),
                    n(&r.previous_read),
                    n(&r.current_read),
                    r.days.map(|d| d.to_string()).unwrap_or_else(|| "—".into()),
                    opt(&r.reading_type),
                    n(&r.consumption),
                ]
            })
            .collect();
        ctx.fmt.print_table(
            &["Date", "Meter", "Prev", "Current", "Days", "Type", "Usage"],
            &rows,
        );
    }
    Ok(())
}

// --- transactions ---------------------------------------------------------

pub fn transactions(ctx: &Ctx, cmd: &TransactionsCmd) -> Result<()> {
    let portal = ctx.portal()?;
    let items = portal.transactions()?;
    match cmd {
        TransactionsCmd::List {
            limit,
            since,
            until,
        } => transactions_list(ctx, items, *limit, since, until),
        TransactionsCmd::Summary { since, until } => transactions_summary(ctx, items, since, until),
    }
}

fn transactions_list(
    ctx: &Ctx,
    mut items: Vec<tojfl_sdk::Transaction>,
    limit: Option<usize>,
    since: &Option<String>,
    until: &Option<String>,
) -> Result<()> {
    let (since, until) = date_bounds(since, until)?;
    items.retain(|t| tojfl_sdk::date::in_range(&t.date, since, until));
    if let Some(n) = limit {
        items.truncate(n);
    }
    if ctx.fmt.json {
        // utility/v1: transaction-list/v1 envelope. Rows without an amount
        // are skipped — the same rule `transactions summary` counts by.
        let txns: Vec<pk_cli_utility::Transaction> = items
            .iter()
            .filter_map(|t| {
                Some(pk_cli_utility::Transaction {
                    date: iso_date(&t.date),
                    amount: pk_money(t.amount?),
                    description: Some(t.description.clone()),
                    kind: None,
                })
            })
            .collect();
        ctx.fmt.print_json(&Paged::new("transaction", txns))?;
    } else {
        let rows: Vec<Vec<String>> = items
            .iter()
            .map(|t| {
                vec![
                    t.date.clone(),
                    t.description.clone(),
                    opt(&t.amount),
                    opt(&t.balance),
                ]
            })
            .collect();
        ctx.fmt
            .print_table(&["Date", "Description", "Amount", "Balance"], &rows);
    }
    Ok(())
}

fn transactions_summary(
    ctx: &Ctx,
    mut items: Vec<tojfl_sdk::Transaction>,
    since: &Option<String>,
    until: &Option<String>,
) -> Result<()> {
    let (since, until) = date_bounds(since, until)?;
    items.retain(|t| tojfl_sdk::date::in_range(&t.date, since, until));
    let s = tojfl_sdk::TransactionSummary::from_transactions(&items);
    if ctx.fmt.json {
        ctx.fmt.print_json(&s)?;
    } else {
        ctx.fmt.print_kv(
            "Transaction Summary",
            &[
                ("Transactions", s.count.to_string()),
                ("Charges", s.charges.to_string()),
                ("Payments & credits", s.payments.to_string()),
                ("Net", s.net.to_string()),
            ],
        );
    }
    Ok(())
}

// --- pay ------------------------------------------------------------------

pub fn pay(ctx: &Ctx, cmd: &PayCmd) -> Result<()> {
    match cmd {
        PayCmd::Quote(args) => {
            let (c, a, acct) = resolve_pay_target(ctx, &args.customer, &args.account)?;
            pay_quote(ctx, &c, &a, acct.as_ref())
        }
        PayCmd::Open(args) => {
            let (c, a, acct) = resolve_pay_target(ctx, &args.customer, &args.account)?;
            pay_open(ctx, &c, &a, args.open, acct.as_ref())
        }
    }
}

/// Resolve the customer/account to pay. If both are given, use them (a pure
/// guest lookup, no login). Otherwise fill the missing part(s) from the
/// logged-in **active** account (honoring `--account`), returning that account
/// so callers can confirm *which* premise is being paid.
fn resolve_pay_target(
    ctx: &Ctx,
    customer: &Option<String>,
    account: &Option<String>,
) -> Result<(String, String, Option<tojfl_sdk::Account>)> {
    if let (Some(c), Some(a)) = (customer, account) {
        return Ok((c.clone(), a.clone(), None));
    }
    let portal = ctx.portal()?;
    let acct = portal.account_summary()?;
    let (c, a) = derive_pay_numbers(customer, account, Some(&acct))?;
    Ok((c, a, Some(acct)))
}

/// Fill the customer/account to pay, using the fetched active `acct` for any
/// part not given explicitly. Pure (no IO) so it's unit-testable. Errors if a
/// number can't be determined from either the flags or the account.
fn derive_pay_numbers(
    customer: &Option<String>,
    account: &Option<String>,
    acct: Option<&tojfl_sdk::Account>,
) -> Result<(String, String)> {
    let c = customer
        .clone()
        .or_else(|| acct.map(|a| a.customer_number.clone()))
        .unwrap_or_default();
    let a = account
        .clone()
        .or_else(|| acct.map(|a| a.account_number.clone()))
        .unwrap_or_default();
    if c.is_empty() || a.is_empty() {
        return Err(tojfl_sdk::Error::Invalid(
            "could not determine the customer/account to pay — pass -c and -a, \
             or name a profile with --profile so they can be read from its account"
                .into(),
        )
        .into());
    }
    Ok((c, a))
}

/// The public lookup runs on a guest client of its own, so it needs no profile and
/// reads nothing stored.
fn guest(ctx: &Ctx) -> Result<Portal<'static>> {
    Ok(Portal::without_session(&ctx.cfg)?)
}

fn pay_quote(
    ctx: &Ctx,
    customer: &str,
    account: &str,
    acct: Option<&tojfl_sdk::Account>,
) -> Result<()> {
    let portal = guest(ctx)?;
    let mut quote = portal.payment_quote(customer, account)?;
    if quote.account_name.is_none() {
        quote.account_name = acct.and_then(|a| a.name.clone());
    }
    if ctx.fmt.json {
        ctx.fmt.print_json(&quote)?;
    } else {
        ctx.fmt.print_kv(
            "Payment Quote",
            &[
                ("Customer #", quote.customer_number.clone()),
                ("Account #", quote.account_number.clone()),
                ("Name", opt(&quote.account_name)),
                (
                    "Service address",
                    opt(&acct.and_then(|a| a.service_address.clone())),
                ),
                ("Amount due", opt(&quote.amount_due)),
                ("Valid", quote.valid.to_string()),
                ("Message", opt(&quote.message)),
                ("Hosted page", opt(&quote.hosted_payment_url)),
            ],
        );
        if quote.hosted_payment_url.is_some() {
            println!("\nCard entry happens on the hosted page above — this tool never handles card data.");
        }
    }
    Ok(())
}

fn pay_open(
    ctx: &Ctx,
    customer: &str,
    account: &str,
    open: bool,
    acct: Option<&tojfl_sdk::Account>,
) -> Result<()> {
    let portal = guest(ctx)?;
    let mut quote = portal.payment_quote(customer, account)?;
    if quote.account_name.is_none() {
        quote.account_name = acct.and_then(|a| a.name.clone());
    }
    match &quote.hosted_payment_url {
        Some(url) => {
            if open {
                open_in_browser(url)?;
            }
            if ctx.fmt.json {
                ctx.fmt.print_json(&quote)?;
            } else {
                if let Some(name) = &quote.account_name {
                    println!("Paying: {name} (account {})", quote.account_number);
                }
                println!("Hosted payment page: {url}");
                println!("Amount due: {}", opt(&quote.amount_due));
                println!(
                    "\nComplete the payment on that page — this tool never handles card data."
                );
            }
            Ok(())
        }
        None => {
            if ctx.fmt.json {
                ctx.fmt.print_json(&quote)?;
                Ok(())
            } else {
                Err(anyhow!(
                    "could not determine a hosted payment URL{}",
                    quote
                        .message
                        .as_deref()
                        .map(|m| format!(" ({m})"))
                        .unwrap_or_default()
                ))
            }
        }
    }
}

// --- profile --------------------------------------------------------------

pub fn profile(ctx: &Ctx, cmd: &ProfileCmd) -> Result<()> {
    let ProfileCmd::Show = cmd;
    let portal = ctx.portal()?;
    let p = portal.profile()?;
    if ctx.fmt.json {
        ctx.fmt.print_json(&p)?;
    } else {
        let mut pairs = vec![
            ("Username", opt(&p.username)),
            ("First name", opt(&p.first_name)),
            ("Last name", opt(&p.last_name)),
            ("Email", opt(&p.email)),
        ];
        // Keep String values alive for the borrow in print_kv.
        let extra: Vec<(String, String)> = p
            .extra
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (k, v) in &extra {
            pairs.push((k.as_str(), v.clone()));
        }
        ctx.fmt.print_kv("Profile", &pairs);
    }
    Ok(())
}

// --- ebill ----------------------------------------------------------------

pub fn ebill(ctx: &Ctx, cmd: &EbillCmd) -> Result<()> {
    let EbillCmd::Status = cmd;
    let portal = ctx.portal()?;
    let e = portal.enrollment()?;
    if ctx.fmt.json {
        ctx.fmt.print_json(&e)?;
    } else {
        ctx.fmt.print_kv(
            "Enrollment",
            &[
                ("Account #", opt(&e.account_number)),
                ("Paperless / eBill", tri_state(e.paperless).into()),
                ("eBill email", opt(&e.ebill_email)),
                ("Autopay / bank draft", tri_state(e.autopay).into()),
                ("Autopay plan", opt(&e.autopay_plan)),
                ("Draw day", opt(&e.autopay_draw_day)),
                ("Draw amount", opt(&e.autopay_draw_amount)),
            ],
        );
    }
    Ok(())
}

// --- service --------------------------------------------------------------

pub fn service(ctx: &Ctx) -> Result<()> {
    let portal = ctx.portal()?;
    let s = portal.service_info()?;
    if ctx.fmt.json {
        ctx.fmt.print_json(&s)?;
    } else {
        let payment = match (
            &s.last_payment_description,
            &s.last_payment_amount,
            &s.last_payment_date,
        ) {
            (None, None, None) => "—".to_string(),
            (d, a, dt) => format!("{} {} {}", opt(d), opt(a), opt(dt)),
        };
        ctx.fmt.print_kv(
            "Service Information",
            &[
                ("Service", opt(&s.service)),
                ("Last read date", opt(&s.last_read_date)),
                ("Last bill date", opt(&s.last_bill_date)),
                ("Last bill amount", opt(&s.last_bill_amount)),
                ("Due date", opt(&s.due_date)),
                ("Last payment", payment),
            ],
        );
    }
    Ok(())
}

// --- contact --------------------------------------------------------------

pub fn contact(ctx: &Ctx) -> Result<()> {
    let c = tojfl_sdk::Contact::default();
    if ctx.fmt.json {
        ctx.fmt.print_json(&c)?;
    } else {
        ctx.fmt.print_kv(
            "Town of Jupiter Utilities",
            &[
                ("Department", c.department),
                ("Phone", c.phone),
                ("Email", c.email),
                ("Hours", c.hours),
                ("Address", c.address),
                ("Portal", c.portal),
                ("Utilities home", c.utilities_home),
                ("Rates", c.rates_url),
            ],
        );
    }
    Ok(())
}

// --- open -----------------------------------------------------------------

pub fn open(ctx: &Ctx, account: &Option<String>) -> Result<()> {
    let base = ctx
        .cfg
        .base_url
        .clone()
        .unwrap_or_else(|| tojfl_sdk::pages::BASE_URL.to_string());
    let url = portal_login_url(&base);
    let acct = account.clone().or_else(|| ctx.global.account.clone());
    open_in_browser(&url)?;
    match acct {
        Some(a) => println!("Opened {url}: log in and select account {a}."),
        None => println!("Opened {url} in your browser."),
    }
    Ok(())
}

/// The portal login URL for a base URL (trailing slash tolerant).
fn portal_login_url(base: &str) -> String {
    format!("{}{}", base.trim_end_matches('/'), tojfl_sdk::pages::LOGIN)
}

// --- config ---------------------------------------------------------------

pub fn config_cmd(ctx: &Ctx, cmd: &ConfigCmd) -> Result<()> {
    match cmd {
        ConfigCmd::Path => {
            let p = Config::default_path()?;
            println!("{}", p.display());
            Ok(())
        }
        ConfigCmd::Init => {
            let existing = Config::load()?;
            let path = existing.save()?;
            println!("✓ Wrote config to {}", path.display());
            println!("Sign a profile in with `tojfl profiles add <NAME>` and `tojfl auth login --profile <NAME>`.");
            Ok(())
        }
        ConfigCmd::Show => config_show(ctx),
        ConfigCmd::Set { key, value } => config_set(ctx, key, Some(value)),
        ConfigCmd::Unset { key } => config_set(ctx, key, None),
        ConfigCmd::SetPassword => Ok(crate::auth::set_password(ctx.common, ctx.account()?)?),
        ConfigCmd::ClearPassword => Ok(crate::auth::clear_password(ctx.common, ctx.account()?)?),
    }
}

/// The shared settings, and with `--profile` the profile's own. No keychain read.
fn config_show(ctx: &Ctx) -> Result<()> {
    let profile = match &ctx.global.profile.profile {
        Some(_) => Some(ctx.account()?),
        None => None,
    };
    let (username, account) = match profile {
        Some(a) => (
            a.configured_username(),
            a.portal_cfg.default_account.clone(),
        ),
        None => (None, None),
    };
    if ctx.fmt.json {
        // The keys of 0.5, with `username` and `default_account` the profile's (null
        // without --profile), and `profile` beside them.
        let v = serde_json::json!({
            "username": username,
            "default_account": account,
            "base_url": ctx.cfg.base_url,
            "output": ctx.cfg.output,
            "timeout_secs": ctx.cfg.timeout_secs,
            "auto_login": ctx.cfg.auto_login,
            "profile": profile.map(|a| a.name().as_str()),
        });
        ctx.fmt.print_json(&v)?;
    } else {
        let mut pairs = vec![
            ("Base URL", opt(&ctx.cfg.base_url)),
            ("Output", opt(&ctx.cfg.output)),
            ("Timeout (s)", opt(&ctx.cfg.timeout_secs)),
            ("Auto login", opt(&ctx.cfg.auto_login)),
        ];
        if let Some(a) = profile {
            pairs.push(("Profile", a.name().to_string()));
            pairs.push(("Username", opt(&username)));
            pairs.push(("Default account", opt(&account)));
        }
        ctx.fmt.print_kv("Configuration", &pairs);
    }
    Ok(())
}

/// The keys each profile has of its own.
fn is_profile_key(key: &str) -> bool {
    matches!(key, "account" | "default_account" | "username")
}

/// Set (or, with `value: None`, clear) a config key: a shared one in the TOML, a
/// profile's in its settings.
fn config_set(ctx: &Ctx, key: &str, value: Option<&str>) -> Result<()> {
    let verb = if value.is_some() { "Set" } else { "Cleared" };
    if is_profile_key(key) {
        let account = ctx.account()?;
        match key {
            "username" => {
                // An adopted password says whose it is only by the name that changes.
                account.record_owner()?;
                config::set_username(&account.profile, value)?;
            }
            _ => config::set_default_account(&account.profile, value)?,
        }
        println!("✓ {verb} {key} of profile `{}`", account.name());
        return Ok(());
    }
    if ctx.global.profile.profile.is_some() {
        return Err(CliError::Usage(format!(
            "`{key}` is shared by every profile, so it takes no --profile"
        ))
        .into());
    }
    let mut checked = Config::default();
    apply_config_key(&mut checked, key, value)?;
    let mut path = None;
    config::store().update(|_: &mut serde_json::Value| {
        let mut cfg = config::legacy_toml()?;
        apply_config_key(&mut cfg, key, value).map_err(crate::errors::to_cli_error)?;
        path = Some(cfg.save().map_err(crate::errors::cli)?);
        Ok(())
    })?;
    if let Some(path) = path {
        println!("✓ {verb} {key} in {}", path.display());
    }
    Ok(())
}

/// Apply a single shared key/value to a [`Config`] in memory, validating the key and
/// value. Kept pure (no IO) so it's unit-testable. Password is intentionally not
/// settable here — use `config set-password --profile <NAME>`.
fn apply_config_key(cfg: &mut Config, key: &str, value: Option<&str>) -> Result<()> {
    let usage = |m: String| -> anyhow::Error { tojfl_sdk::Error::Invalid(m).into() };
    match key {
        "base_url" => {
            if let Some(url) = value {
                pk_cli_core::transport::require_secure_url(url)?;
            }
            cfg.base_url = value.map(String::from)
        }
        "output" => {
            if let Some(v) = value {
                if !matches!(v, "table" | "json" | "csv") {
                    return Err(usage(format!("output must be table|json|csv, got '{v}'")));
                }
            }
            cfg.output = value.map(String::from);
        }
        "timeout_secs" => {
            cfg.timeout_secs = match value {
                Some(v) => Some(
                    v.parse()
                        .map_err(|_| usage(format!("timeout_secs must be a number, got '{v}'")))?,
                ),
                None => None,
            };
        }
        "auto_login" => {
            cfg.auto_login = match value {
                Some(v) => Some(
                    v.parse()
                        .map_err(|_| usage(format!("auto_login must be true|false, got '{v}'")))?,
                ),
                None => None,
            };
        }
        other => {
            return Err(usage(format!(
                "unknown config key '{other}' (shared: base_url, output, timeout_secs, \
                 auto_login; a profile's, with --profile: account, username)"
            )));
        }
    }
    Ok(())
}

// --- helpers --------------------------------------------------------------

fn open_in_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(url).status();
    #[cfg(target_os = "linux")]
    let status = std::process::Command::new("xdg-open").arg(url).status();
    #[cfg(target_os = "windows")]
    let status = std::process::Command::new("cmd")
        .args(["/C", "start", url])
        .status();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let status: std::io::Result<std::process::ExitStatus> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "unsupported platform",
    ));

    status
        .map(|_| ())
        .with_context(|| format!("opening browser for {url}"))
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 {
        format!("{}", n as i64)
    } else {
        format!("{n:.2}")
    }
}

fn tri_state(b: Option<bool>) -> &'static str {
    match b {
        Some(true) => "enrolled",
        Some(false) => "not enrolled",
        None => "unknown",
    }
}

/// Resolve a `--since`/`--until` pair into comparable dates for history
/// filtering, reporting an unparseable value as a usage error (so it exits with
/// the family's usage-error code rather than a generic failure).
fn date_bounds(
    since: &Option<String>,
    until: &Option<String>,
) -> Result<(Option<tojfl_sdk::date::Ymd>, Option<tojfl_sdk::date::Ymd>)> {
    Ok((date_bound(since, "since")?, date_bound(until, "until")?))
}

fn date_bound(value: &Option<String>, flag: &str) -> Result<Option<tojfl_sdk::date::Ymd>> {
    match value {
        None => Ok(None),
        Some(v) => tojfl_sdk::date::parse(v).map(Some).ok_or_else(|| {
            tojfl_sdk::Error::Invalid(format!(
                "invalid --{flag} date '{v}' (use YYYY-MM-DD, MM/DD/YYYY, or 'Mon DD, YYYY')"
            ))
            .into()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        apply_config_key, derive_pay_numbers, document_of, find_statement, iso_date, pk_money,
        portal_login_url, resolve_doc_path,
    };

    fn bill(date: &str, url: Option<&str>) -> tojfl_sdk::Bill {
        tojfl_sdk::Bill {
            date: date.into(),
            amount: None,
            current_charges: None,
            balance_forward: None,
            due_date: None,
            document_id: None,
            document_url: url.map(String::from),
            extra: Default::default(),
        }
    }

    #[test]
    fn find_statement_matches_iso_id_and_defaults_to_latest() {
        let bills = vec![
            bill("07/18/2026", Some("u2")), // newest downloadable
            bill("06/15/2026", None),       // listed but not downloadable
            bill("05/28/2026", Some("u1")),
        ];
        // By id (the ISO bill date).
        assert_eq!(
            find_statement(&bills, Some("2026-05-28")).unwrap().date,
            "05/28/2026"
        );
        // No id → the most recent *downloadable* statement.
        assert_eq!(find_statement(&bills, None).unwrap().date, "07/18/2026");
        // An unknown id, or a non-downloadable date, is a not-found error.
        assert!(find_statement(&bills, Some("2026-01-01")).is_err());
        assert!(find_statement(&bills, Some("2026-06-15")).is_err());
    }

    #[test]
    fn resolve_doc_path_covers_file_dir_and_default() {
        assert_eq!(resolve_doc_path(None, "2026-03-15"), "bill-2026-03-15.pdf");
        assert_eq!(
            resolve_doc_path(Some("/tmp/x.pdf"), "2026-03-15"),
            "/tmp/x.pdf"
        );
        let dir = std::env::temp_dir();
        let got = resolve_doc_path(Some(dir.to_str().unwrap()), "2026-03-15");
        assert!(got.ends_with("bill-2026-03-15.pdf"), "got {got}");
        assert!(got.contains(dir.to_str().unwrap()), "got {got}");
    }
    use tojfl_sdk::{Account, Config, Money};

    #[test]
    fn pk_money_renders_signed_decimal_strings() {
        let s = |m: Money| pk_money(m).amount;
        assert_eq!(s(Money::ZERO), "0.00");
        assert_eq!(s(Money::from_cents(150)), "1.50");
        assert_eq!(s(Money::from_cents(8421)), "84.21");
        assert_eq!(s(Money::from_cents(5)), "0.05");
        assert_eq!(s(Money::from_cents(-5)), "-0.05");
        assert_eq!(s(Money::from_cents(-8421)), "-84.21");
        assert_eq!(s(Money::from_cents(123400)), "1234.00");
        assert_eq!(pk_money(Money::from_cents(150)).currency, "USD");
    }

    #[test]
    fn iso_date_normalizes_portal_formats() {
        assert_eq!(iso_date("07/18/2026"), "2026-07-18");
        assert_eq!(iso_date("Jul 5, 2026"), "2026-07-05");
        assert_eq!(iso_date("2026-07-18"), "2026-07-18");
        // Unrecognized text passes through verbatim rather than being lost.
        assert_eq!(iso_date("pending"), "pending");
    }

    #[test]
    fn document_of_conforms_to_documents_v1() {
        // A downloadable bill maps to a documents/v1 Document: id = ISO bill
        // date, category "statement", no financial fields. The value also
        // round-trips into the shared pk_cli_documents::Document type.
        let b = tojfl_sdk::Bill {
            date: "03/15/2026".into(),
            amount: Some(tojfl_sdk::Money { cents: 4210 }),
            current_charges: None,
            balance_forward: None,
            due_date: None,
            document_id: Some("doc-1".into()),
            document_url: Some("https://portal/doc-1.pdf".into()),
            extra: Default::default(),
        };
        let v = serde_json::to_value(document_of(&b)).unwrap();
        assert_eq!(v["id"], "2026-03-15");
        assert_eq!(v["date"], "2026-03-15");
        assert_eq!(v["category"], "statement");
        assert!(
            v.get("amount").is_none(),
            "no financial fields on a document"
        );
        let doc: pk_cli_documents::Document = serde_json::from_value(v).unwrap();
        assert_eq!(doc.name, "Town of Jupiter statement 2026-03-15");
    }

    fn acct(cust: &str, num: &str) -> Account {
        Account {
            customer_number: cust.into(),
            account_number: num.into(),
            ..Default::default()
        }
    }

    #[test]
    fn derive_pay_numbers_fills_from_active_account() {
        let s = |x: &str| Some(x.to_string());
        // Both explicit → used as-is; the account isn't needed.
        assert_eq!(
            derive_pay_numbers(&s("0000001"), &s("000002"), None).unwrap(),
            ("0000001".into(), "000002".into())
        );
        // One explicit, one defaulted from the active account.
        let a = acct("7654321", "654321");
        assert_eq!(
            derive_pay_numbers(&s("0000001"), &None, Some(&a)).unwrap(),
            ("0000001".into(), "654321".into())
        );
        // Neither explicit → both from the active account.
        assert_eq!(
            derive_pay_numbers(&None, &None, Some(&a)).unwrap(),
            ("7654321".into(), "654321".into())
        );
        // Nothing to derive from → usage error.
        assert!(derive_pay_numbers(&None, &None, None).is_err());
        assert!(derive_pay_numbers(&None, &None, Some(&acct("", ""))).is_err());
    }

    #[test]
    fn portal_login_url_tolerates_trailing_slash() {
        assert_eq!(
            portal_login_url("https://x.example"),
            "https://x.example/Login.aspx"
        );
        assert_eq!(
            portal_login_url("https://x.example/"),
            "https://x.example/Login.aspx"
        );
    }

    #[test]
    fn apply_config_key_sets_clears_and_validates() {
        let mut cfg = Config::default();

        // A profile's keys are not the TOML's.
        assert!(apply_config_key(&mut cfg, "account", Some("000000")).is_err());
        assert!(apply_config_key(&mut cfg, "username", Some("x")).is_err());
        assert!(apply_config_key(&mut cfg, "base_url", Some("http://portal.invalid")).is_err());
        apply_config_key(&mut cfg, "base_url", Some("https://portal.invalid")).unwrap();

        apply_config_key(&mut cfg, "output", Some("csv")).unwrap();
        assert_eq!(cfg.output.as_deref(), Some("csv"));
        assert!(apply_config_key(&mut cfg, "output", Some("xml")).is_err());

        apply_config_key(&mut cfg, "timeout_secs", Some("45")).unwrap();
        assert_eq!(cfg.timeout_secs, Some(45));
        assert!(apply_config_key(&mut cfg, "timeout_secs", Some("soon")).is_err());

        apply_config_key(&mut cfg, "auto_login", Some("false")).unwrap();
        assert_eq!(cfg.auto_login, Some(false));
        assert!(apply_config_key(&mut cfg, "auto_login", Some("maybe")).is_err());

        // Unknown key is a usage error.
        assert!(apply_config_key(&mut cfg, "password", Some("x")).is_err());
        assert!(apply_config_key(&mut cfg, "nope", Some("x")).is_err());
    }
}
