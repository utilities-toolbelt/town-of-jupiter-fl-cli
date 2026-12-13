//! `tojfl` — command-line client for the Town of Jupiter, FL utility portal.

mod auth;
mod cli;
mod commands;
mod config;
mod credentials;
mod environment;
mod errors;
mod mcp;
mod output;
mod profiles;
mod selfupdate;
mod signin;

use clap::Parser;
use cli::{AuthCmd, Cli, Command};
use commands::Ctx;
use output::Format;
use pk_cli_core::CliError;
use std::path::Path;
use std::process::ExitCode;
use tojfl_sdk::Config;

/// The binary, its vault and its keychain service (`piekstra.tojfl`).
pub const BIN: &str = "tojfl";

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json_mode = cli.global.common.json;
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let e = errors::to_cli_error(err);
            ExitCode::from(pk_cli_core::output::fail(&e, json_mode) as u8)
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    let global = &cli.global;
    // The server reads the config per call, and none to list its tools.
    if let Command::Mcp(args) = &cli.command {
        return Ok(pk_cli_mcp::run(args, mcp::tools(global)?)?);
    }

    // The shared settings: an explicit path, else default discovery, and `--base-url`.
    let mut cfg = match &global.config {
        Some(path) => Config::load_from(Path::new(path))?,
        None => Config::load()?,
    };
    if let Some(b) = &global.base_url {
        cfg.base_url = Some(b.clone());
    }
    let offline = matches!(
        &cli.command,
        Command::Profiles(_)
            | Command::Info
            | Command::Completions { .. }
            | Command::Contact
            | Command::Config(_)
            | Command::Auth(AuthCmd::Reset(_) | AuthCmd::Key(_))
    );
    if !offline {
        credentials::test_portal_only(cfg.base_url.as_deref())?;
    }

    // Resolve the output mode. Explicit flags win over the config `output`
    // setting; `--json` / `--csv` are mutually exclusive at the flag layer.
    let (json, csv) = if global.csv {
        (false, true)
    } else if global.common.json {
        (true, false)
    } else {
        match cfg.output.as_deref() {
            Some("csv") => (false, true),
            Some("json") => (true, false),
            _ => (false, false),
        }
    };

    let ctx = Ctx::new(Format::new(json, csv), cfg, global);
    let common = &global.common;
    let no_profile = global
        .profile
        .profile
        .as_deref()
        .is_none_or(|p| p.trim().is_empty());

    match &cli.command {
        Command::Auth(AuthCmd::Reset(args)) => {
            let store = credentials::Store::open()?;
            let profiles = || Ok(config::Config::load()?.profiles);
            let items = || store.delete_items(&config::Config::load()?.profiles);
            pk_cli_auth::reset::Reset::new(BIN, "Town of Jupiter", &store.vault, &store.lock)
                .profiles(&profiles)
                .also(
                    "the keychain item of the password from before profiles: store it again \
                     with `tojfl auth login --overwrite --profile <NAME>`",
                    &items,
                )
                .run(args, common)?;
            Ok(())
        }
        // The Claude Desktop extension's record, while no profile exists.
        Command::Auth(cmd @ (AuthCmd::Status | AuthCmd::Retry(_)))
            if no_profile && config::Config::load()?.profiles.is_empty() =>
        {
            let retry = match cmd {
                AuthCmd::Retry(args) => Some(args),
                _ => None,
            };
            match auth::environment(common, retry)? {
                Some(()) => Ok(()),
                None => auth_cmd(&ctx, cmd),
            }
        }
        Command::Auth(c) => auth_cmd(&ctx, c),
        Command::Profiles(cmd) => Ok(pk_cli_config::profile::command::run(
            cmd,
            &profiles::Host {
                store: &credentials::Store::open()?,
            },
            common,
        )?),
        Command::Account(c) => commands::account(&ctx, c),
        Command::Balance => commands::balance(&ctx),
        Command::Bills(c) => commands::bills(&ctx, c),
        Command::Documents(c) => commands::documents(&ctx, c),
        Command::Usage(c) => commands::usage(&ctx, c),
        Command::Meters {
            limit,
            since,
            until,
        } => commands::meters(&ctx, *limit, since, until),
        Command::Transactions(c) => commands::transactions(&ctx, c),
        Command::Pay(c) => commands::pay(&ctx, c),
        Command::Profile(c) => commands::profile(&ctx, c),
        Command::Ebill(c) => commands::ebill(&ctx, c),
        Command::Summary => commands::summary(&ctx),
        Command::Snapshot { all_accounts } => commands::snapshot(&ctx, *all_accounts),
        Command::Service => commands::service(&ctx),
        Command::Contact => commands::contact(&ctx),
        Command::Open { account } => commands::open(&ctx, account),
        Command::Config(c) => commands::config_cmd(&ctx, c),
        Command::SelfUpdate(a) => selfupdate::run(a, common.json, common.quiet),
        Command::Completions { shell } => {
            use clap::CommandFactory;
            clap_complete::generate(*shell, &mut Cli::command(), BIN, &mut std::io::stdout());
            Ok(())
        }
        Command::Info => commands::info(&ctx),
        Command::Mcp(_) => unreachable!("handled above"),
    }
}

/// `auth …` for the profile of `--profile`.
fn auth_cmd(ctx: &Ctx, cmd: &AuthCmd) -> anyhow::Result<()> {
    let common = ctx.common;
    let account = ctx.account()?;
    let done: Result<(), CliError> = match cmd {
        AuthCmd::Login(args) => auth::login(common, args, account),
        AuthCmd::Logout { forget } => auth::logout(common, *forget, account),
        AuthCmd::Status => auth::status(common, account),
        AuthCmd::Retry(args) => auth::retry(common, args, account),
        AuthCmd::Key(args) => {
            let keys = account.store.check_keys(&account.profile, args)?;
            match keys.emit(common.json) {
                0 => Ok(()),
                // The document is out; an error returned would print another.
                code => std::process::exit(code),
            }
        }
        AuthCmd::Reset(_) => unreachable!("needs no profile"),
    };
    Ok(done?)
}
