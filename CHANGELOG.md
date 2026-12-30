# Changelog

## v0.6.2 — unreleased

- Built on cli-common v0.60.0: `self-update` re-signs with the Apple Development identity when
  the keychain has one, else `pk-cli-codesign`, and keeps the code identifier `tojfl`. It used to
  put every update back on `pk-cli-codesign`, so each update raised the keychain dialog again.

## v0.6.1 — 2026-12-14

- The portal's message on the login form counts as a lock only for one of the words lock, locks,
  locked, locking or lockout on its own. "Blocked", "unlocked" or "clock" in it was read as a lock, and the remedy said to unlock
  the account; it is a refusal now. Both stop later sends, so no extra password went out.

## v0.6.0 — 2026-12-13

Every command that reads an account names a profile with `--profile <NAME>`, and a stored
password the portal refused is not sent again until a person acts. Up to now every command,
and every tool call, sent it again when the session had ended, which can lock the account.

### Breaking

- **`--profile <NAME>` is required** on every command that touches an account or its
  password: `summary`, `snapshot`, `account`, `balance`, `bills`, `documents`, `usage`,
  `meters`, `transactions`, `profile`, `ebill`, `service`, `pay` without both `-c` and `-a`,
  `auth login|logout|status|retry|key`, `config set|unset username|account`, `config
  set-password|clear-password`, and the tool calls of `tojfl mcp`. Without it a command
  stops with exit 2 (`profile_required`) and lists the profiles. No variable or setting
  picks one. Profile-free: `--help`, `--version`, `info`, `profiles …`, `contact`, `open`,
  `pay quote|open -c <CUST> -a <ACCT>`, `config path|init|show`, `config set|unset` of
  `base_url`, `output`, `timeout_secs`, `auto_login`, `auth reset`, `self-update`,
  `completions`, `mcp --list-tools`.
- **Adopt the existing sign-in once:** `tojfl profiles adopt <NAME>`, then `tojfl auth key
  --profile <NAME>` at the screen and answer each keychain dialog with Always Allow. The
  password stays in its keychain item (`tojfl` / `portal-password`), and the username and
  default account stay in `config.toml`, where the release before finds them.
- `$TOJFL_USERNAME`, `$TOJFL_PASSWORD` and a `password` in `config.toml` are no longer read
  by the commands. Store a password from the TOML with `tojfl auth login --profile <NAME>`
  and delete it from the file; `profiles adopt` names it. The global `--username` is gone:
  `auth login --username <USERNAME>` gives a profile that has none its username.
- `auth login` always stores the password it is given, and refuses to replace a stored one
  without `--overwrite`; `--save` is accepted and changes nothing. Without a password given
  it tries the stored one, unless that one's last try did not sign in.
- The portal session is kept per profile in the vault (`piekstra.tojfl`). The
  `session.json` of earlier releases is neither read nor written, so the first command
  after adopting signs in once.
- `tojfl mcp` with `--profile` reads as that profile. Without, and only while no profile
  exists, it uses the Claude Desktop extension's `$TOJFL_USERNAME` and `$TOJFL_PASSWORD`;
  with profiles and no `--profile` each call is exit 2. `config set account` and
  `default_account` of the TOML apply to the adopted profile; other profiles keep their own.
- `auth logout` signs the profile out until `auth login`: no command signs it in again by
  itself. `--forget` also removes its password and the connector token. Its `--json` keeps
  `status`, `forgot_password` and `connector_token_removed`, and adds `profile` and `removed`.
- `config show --json` keeps `username` and `default_account`, now the profile's: with
  `--profile` its values, without it `null`. The TOML's `password` is no longer shown. It adds
  `profile`.
- `auth login --json` drops `session_saved_to` (the session is in the vault, not a file),
  keeps `status`, `username` and `credentials_saved` (always `true`), and adds `profile`.

### Added

- `profiles list|add|rename|remove|adopt|leftovers`, `auth retry`, `auth key`, `auth
  reset`.
- What came of each try of a stored password is kept beside it. A refused password
  (`password_refused`), a locked account (`account_locked`) or a password that must be
  changed at the portal (`password_needs_person`) stops every later command and tool call
  before it sends anything. A try with no answer (`password_outcome_unknown`) allows one
  more after 15 minutes, then none. `auth status` shows the record as `password_block`;
  `auth retry` sends the password once more after asking; `auth login --overwrite` stores
  another. The login form is posted once per try, never retried. A 500 (or another 5xx but
  502, 503, 504) to the post is an unknown outcome, since the portal may have read the
  password; 400, 403, 404, 429, the gateway statuses and no connection judge nothing. A post
  the portal took whose session a protected page then sends back to the login form is an
  unknown outcome too; a failure of that read itself keeps the session and records nothing. `auth retry` with nothing on record says so and needs no
  confirmation.
- The Claude Desktop extension has a `profile` field, passed as `--profile`. Empty, it uses
  its username and password as before; what came of their last try is kept in the vault
  entry `environment-login` (the username and an HMAC-SHA256 of the password under a random
  key in the same encrypted entry, never the password), so a refused password is not sent
  again after a restart either. `auth status` and `auth retry` without `--profile` show and
  clear it.
- **A command that nobody watches no longer waits for ever for the keychain.** Without a
  terminal it ends after 60 seconds with exit 3 (`key_not_read`). Do not run it again at
  once, since each run raises another dialog: answer the dialog, or run `tojfl auth key
  --profile <NAME>` at the screen and choose Always Allow. `TOJFL_KEYCHAIN_WAIT` sets another
  wait in seconds, `0` for none.
- A missing, unknown or malformed `--profile` has a reason in the JSON error:
  `profile_required`, `profile_unknown`, `profile_invalid`. Exit 2. An error's `reason` and
  `remedy` now reach `--json` output.
- `profiles add` of a name that exists is exit 2 and changes nothing. `profiles add`,
  `adopt`, `rename` and `remove` print `profile-change/v1`.

### Changed

- cli-common v0.57.0, up from v0.27.0. The SDK reads no credential and writes no session:
  a `Portal` takes the cookies a caller kept, and a `Renew` that signs in again.
  `keyring` is no longer a dependency.

### Rolling back

Profiles live in `~/.config/tojfl/config.json`, the vault in `~/.config/tojfl/vault`. The
release before reads neither, and leaves them alone.

1. Run `tojfl auth status --profile <NAME>` with this release. If it shows a
   `password_block` of `password_refused`, store the right password first (`tojfl auth
   login --overwrite --profile <NAME>`): the release before would send the refused one on
   every run.
2. Install v0.5.2 (`tojfl self-update` cannot go back: download its tarball from the
   releases page, or `cargo install --locked --git
   https://github.com/utilities-toolbelt/town-of-jupiter-fl-cli --tag v0.5.2 tojfl-cli`).
3. Callers drop `--profile`, which v0.5.2 does not know. It finds the adopted profile's
   password, username and default account where it left them, and signs in once, since
   the session is in the vault. Profiles added since are not usable by it.
4. The Claude Desktop extension of v0.5.2 bundles its own binary: reinstall its `.mcpb`.

**Way back to this release:** install it again. The profiles are still there. If v0.5.2
stored another password, `tojfl auth retry --profile <NAME>` sends it once when a refusal
is on record. If v0.5.2 signed in as another username, the first command stops with
`account_mismatch`; sign in again with `tojfl auth login --overwrite --profile <NAME>`.

**Leaving for good:** `tojfl profiles remove <NAME> --force` for each profile you added (not
the adopted one, whose removal deletes the password and the username v0.5.2 reads), then
delete `~/.config/tojfl/`.

## v0.5.2 — 2026-11-03

- `auth logout --forget` also removes the connector token `mcp-http-token`, and says what that
  does not end: a running `tojfl mcp --http` keeps the token it started with. Its `--json` answer
  gains `connector_token_removed`. Every step of a forget is attempted, and every failure reported.
- cli-common v0.27.0, up from v0.24.0.

## v0.5.1 — 2026-11-03

### Fixed
- A `base_url` off `https` is refused, and so is a form action, a bill link or a redirect
  from the portal that leaves `https`. Any of them would have put the password or the
  session cookies in the clear. Plain `http` to this machine still works for a
  `base_url`, not for a redirect from `https`.
- A form goes only to the portal's own host. A login page naming another host in its
  form action is refused with exit 5, with the password unsent.
- A network error no longer prints the URL. A statement link's query holds an
  account-specific token. Built on cli-common v0.24.0.

## v0.5.0 — 2026-11-03

### Added
- **`tojfl mcp`**: read-only tools for Claude, the `utility/v1` set from cli-common's
  `pk-cli-utility`: `jupiter_balance`, `jupiter_bills`, `jupiter_payments` and
  `jupiter_usage`. They run over stdio for Claude Code and Claude Desktop, and with
  `--http` on 127.0.0.1 behind a bearer token for Claude on the web and mobile through
  your own Cloudflare Worker and tunnel.
- Releases attach `tojfl-<version>.mcpb`, a Claude Desktop extension, and a Windows
  x86_64 tarball.
- `self-update` says to restart a running `tojfl mcp --http` and to install the new
  `.mcpb`.

### Changed
- cli-common v0.21.0, up from v0.15.1. Rust 1.89 or later.
