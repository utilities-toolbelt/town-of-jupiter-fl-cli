# tojfl — internals

Command-line client for the Town of Jupiter, FL utility billing portal. This
file orients contributors (and coding agents) to the architecture and the
non-obvious constraints.

## Workspace layout

Two-layer design (SDK + CLI), mirroring the pattern used across these tools:

- **`crates/tojfl-sdk`** — the reusable client. Auth, HTTP, DNN/WebForms
  handling, HTML scraping, models, the TOML config. It reads no credential and
  stores no session: a `Portal` takes the cookies its caller kept, and a `Renew`
  that signs in again when they have ended.
- **`crates/tojfl-cli`** — clap-derive CLI that produces the **`tojfl`** binary.
  Owns argument parsing, profiles, the stored passwords and sessions, and
  table/JSON rendering; contains no portal logic. `src/signin.rs` is the one place
  that sends a password; `src/credentials.rs` is where each profile's password,
  record and session are kept; `src/environment.rs` is the Claude Desktop
  extension's record. `src/mcp.rs` serves `tojfl mcp`: `pk_cli_utility::mcp`'s shared
  tools over a `Reads` seam, fixtures in `src/mcp/tests.rs`. An answer the portal did
  not give is an upstream error. `packaging/mcpb/manifest.json`
  is the Claude Desktop extension; `tests/packaging.rs` holds it to the binary.

## What the portal is

- **Harris eCARE** utility billing on **DotNetNuke (DNN)** — ASP.NET WebForms.
- Every page is one big `<form>` that round-trips hidden fields
  (`__VIEWSTATE`, `__VIEWSTATEGENERATOR`, `__EVENTVALIDATION`, `__dnnVariable`).
  To submit anything you GET the page, scrape those fields, then POST them back
  plus your inputs and an `__EVENTTARGET`/`__EVENTARGUMENT` naming the "clicked"
  control. See `dnn.rs`.
- DNN control names carry volatile prefixes (`dnn$ctr1216$Login$Login_DNN$…`).
  We never hard-code them — we match on the stable suffix (`txtUsername`,
  `txtCust`, `GoButton`, `cmdLogin`). See `dnn::find_input_name_ending_with`.

## Endpoints (`pages.rs`)

Public: `Home`, `Login`, `ContactUs`, `Register`, `ForgotUsername`,
`SecurePasswordRecovery`, `OnlinePayment`.
Authenticated (redirect to `Login` until a session cookie exists):
`BillingHistory`, `UsageHistory`, `TransactionHistory`, `UserProfile`.

## Two hard constraints

1. **TLS must be native-tls, not rustls.** The server offers only CBC-mode
   TLS 1.2 ciphers (e.g. `ECDHE-RSA-AES256-SHA384`), no GCM, no TLS 1.3. rustls
   only does AEAD ciphers and cannot handshake. This is pinned in the root
   `Cargo.toml` with a comment; don't "modernize" it back to rustls.
2. **Manual redirect following.** `client.rs` sets `redirect::Policy::none()`
   and follows 3xx by hand so it can observe every `Set-Cookie` — that's how DNN
   delivers the forms-auth cookie during login, and we must capture it to
   persist the session. Letting reqwest auto-follow would hide those headers.

## Flows

- `auth.rs` — GET `Login.aspx`, fill username/password, post back once
  (`Client::post_login`, never retried) with the login button as `__EVENTTARGET`.
  The button is a DNN LinkButton, so the target is the `$`-delimited UniqueID
  from its `__doPostBack` call (`find_postback_target`), NOT the element id. Any
  page but the login form is a session, unless `verify()` then finds a protected
  page sent back to the login form (`Failed::Unknown`; a failure of that read
  itself keeps the session and records nothing); the form again is a refusal, `Failed::Locked`
  when its message has one of the words lock, locks, locked, locking or lockout on its own
  (not "blocked", "unlocked" or "clock"), `Failed::NeedsPerson` for an expired password. No
  page after the post, or a 500 or another 5xx but 502-504 on it, is
  `Failed::Unknown`; no connection, or 400, 403, 404, 429 or 502-504 on the post,
  is `Failed::NotSent`. `verify()` re-checks by fetching a protected page.
- `scrape.rs` — `extract_tables()` reads every table (dropping DNN menu/script
  tables); parsers select the eCARE **GridView** by id (`is_data_grid`), then map
  columns by **header keyword matching**, stashing unrecognized columns in each
  model's `extra`. DNN renders menus as nested tables, so id-based grid selection
  is essential — "biggest table" grabs the nav menu.
- `usage.rs` — `UsageHistory.aspx` is form-first; submits the service dropdown
  via its ImageButton (posted as `name.x`/`name.y`), then scrapes the grid.
- `accounts.rs` — lists linked accounts and switches between them. Selecting an
  account posts back `Select$<rowIndex>` to the ListAccounts GridView, activating
  it for the session. `Portal::ready()` runs this before account-scoped reads
  when `--account`/`default_account` is set (`account list` itself is not scoped).
- `payment.rs` — public one-time-payment lookup. Validates digits, posts
  customer+account, reads the amount due and the hosted-page URL. Intentionally
  stops before card entry (that's on the processor's page). Two non-obvious
  constraints: (1) `OnlinePayment.aspx` 302s an **authenticated** session to
  "Access Denied", so the lookup runs on a fresh **guest client**
  (`Portal::guest_client`) with no session cookies; (2) the `GoButton` is a DNN
  **ImageButton**, posted as `name.x`/`name.y` (a plain `name=value` no-ops the
  postback).

## Credentials & state (never in the repo)

- Profiles: `~/.config/tojfl/config.json` (`src/config.rs`). The shared TOML
  (`config.toml` under `directories::ProjectDirs("us","piekstra","tojfl")`, or
  `./tojfl.toml`, or `--config`) holds the base URL, timeout, output and
  `auto_login`. The adopted profile reads its username and default account from
  the TOML at the OS path, where releases before 0.6.0 keep them.
- Passwords, records and sessions: `src/credentials.rs` (see SECURITY.md). The
  adopted password stays in the keychain item `tojfl` / `portal-password`.
- No variable chooses an account or supplies a password to a command; the
  extension's `$TOJFL_USERNAME` / `$TOJFL_PASSWORD` are read by `tojfl mcp` alone,
  while no profile exists.

## Testing

Unit tests are inline (`#[cfg(test)] mod tests`) and run on representative HTML
fixtures — no network. `Money`, DNN field extraction, each table parser, and the
payment helpers are covered. Public flows are additionally exercised against the
live site by hand (`tojfl contact`, `tojfl pay quote …`).
`crates/tojfl-cli/tests/cli_surface.rs` runs the built binary on commands that
touch neither the network nor the keychain, with an empty home and working
directory. `crates/tojfl-cli/tests/sign_in.rs` (feature `test-keys`) runs it
against a portal of its own on 127.0.0.1 with the keychain in files, and counts
the passwords that arrive.

**Never commit real PII — including in tests or fixtures.** The CLI necessarily
handles real account numbers, names, addresses, and portal responses *at
runtime*; that data must never be copied into the repo. Fixtures and test
assertions use only obviously-synthetic placeholders (e.g. account `001234`,
`100 MAPLE AVE`). When you have a real value in front of you (a live `--json`
dump), scrub it to a placeholder before it goes anywhere near a commit.

## Self-update & releases

`crates/tojfl-cli/src/selfupdate.rs` (`tojfl self-update`) uses the `self_update`
crate's GitHub backend to pull the platform binary from this repo's Releases and
swap it in place. It matches assets by Rust target triple, so the release
workflow (`.github/workflows/release.yml`, triggered by a `v*` tag) must name
assets `tojfl-<tag>-<target>.tar.gz`. `self_update` uses native-tls (same as the
portal client). `version.txt` mirrors the Cargo version for family-consistency.

## Commands

```bash
make verify   # fmt-check, clippy, tests with `test-keys`, smoke
```
