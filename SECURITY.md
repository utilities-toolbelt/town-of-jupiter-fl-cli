# Security policy

## Reporting

Open a private security advisory on the repository (Security → Advisories → New
draft). Please do not file a public issue for anything credential-related.

## What this tool holds

`tojfl` signs in to the Town of Jupiter's utility portal with your own username and
password. It has no telemetry, and no server component unless you run `tojfl mcp
--http` (see [The MCP server](#the-mcp-server)). Everything it stores is local, except
the copy of the `--http` bearer token you give your own Cloudflare Worker:

| What | Where | Notes |
| --- | --- | --- |
| The password from before profiles | OS keychain, service `tojfl`, item `portal-password` | The adopted profile's (`tojfl profiles adopt`), left where releases before 0.6.0 find it. `auth logout --forget`, `profiles remove` of that profile and `auth reset` delete it. |
| Every other profile's password | The vault: one entry per profile, `<storage name>/credentials`, encrypted under a key in the OS keychain (service `piekstra.tojfl`, item `vault-key`) | Never logged or printed. No variable or config key supplies one to a command. |
| What came of a password's last try | The same vault entry, beside the password (for the adopted profile, an entry of its own) | A random id of the password, and the reason, time and next allowed try of a try that did not sign in. Never the password. |
| Each profile's portal session | The vault entry `<storage name>/session` | The cookies of its last sign-in, the portal and the username. `auth logout` removes it. |
| The Claude Desktop extension's record | The vault entry `environment-login` | Only while no profile exists: the extension's username, a random HMAC key and the HMAC-SHA256 of its password under it, and what came of its last try. Never the password or a plain hash. The first profile made removes it. |
| `--http` bearer token | OS keychain, service `piekstra.tojfl`, item `mcp-http-token`, or `TOJFL_MCP_TOKEN` | A copy lives in your Cloudflare Worker. |
| Profiles | `~/.config/tojfl/config.json`, owner-only | Each profile's username, default account, storage name, and whether `auth logout` signed it out. The first `profiles add`, `adopt` or `rename` of 0.6.0 keeps the file as it was in `config.json.before-storage-names`, which holds the same kind of names. |
| Shared settings | `config.toml` in the OS config directory, or `./tojfl.toml`, or `--config` | Base URL, timeout, output, `auto_login`. The adopted profile's username and default account stay at the top of the file at the OS path, where releases before 0.6.0 read them; a `password` there is no longer read. `tojfl mcp` reads only the OS config path or `--config`: a client can start it in any directory, and a `tojfl.toml` there could name another host to send the password to. |
| The session file of releases before 0.6.0 | `session.json` in the OS state directory | Neither read nor written by 0.6.0. |

## A password that did not sign in

A command whose session has ended signs in again with the stored password, once in the
run, under a lock that every sign-in of the profile takes. What came of each try is kept
beside the password before it is sent. A password the portal refused, one it answered
with a locked account, and one it asks to change stop every later command and tool call
before anything is sent, until a person stores another (`tojfl auth login --overwrite
--profile <NAME>`) or confirms one more try (`tojfl auth retry --profile <NAME>`). A try
that got no answer, or a 500 to the post, allows one more after 15 minutes, and then none. The login form is
posted once per try, never retried.

## The MCP server

`tojfl mcp` serves read-only tools to an MCP client (Claude Code, Claude Desktop) over
stdio; the server opens no port unless run with `--http` (below). **What the tools
return goes to Claude on every path**, as part of your conversation: your balance, due
date, statements, payments, water use, service address and, where a tool lists accounts
or the detailed format is asked for, the account number.

With `--profile` it reads as that profile, also after a rename: its stored session, and
when that has lapsed its stored password, through the same lock and record as the
commands, so a password the portal refused is not sent again by this or any later server
or command. A tool never prompts and never stores a password. A missing password is an
error asking the user to run `tojfl auth login --profile <NAME>` in a terminal, and
`auto_login = false` in the config stops the server signing in at all. Without
`--profile` and with a profile on the computer, each call is exit 2.

Which account the portal reports is state on the profile's session, which the commands and servers of the profile share, and no tool result
says whose it is. So a call for another account selects it, reads, checks that the portal
still reports it, and selects the account it found again. If another process switched
the account during the read, or the home page states no account number to check, the
tool answers with an error rather than rows it cannot confirm.

On a login with several accounts and no default account, commands with no `--account`
read whichever account the session is on, and a call can move that: for the moments it
is on another account; or until something selects again, if the server is stopped or the
portal fails between selecting and selecting back (a line on the server's stderr is the
only trace of a failure), or if two servers overlap. The bills table does not name the
account, and a command has no way to notice. **Set the profile's account on such a
login** (`tojfl config set account <ACCOUNT#> --profile <NAME>`): every command then
selects it on each run, and none of this reaches them. `tojfl account show --profile
<NAME>` names the account the session is on.

The Claude Desktop extension (`.mcpb`) passes its `profile` field as `--profile`. Left
empty, and only while no profile exists, it uses the username and password it holds in
Claude Desktop's secure store (`user_config`, the password `sensitive`), passed to its
bundled binary as `$TOJFL_USERNAME` and `$TOJFL_PASSWORD`. It keeps that session in
memory and what came of each try in the vault entry `environment-login`, so a refused
password is not sent again after Claude Desktop restarts the server.

`tojfl mcp --http --port <PORT>` serves the same tools over HTTP for the user's own
Cloudflare Worker, which reaches it through the user's own Cloudflare Tunnel
(cli-common's `connector/`). It binds 127.0.0.1 only, with no flag for another address,
and refuses to start without a bearer token of 32 or more characters, from
`TOJFL_MCP_TOKEN` or the keychain item `mcp-http-token` (`piekstra.tojfl`, a different
service from the password's), which `tojfl mcp --new-token` makes from 256 random bits
and replaces only with `--overwrite`. **A copy of the token lives in your Cloudflare
Worker**, as its `HOME_JUPITER_TOKEN` secret. Every request must carry the token
(compared in constant time) and a `Host` of `127.0.0.1` or `localhost`, and must not
carry an `Origin`; there are no CORS headers. Only the read-only tools are served (all
four are). The password stays on your computer: the Worker sends tool calls and receives
results, and never sees the password or a portal session.

**Tool results also cross Cloudflare on this path**, through your tunnel and your
Worker, on their way to Claude. Who holds what, and what a leaked token can do, is in
the connector's
[threat model](https://github.com/piekstra/cli-common/blob/main/connector/README.md#threat-model).

`tojfl auth logout --profile <NAME>` clears the profile's session and does not touch
`mcp-http-token` or stop `tojfl mcp --http`. `tojfl auth logout --forget --profile <NAME>`
removes the profile's password and the token, and says so, but a running server keeps the token it started with. To
revoke the connector's access, run `tojfl mcp --new-token
--overwrite` and restart the server (`launchctl kickstart -k gui/$(id -u)/com.piekstra.tojfl-mcp-http`);
the old token works until the restart. To stop serving, run `launchctl bootout
gui/$(id -u)/com.piekstra.tojfl-mcp-http` and stop the tunnel.

## No personal data in the repo

Fixtures use synthetic data, and no raw capture is committed.
