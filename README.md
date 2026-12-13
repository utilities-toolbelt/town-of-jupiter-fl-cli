# tojfl

A command-line client for the **Town of Jupiter, FL** utility billing portal
([utilitybill.jupiter.fl.us](https://utilitybill.jupiter.fl.us)).

View your account summary and balance, review billing and usage history, list
ledger transactions, look at your profile, and drive the one-time payment
lookup — all from the terminal, with `--json` on every command for scripting.

```console
$ tojfl --profile home balance
Balance due: $84.21

$ tojfl --profile home usage compare --json | jq '.[0]'
{ "period": "Jun 2026", "quantity": 3120, "change": 240, "percent": 8.3 }
```

> **Not affiliated with the Town of Jupiter.** This is an independent, personal
> tool that automates the same web pages a browser would load. There is no
> public API; it authenticates and scrapes the portal on your behalf. Use it
> with your own account and at your own discretion.

Conforms to the [piekstra-cli spec v1](https://github.com/piekstra/cli-common)
including the **`utility/v1` domain profile**: `summary`/`balance --json` emit
the canonical `utility-summary/v1` DTO, and `bills`/`usage`/`transactions`
lists emit schema-tagged `Paged` envelopes (records under `items`, `Money` as
string-decimal dollars, ISO dates) — so drivers like
[utiman](https://github.com/piekstra/utiman) need no per-provider field
configuration. The full provider-shaped payload stays available via
`snapshot --json`.

## Why this exists

The portal is a [Harris **eCARE**](https://www.harriscomputer.com/) utility
billing application hosted on **DotNetNuke (DNN)** — an ASP.NET WebForms stack.
There's no API, so everything here is built on:

- **DNN forms authentication** — a `__VIEWSTATE`/`__EVENTVALIDATION` postback to
  `Login.aspx`, with the resulting session cookie kept for the profile.
- **eCARE page scraping** — the billing, usage, transaction, and profile pages
  render HTML tables, which this tool parses into typed records.

## Install

Requires a Rust toolchain (1.89+).

```bash
git clone https://github.com/utilities-toolbelt/town-of-jupiter-fl-cli
cd town-of-jupiter-fl-cli
cargo install --path crates/tojfl-cli   # installs the `tojfl` binary
# or just: cargo build --release  ->  ./target/release/tojfl
```

### A note on TLS

This project links **native-tls** (your OS's TLS stack) rather than rustls.
That's not a style choice: the portal server only offers CBC-mode TLS 1.2
cipher suites (e.g. `ECDHE-RSA-AES256-SHA384`) with no AEAD/GCM suites and no
TLS 1.3. rustls implements only AEAD ciphers and cannot complete the handshake;
native-tls (SecureTransport on macOS, SChannel on Windows, OpenSSL on Linux)
still supports CBC and connects fine. On Linux you'll need OpenSSL dev headers.

## Getting started

1. Register on the portal itself first — you need a **7-digit customer number**
   and **6-digit account number** from your paper bill.
2. Each portal login is a **profile**. Every command that reads an account names
   one with `--profile <NAME>`; no variable or setting picks one. Add one and sign
   it in once; the session is kept, so later commands are instant:

```bash
tojfl profiles add home
tojfl auth login --profile home --username <USERNAME>   # prompts for the password
tojfl auth status --profile home
tojfl account show --profile home
```

The password goes to the OS keychain, encrypted under a key kept there (macOS
Keychain / Windows Credential Manager / Secret Service); the username and the
default account go to `~/.config/tojfl/config.json`. Nothing sensitive is written
into this repository — see [Privacy & security](#privacy--security).

**Upgrading from 0.5.x:** run `tojfl profiles adopt <NAME>` once. The password
stays in its keychain item and the username in `config.toml`, where 0.5.x finds
them. Then run `tojfl auth key --profile <NAME>` at the screen and answer each
keychain dialog with Always Allow, so that no run nobody watches meets one. A
`password` in `config.toml` or `$TOJFL_PASSWORD` is no longer read: store it with
`tojfl auth login --profile <NAME>`. The [CHANGELOG](CHANGELOG.md) has the way back.

**Sessions renew themselves**: the portal expires its login cookie after a short
idle period, so when a command finds the profile's session stale, tojfl signs in
again with the stored password, once in the run, and continues. Two commands that
find it stale at once send the password once. After `tojfl auth logout --profile
<NAME>` no command signs the profile in by itself until `auth login`. Set
`auto_login = false` in the config to require an explicit login after each expiry.

**A password the portal did not take is not sent again.** Each try is kept beside
the password. After the portal refuses it, says the account is locked, or asks for
a new password, every later command and tool call stops before it sends anything
(exit 3, with `password_refused`, `account_locked` or `password_needs_person` as the
JSON error's `reason`), since each failed sign-in counts toward the account's lock.
A try that got no answer, or a 500 to the post, allows one more after 15 minutes. Then:

```bash
tojfl auth status --profile home                    # shows password_block
tojfl auth login --overwrite --profile home         # another password
tojfl auth retry --profile home                     # the same one, once more (asks first)
```

Requests also **retry transient failures** — connection resets, timeouts, and
429/502/503/504 responses — with a short exponential backoff (the portal is an
old, occasionally-flaky server), so a blip doesn't fail a scripted run. The
sign-in itself is posted once, never retried.

Without a terminal, give the password on stdin: `op read … | tojfl auth login
--profile home --password-stdin`. A keychain read without a terminal ends after 60
seconds with exit 3 (`key_not_read`): answer the dialog, or run `tojfl auth key
--profile <NAME>` at the screen; do not run the command again at once, since each
run raises another dialog. `TOJFL_KEYCHAIN_WAIT` sets another wait in seconds.

## Commands

| Command | What it does |
| --- | --- |
| `tojfl profiles list\|add\|rename\|remove\|adopt\|leftovers` | The profiles, one for each portal login |
| `tojfl auth login --profile <NAME> [--username U] [--password-stdin] [--overwrite]` | Sign in, storing the password, and keep the session |
| `tojfl auth logout --profile <NAME> [--forget]` | Sign out until `auth login` (`--forget` also removes the password and connector token) |
| `tojfl auth status --profile <NAME>` | The sign-in: a valid session, a stored password, a `password_block` |
| `tojfl auth retry --profile <NAME> [--force]` | Send the stored password once more after a try that did not sign in |
| `tojfl auth key --profile <NAME>` | Read every keychain item the profile needs, at the screen |
| `tojfl auth reset [--force]` | For a lost vault key: remove the vault, its key and the password from before profiles |
| `tojfl summary --profile <NAME>` | At-a-glance overview: balance, due, last read/bill/payment, paperless + autopay |
| `tojfl snapshot [--all-accounts] --profile <NAME>` | One-call dashboard payload: account name + service address, balance (plus pending payments / effective balance), due/past-due, last payment, usage stats, ledger totals (best with `--json`; `--all-accounts` returns one per linked account) |
| `tojfl account show --profile <NAME>` | Account summary: account #, **name, service address**, balance, due date (for the active account) |
| `tojfl account list --profile <NAME>` | All accounts linked to your login (#, name, service address, balances) |
| `tojfl balance --profile <NAME>` | Just the current balance due |
| `tojfl bills list [--limit N] [--since/--until DATE] --profile <NAME>` | Billing history: current charges, bill total, balance forward per statement; a `PDF` column shows which are downloadable |
| `tojfl bills latest --profile <NAME>` | Most recent statement |
| `tojfl bills get <N> [-o FILE] --profile <NAME>` | Download a statement PDF (1 = most recent; `-o -` writes to stdout) |
| `tojfl usage list [--limit N] [--since/--until DATE] --profile <NAME>` | Metered water usage per period |
| `tojfl usage compare [--against street\|region\|city] --profile <NAME>` | Consumption change period-over-period, or vs. a street/region/city average |
| `tojfl usage stats [--since/--until DATE] --profile <NAME>` | Summary over usage history: periods, total, average, min/max period |
| `tojfl meters [--limit N] [--since/--until DATE] --profile <NAME>` | Meter reading history: date, meter #, previous/current read, days, type, usage |
| `tojfl transactions list [--limit N] [--since/--until DATE] --profile <NAME>` | Ledger: charges, payments, adjustments |
| `tojfl transactions summary [--since/--until DATE] --profile <NAME>` | Totals: charges, payments/credits, and net over the ledger |
| `tojfl profile show --profile <NAME>` | Account holder profile |
| `tojfl ebill status --profile <NAME>` | Paperless / autopay enrollment status |
| `tojfl pay quote -c CUST -a ACCT` | Amount due for an account (no profile, no login); with `--profile <NAME>`, omit `-c/-a` to use its account |
| `tojfl pay open -c CUST -a ACCT [--open]` | Print/open the hosted payment page URL (with `--profile <NAME>`, omit `-c/-a` for its account) |
| `tojfl service --profile <NAME>` | Service snapshot: last read date, last bill, last payment |
| `tojfl contact` | Utility contact & service info (offline) |
| `tojfl open [ACCT]` | Open the utility portal in your browser (log in there) |
| `tojfl config path\|init\|show\|set\|unset` | Shared settings (`base_url`, `output`, `timeout_secs`, `auto_login`); a profile's with `--profile <NAME>` (`config set account 000000 --profile home`, `username`) |
| `tojfl config set-password\|clear-password --profile <NAME>` | Store the profile's password without sending it, or remove it |
| `tojfl self-update [--check] [-y]` | Update the binary in place from the latest GitHub release |
| `tojfl mcp --profile <NAME> [--http --port N] [--new-token]` | Serve read-only tools to Claude over MCP (see [Use with Claude](#use-with-claude)) |

Add `--json` to any command for machine-readable output, or `--csv` for a
spreadsheet-friendly sheet (row commands and single-record views alike); `-v`
adds diagnostics. The default mode can also be set with `output = "json"` /
`"csv"` in the config file.

The history commands (`bills list`, `usage list`, `meters`, `transactions list`)
accept `--since` / `--until` to bound the results by date — both inclusive, both
optional, and applied before `--limit`. Dates accept `YYYY-MM-DD`, `MM/DD/YYYY`,
or `Mon DD, YYYY`:

```bash
tojfl transactions list --profile home --since 2026-06-01        # this quarter's ledger
tojfl bills list --profile home --since 2026-01-01 --until 2026-06-30 --csv > h1-bills.csv
```

### Multiple accounts

If several utility accounts are linked to your login, `tojfl account list --profile <NAME>` shows
them all. Target a specific one with the global `--account <ACCOUNT#>` flag —
it activates that account for the session before the command runs, so
`account show`, `bills`, `usage`, `meters`, `transactions`, and `ebill status`
all report that account:

```bash
tojfl account list --profile home
tojfl --profile home --account 000000 bills list      # statements for account 000000
tojfl --profile home --account 000000 usage list
```

Run `tojfl config set account <ACCOUNT#> --profile home` to avoid repeating `--account`.

### Paying a bill

`tojfl pay` automates the portal's public one-time-payment lookup: it validates
your customer/account pair and reads back the amount due, then points you at the
**hosted payment page** where card entry happens.

```bash
tojfl pay quote --profile home              # the profile's account (name/address shown)
tojfl pay open --open --profile home        # open the secure payment page for it
tojfl pay quote -c 0000000 -a 000000        # or an explicit account (no profile, no login)
```

With `--profile`, omit `-c/-a` and the customer/account come from the profile's
**active** account (honoring `--account`); the quote also shows the account **name**
(`account_name` in `--json`) and, in the default table view, the **service
address**, so you can confirm you're paying the right premise.

This tool **never handles card data.** It stops at the hosted processor page,
by design — see below.

## Use with Claude

`tojfl mcp` serves four read-only tools to Claude over MCP: `jupiter_balance`,
`jupiter_bills`, `jupiter_payments` and `jupiter_usage`. Nothing can make a payment or
change your account. Payments come from the portal's ledger and may be marked pending.
A statement's paid state is not reported. The server reads its shared settings from the
OS config path or `--config`, never from a `./tojfl.toml`.

The server reads as the profile of `--profile`, also after a rename: its stored session,
and its stored password when that has ended, with the same record as the commands, so a
password the portal refused is not sent again, also after a restart.

On a login with several accounts, a call that names none reads the default, or else the
first one linked. Set the profile's account (`tojfl config set account <ACCOUNT#>
--profile <NAME>`) on such a login: without it, commands with no `--account` read
whichever account the session they share with the server is on, and a tool call can
leave that moved ([`SECURITY.md`](SECURITY.md)).

**Claude Code.** After `tojfl auth login --profile <NAME>`:

```sh
claude mcp add jupiter -- tojfl mcp --profile <NAME>
```

Or install the `town-of-jupiter-fl-cli` plugin from
[claude-plugins](https://github.com/piekstra/claude-plugins), which runs the same
command.

**Claude Desktop.** Download `tojfl-<version>.mcpb` from the
[latest release](https://github.com/utilities-toolbelt/town-of-jupiter-fl-cli/releases/latest)
and open it. Its **tojfl profile** field takes the name of a profile of the `tojfl` on
this computer; the extension then reads that profile's stored password and passes the
name as `--profile`. Left empty, it uses the portal username and password you give it,
kept in Claude Desktop's secure store and passed to the bundled `tojfl` as
`$TOJFL_USERNAME` and `$TOJFL_PASSWORD` — but only while no tojfl profile exists on the
computer. What came of their last try is kept in the vault, so a refused password is not
sent again after a restart either: `tojfl auth status` and `tojfl auth retry` without
`--profile` show and clear it. Once a profile exists, put its name in the field.

Any other MCP client that launches a local server can run `tojfl mcp`.

**Claude on the web and mobile.** claude.ai reaches tools through a remote connector,
and your portal password stays on your computer, so `tojfl` serves the same tools from
your computer to a connector you deploy into your own Cloudflare account:

```console
$ tojfl mcp --new-token                            # once: a bearer token, saved in the keychain and printed for the Worker
$ tojfl mcp --http --port 8735 --profile <NAME>    # serve on 127.0.0.1 only
```

The connector, [cli-common's `connector/`](https://github.com/piekstra/cli-common/tree/main/connector#tools-from-your-computer-home-modules),
reaches that port through a Cloudflare Tunnel in your account; its README walks through
the tunnel, the VPC service, a launchd agent that keeps the server running, and the
`HOME_JUPITER_TOKEN` secret, with the threat model. `--http` binds 127.0.0.1 only,
refuses to start without the token, refuses any request whose `Host` is not loopback or
that carries an `Origin`, and serves the read-only tools only. The password never leaves
your computer, but tool results do: your balance, statements, payments, usage and
service address pass through Cloudflare and reach Claude ([`SECURITY.md`](SECURITY.md)).
While the computer sleeps, the tools answer that it is offline.

After `tojfl self-update`, restart the server: a running one keeps the old code, and its
launchd agent restarts it only when it exits. Its start line names the version.

```console
$ launchctl kickstart -k gui/$(id -u)/com.piekstra.tojfl-mcp-http
```

`self-update` does not reach a Claude Desktop extension, which runs its own copy.
Install the new release's `.mcpb` too.

## Exit codes

Commands follow the shared CLI-family exit-code contract, so scripts and
dashboards can branch on failure kind:

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `1` | Unexpected/other error (incl. keychain access) |
| `2` | Usage error (bad flags/arguments/input; no, an unknown or a malformed `--profile`) |
| `3` | Authentication required or session invalid/expired; a stored password not sent again; a keychain read not answered |
| `4` | Not found (unknown account, no statement at that position) |
| `5` | Upstream/portal error (network, TLS, unparseable page; the config lock held for 10 s) |
| `6` | Confirmation required |

With `--json`, failures also print a machine-readable error object to stdout.

## Updating

```bash
tojfl self-update --check   # is a newer release available?
tojfl self-update           # download it and replace the binary in place
```

`self-update` pulls the build for your platform from this repo's GitHub
Releases. New releases are produced by pushing a version tag (`git tag v0.2.0 &&
git push origin v0.2.0`), which triggers the release workflow. If you installed
via a package manager, use that manager's upgrade instead.

## Privacy & security

`tojfl mcp` sends what its tools return to Claude: see [`SECURITY.md`](SECURITY.md).

This is a public repository, and it is built to keep your data out of it:

- **No credentials in code or config.** Each profile's password is in the OS
  keychain, or in a vault encrypted under a key kept there; no variable or config
  key supplies one to a command. What is kept where is in [`SECURITY.md`](SECURITY.md).
- **No account data committed.** Each profile's session cookies are in that vault,
  never in the repo. The example config uses placeholder digits.
- **No card handling.** The payment commands hand off to the portal's hosted
  page; this tool does not see, store, or transmit card details.
- `.gitignore` additionally blocks `tojfl.toml`, `session.json`, `*.cookies`,
  `.env`, and saved HTML, as defense in depth.

## Scope & honesty about coverage

Because this scrapes a login-gated portal, the flows are validated to different
degrees:

- **Validated end-to-end against a real logged-in account:** login (the DNN
  forms-auth postback), **account summary** (balance, due date, account
  number), **billing history** (incl. downloading a statement PDF via the grid's
  eBill link), **transaction history**, **usage** (service-selection form →
  consumption grid; plus `--against` street/region/city comparison), **meter
  reads** (`MeterReadingHistory.aspx` service-selection form → reads grid: 4
  reads returned with previous/current read, days, type, and consumption),
  **multi-account** (`account list` + `--account` switching), and **`ebill
  status`**
  (paperless + autopay enrollment, incl. the autopay plan/draw). These read the
  eCARE ASP.NET GridViews directly; unrecognized columns are preserved in an
  `extra` map so nothing is dropped.
- **Fully exercised against the live site (public paths):** the login-form
  contract and the one-time-payment lookup (`OnlinePayment.aspx`).
- **`profile`** reads the DNN ManageUsers page (`ChangeProfile.aspx`) and returns
  the account holder's name, username, and email. The parser deliberately
  extracts only those known profile properties — it never surfaces the password
  or security-question fields on that page.

If a page's markup drifts, the parser degrades gracefully rather than crashing.

## Development

```bash
cargo build --workspace
make verify    # fmt, clippy, tests (with the feature `test-keys`), smoke
```

Architecture and internals: [`CLAUDE.md`](CLAUDE.md) and
[`docs/portal.md`](docs/portal.md).

## License

Copyright (C) 2026 piekstra. Licensed under the GNU Affero General Public
License, version 3 only (AGPL-3.0-only); see [LICENSE](LICENSE). Releases up to
and including v0.5.2 were published under MIT.
