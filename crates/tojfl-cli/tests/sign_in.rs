//! The binary against a portal of the test's own on 127.0.0.1: what signs in, what is
//! sent, and above all what is not sent a second time. The keychain is files in a
//! temporary home (the cargo feature `test-keys`), and every value is invented.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use assert_cmd::assert::Assert;
use assert_cmd::Command;
use serde_json::{json, Value};

/// What the portal does with the password.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Answer {
    Session,
    Wrong,
    Locked,
    Expired,
    /// Takes the post and closes the connection without an answer.
    Hang,
    /// Takes the password and gives no session: no protected page opens.
    NoSession,
    /// Signs in, but the protected page answers 503.
    ProfileBusy,
    Busy,
}

#[derive(Default)]
struct Seen {
    /// Each password that was sent, with its username.
    passwords: Vec<(String, String)>,
    /// Requests to the guest payment page.
    guest: usize,
    /// Checks of a session that the portal refused.
    refused_checks: usize,
    /// The password is answered once this many checks were refused.
    hold_until_refused: usize,
}

struct Portal {
    url: String,
    answer: Arc<Mutex<Answer>>,
    /// The session cookie's value now: a test ends every session by changing it.
    live: Arc<Mutex<String>>,
    seen: Arc<Mutex<Seen>>,
}

impl Portal {
    fn start(answer: Answer) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let portal = Portal {
            url: format!("http://{}", listener.local_addr().unwrap()),
            answer: Arc::new(Mutex::new(answer)),
            live: Arc::new(Mutex::new("live1".into())),
            seen: Arc::default(),
        };
        let (answer, live, seen) = (
            portal.answer.clone(),
            portal.live.clone(),
            portal.seen.clone(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let answer = *answer.lock().unwrap();
                let (live, seen) = (live.clone(), seen.clone());
                std::thread::spawn(move || serve(stream, answer, &live, &seen));
            }
        });
        portal
    }

    fn answers(&self, answer: Answer) {
        *self.answer.lock().unwrap() = answer;
    }

    fn end_sessions(&self) {
        let mut live = self.live.lock().unwrap();
        *live = format!("{live}x");
    }

    fn sent(&self) -> usize {
        self.seen.lock().unwrap().passwords.len()
    }

    fn last(&self) -> (String, String) {
        self.seen.lock().unwrap().passwords.last().cloned().unwrap()
    }
}

const LOGIN_FORM: &str = r#"<html><form method="post" action="/Login.aspx">
<input type="hidden" name="__VIEWSTATE" value="dummy" />
<input name="dnn$ctr1$Login$Login_DNN$txtUsername" type="text" />
<input name="dnn$ctr1$Login$Login_DNN$txtPassword" type="password" />
<input type="submit" name="dnn$ctr1$Login$Login_DNN$cmdLogin" value="Login" />
"#;

fn decode(s: &str) -> String {
    let bytes = s.replace('+', " ").into_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn field(body: &str, suffix: &str) -> String {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| decode(k).ends_with(suffix))
        .map(|(_, v)| decode(v))
        .unwrap_or_default()
}

/// One request. A session is the cookie `.DOTNETNUKE=<live>`.
fn serve(mut stream: TcpStream, answer: Answer, live: &Mutex<String>, seen: &Mutex<Seen>) {
    let mut raw = Vec::new();
    let mut buffer = [0; 4096];
    let (head, body) = loop {
        let n = stream.read(&mut buffer).unwrap_or(0);
        raw.extend_from_slice(&buffer[..n]);
        let text = String::from_utf8_lossy(&raw).to_string();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            if n == 0 {
                return;
            }
            continue;
        };
        let length = head
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .map_or(0, |(_, v)| v.trim().parse().unwrap());
        if body.len() >= length || n == 0 {
            break (head.to_string(), body.to_string());
        }
    };
    let live_now = live.lock().unwrap().clone();
    let signed_in = head.contains(&format!(".DOTNETNUKE={live_now}"));
    let mut words = head.split(' ');
    let method = words.next().unwrap_or("").to_string();
    let path = words
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap()
        .to_string();
    let (mut status, mut extra, mut html) = ("200 OK", String::new(), String::new());
    match (method.as_str(), path.as_str()) {
        ("POST", "/Login.aspx") => {
            let sent = (field(&body, "txtUsername"), field(&body, "txtPassword"));
            seen.lock().unwrap().passwords.push(sent);
            loop {
                let held = seen.lock().unwrap();
                if held.refused_checks >= held.hold_until_refused {
                    break;
                }
                drop(held);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let message =
                |m: &str| format!(r#"{LOGIN_FORM}<span id="dnn_ctr1_Login_lblMessage">{m}</span>"#);
            match answer {
                Answer::Session | Answer::ProfileBusy => {
                    status = "302 Found";
                    extra = format!(
                        "Set-Cookie: .DOTNETNUKE={live_now}; path=/\r\nLocation: /Home.aspx\r\n"
                    );
                }
                Answer::Wrong => html = message("Login Failed. Passwords are case sensitive."),
                Answer::Locked => html = message("This account has been locked out."),
                Answer::Expired => html = message("Your password has expired."),
                Answer::Hang => return,
                Answer::NoSession => html = "<html>Welcome</html>".into(),
                Answer::Busy => status = "503 Service Unavailable",
            }
        }
        ("GET", "/Login.aspx") => html = LOGIN_FORM.into(),
        ("GET", "/OnlinePayment.aspx") => {
            seen.lock().unwrap().guest += 1;
            html = "<html>maintenance</html>".into();
        }
        ("GET", "/UserProfile.aspx") if answer == Answer::ProfileBusy => {
            status = "503 Service Unavailable"
        }
        _ if signed_in => html = "<html><table><tr><td>dummy</td></tr></table></html>".into(),
        ("GET", "/UserProfile.aspx") => {
            seen.lock().unwrap().refused_checks += 1;
            html = LOGIN_FORM.into();
        }
        _ => html = LOGIN_FORM.into(),
    }
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{html}",
        html.len()
    );
}

/// A home with `tojfl` set up for `portal`.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    /// As the release before profiles left it: the username and the portal in the
    /// TOML, and the password in its keychain item.
    fn before_profiles(portal: &Portal) -> Self {
        let home = Home {
            dir: tempfile::tempdir().unwrap(),
        };
        home.write_toml(&format!(
            "username = \"someone\"\nbase_url = \"{}\"\n",
            portal.url
        ));
        home.write("tojfl/test-keys/portal-password", "dummy-one");
        home
    }

    /// [`before_profiles`](Self::before_profiles), adopted as `home`.
    fn adopted(portal: &Portal) -> Self {
        let home = Self::before_profiles(portal);
        home.tojfl(&["profiles", "adopt", "home"]).success();
        home
    }

    /// `XDG_CONFIG_HOME`.
    fn config(&self) -> PathBuf {
        self.dir.path().join(".config")
    }

    /// The TOML at the OS path, where `directories` puts it for this home.
    fn toml_path(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.dir
                .path()
                .join("Library/Application Support/us.piekstra.tojfl/config.toml")
        } else {
            self.config().join("tojfl/config.toml")
        }
    }

    fn write_toml(&self, text: &str) {
        let path = self.toml_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn toml(&self) -> String {
        std::fs::read_to_string(self.toml_path()).unwrap_or_default()
    }

    fn write(&self, rel: &str, value: &str) {
        let path = self.config().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value).unwrap();
    }

    fn item(&self) -> Option<String> {
        std::fs::read_to_string(self.config().join("tojfl/test-keys/portal-password")).ok()
    }

    fn command(&self) -> Command {
        let mut command = Command::cargo_bin("tojfl").unwrap();
        command
            .current_dir(self.dir.path())
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.config())
            .env("XDG_DATA_HOME", self.dir.path().join(".local/share"))
            .env("TOJFL_TEST_KEYS", "1")
            .env_remove("TOJFL_USERNAME")
            .env_remove("TOJFL_PASSWORD");
        command
    }

    fn tojfl(&self, args: &[&str]) -> Assert {
        self.tojfl_with(args, "")
    }

    fn tojfl_with(&self, args: &[&str], stdin: &str) -> Assert {
        self.command().args(args).write_stdin(stdin).assert()
    }

    /// A read as `home` at `now`, Unix seconds, on the tests' clock.
    fn read_at(&self, now: u64) -> (i32, String) {
        let out = self
            .command()
            .env("TOJFL_TEST_NOW", now.to_string())
            .args(["--profile", "home", "--json", "profile", "show"])
            .assert();
        let out = out.get_output();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        let reason = v["error"]["reason"].as_str().unwrap_or("").to_string();
        (out.status.code().unwrap(), reason)
    }

    /// A read of the portal as profile `home`: the exit code and the error's reason.
    fn read(&self) -> (i32, String) {
        self.read_as("home")
    }

    fn read_as(&self, profile: &str) -> (i32, String) {
        let out = self.tojfl(&["--profile", profile, "--json", "profile", "show"]);
        let out = out.get_output();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        let reason = v["error"]["reason"].as_str().unwrap_or("").to_string();
        (out.status.code().unwrap(), reason)
    }

    fn status(&self) -> Value {
        let out = self.tojfl(&["--profile", "home", "--json", "auth", "status"]);
        serde_json::from_slice(&out.get_output().stdout).unwrap()
    }
}

fn text(assert: &Assert) -> String {
    let out = assert.get_output();
    String::from_utf8_lossy(&[out.stdout.clone(), out.stderr.clone()].concat()).to_string()
}

#[test]
fn a_command_without_a_profile_names_them_and_sends_nothing() {
    let portal = Portal::start(Answer::Session);
    let home = Home::before_profiles(&portal);
    let said = text(&home.tojfl(&["balance"]).code(2));
    assert!(said.contains("profiles adopt"), "{said}");
    home.tojfl(&["profiles", "adopt", "home"]).success();
    for args in [
        &["summary"][..],
        &["snapshot"],
        &["account", "show"],
        &["balance"],
        &["bills", "list"],
        &["documents", "list"],
        &["usage", "list"],
        &["meters"],
        &["transactions", "list"],
        &["profile", "show"],
        &["ebill", "status"],
        &["service"],
        &["pay", "quote"],
        &["auth", "login"],
        &["auth", "status"],
        &["auth", "logout", "--forget"],
        &["auth", "retry", "--force"],
        &["auth", "key"],
        &["config", "set", "username", "another"],
        &["config", "set-password"],
    ] {
        let said = text(&home.tojfl(args).code(2));
        assert!(
            said.contains("--profile") && said.contains("home"),
            "{args:?}: {said}"
        );
    }
    let out = home.tojfl(&["--json", "summary"]).code(2);
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["error"]["reason"], "profile_required");
    assert_eq!(portal.sent(), 0);
    for args in [
        &["profiles", "list"][..],
        &["info"],
        &["contact"],
        &["--version"],
        &["config", "path"],
        &["config", "show"],
        &["completions", "zsh"],
        &["mcp", "--list-tools"],
    ] {
        home.tojfl(args).success();
    }
    assert_eq!(portal.sent(), 0);
}

/// The public payment lookup of a named account needs no profile and reads nothing
/// stored: with every key out of reach it still reaches the portal.
#[test]
fn a_named_payment_lookup_needs_no_profile_and_reads_no_key() {
    let portal = Portal::start(Answer::Session);
    let home = Home::adopted(&portal);
    // The keys and the vault, not the TOML that names the test's portal: on Linux it
    // is in the same directory.
    let toml = home.toml();
    for part in ["test-keys", "vault"] {
        let path = home.config().join("tojfl").join(part);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::write(&path, "not a directory").unwrap();
    }
    assert_eq!(home.toml(), toml);
    assert!(toml.contains(&portal.url), "{toml}");
    for args in [
        &["pay", "quote", "-c", "1234567", "-a", "123456"][..],
        &[
            "--profile",
            "home",
            "pay",
            "quote",
            "-c",
            "1234567",
            "-a",
            "123456",
        ],
    ] {
        // The test's portal has no payment form: an upstream error, after the request.
        home.tojfl(args).code(5);
    }
    assert_eq!(portal.seen.lock().unwrap().guest, 2);
    assert_eq!(portal.sent(), 0);
}

/// The upgrade: adopting moves nothing. The release before still finds the password and
/// the username where it left them, after a sign-in too.
#[test]
fn the_adopted_password_stays_where_the_release_before_finds_it() {
    let portal = Portal::start(Answer::Session);
    let home = Home::before_profiles(&portal);
    let toml = home.toml();
    home.tojfl(&["profiles", "adopt", "home"]).success();
    assert_eq!(home.read(), (0, String::new()));
    assert_eq!(portal.last(), ("someone".into(), "dummy-one".into()));
    assert_eq!(home.read(), (0, String::new()));
    assert_eq!(portal.sent(), 1, "the second read used the stored session");
    assert_eq!(home.item().as_deref(), Some("dummy-one"));
    assert_eq!(home.toml(), toml);
    // The session is in the vault, never in the release before's file.
    let data = home.dir.path().join(".local/share");
    let library = home.dir.path().join("Library/Application Support");
    for dir in [data, library] {
        let found = walk(&dir).into_iter().any(|p| p.ends_with("session.json"));
        assert!(!found, "{}", dir.display());
    }
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|e| {
            let p = e.path();
            match p.is_dir() {
                true => walk(&p),
                false => vec![p],
            }
        })
        .collect()
}

/// Each answer to the password, the reason a later command stops with, and how often the
/// password goes out in three commands.
#[test]
fn a_password_that_did_not_sign_in_is_not_sent_again() {
    for (answer, reason, codes, sent) in [
        (Answer::Wrong, "password_refused", [3, 3, 3], 1),
        (Answer::Locked, "account_locked", [3, 3, 3], 1),
        (Answer::Expired, "password_needs_person", [3, 3, 3], 1),
        (Answer::Hang, "password_outcome_unknown", [5, 3, 3], 1),
        // Not judged: the next command tries again.
        (Answer::Busy, "", [5, 5, 5], 3),
    ] {
        let portal = Portal::start(answer);
        let home = Home::adopted(&portal);
        let seen: Vec<(i32, String)> = (0..3).map(|_| home.read()).collect();
        let expected: Vec<(i32, String)> = codes.iter().map(|c| (*c, reason.to_string())).collect();
        assert_eq!(seen, expected, "{answer:?}");
        assert_eq!(portal.sent(), sent, "{answer:?}");
        let block = &home.status()["password_block"];
        match answer {
            Answer::Busy => assert!(block.is_null(), "{block}"),
            _ => assert_eq!(block["reason"], reason),
        }
    }
}

/// A refused password waits for a person: another password, or one more try. The error
/// says the way out for a password the release before profiles stored meanwhile.
#[test]
fn a_refused_password_needs_a_new_one_or_a_retry() {
    let portal = Portal::start(Answer::Wrong);
    let home = Home::adopted(&portal);
    assert_eq!(home.read().1, "password_refused");
    let said = text(&home.tojfl(&["--profile", "home", "auth", "login"]).code(3));
    assert!(
        said.contains("auth login --overwrite --profile home"),
        "{said}"
    );
    assert!(
        said.contains("a release before 0.6.0 stored another password"),
        "{said}"
    );
    // Nobody to ask.
    home.tojfl(&["--profile", "home", "auth", "retry"]).code(6);
    // A script that pipes the same password in again sends nothing either.
    home.tojfl_with(
        &["--profile", "home", "auth", "login", "--password-stdin"],
        "dummy-one\n",
    )
    .code(2);
    assert_eq!(portal.sent(), 1);

    // As that release would.
    home.write("tojfl/test-keys/portal-password", "dummy-two");
    assert_eq!(home.read().1, "password_refused");
    portal.answers(Answer::Session);
    let retry = ["--profile", "home", "--json", "auth", "retry", "--force"];
    let answer = |a: Assert| -> Value { serde_json::from_slice(&a.get_output().stdout).unwrap() };
    let v = answer(home.tojfl(&retry).success());
    assert_eq!(
        v,
        json!({"schema": "auth-retry/v1", "sent": true, "signed_in": true})
    );
    assert_eq!(portal.last().1, "dummy-two");
    let v = answer(home.tojfl(&retry).success());
    assert_eq!((&v["sent"], &v["signed_in"]), (&json!(false), &json!(true)));

    // Another password starts without a record, and is the one that is sent.
    portal.end_sessions();
    portal.answers(Answer::Wrong);
    assert_eq!(home.read().1, "password_refused");
    portal.answers(Answer::Session);
    home.tojfl_with(
        &[
            "--profile",
            "home",
            "auth",
            "login",
            "--overwrite",
            "--password-stdin",
        ],
        "dummy-three\n",
    )
    .success();
    assert_eq!(portal.last().1, "dummy-three");
    assert_eq!(home.item().as_deref(), Some("dummy-three"));
    assert_eq!(home.read().0, 0);
}

/// Two logins: each has its own username, password, session and record.
#[test]
fn profiles_keep_their_sign_ins_apart() {
    let portal = Portal::start(Answer::Session);
    let home = Home::adopted(&portal);
    home.tojfl(&["profiles", "add", "work"]).success();
    let work = |args: &[&str], stdin: &str| {
        home.tojfl_with(&[&["--profile", "work"][..], args].concat(), stdin)
    };
    let said = text(&work(&["auth", "login", "--password-stdin"], "dummy-two\n").code(2));
    assert!(said.contains("--username"), "{said}");
    work(
        &["auth", "login", "--username", "another", "--password-stdin"],
        "dummy-two\n",
    )
    .success();
    assert_eq!(portal.last(), ("another".into(), "dummy-two".into()));
    assert_eq!(home.read_as("work").0, 0);
    // The adopted profile's username and password are not the new one's.
    assert!(home.toml().contains("someone"));
    assert_eq!(home.item().as_deref(), Some("dummy-one"));
    work(&["auth", "logout", "--forget"], "").success();
    assert_eq!(home.read_as("work").0, 3);
    assert_eq!(home.read().0, 0);
    assert_eq!(portal.last(), ("someone".into(), "dummy-one".into()));

    home.tojfl(&["profiles", "remove", "home", "--force"])
        .success();
    assert_eq!(home.item(), None);
    assert!(!home.toml().contains("someone"), "{}", home.toml());
    home.tojfl(&["--profile", "work", "config", "show"])
        .success();
}

/// Another username than the stored password's: nothing goes out under the wrong name,
/// also right after the adoption, when the entry does not yet say whose it is.
#[test]
fn a_changed_username_stops_until_its_password_is_stored() {
    let portal = Portal::start(Answer::Session);
    let home = Home::adopted(&portal);
    let set = |name: &str| {
        home.tojfl(&["--profile", "home", "config", "set", "username", name])
            .success();
    };
    set("another");
    // The release before profiles reads this password with this name.
    assert!(home.toml().contains("another"), "{}", home.toml());
    assert_eq!(home.read(), (3, "account_mismatch".into()));
    let v = home.status();
    assert_eq!(v["mismatch"]["reason"], "account_mismatch");
    home.tojfl(&["--profile", "home", "auth", "login"]).code(3);
    assert_eq!(portal.sent(), 0);
    set("someone");
    assert_eq!(home.read().0, 0);
    assert_eq!(portal.sent(), 1);
}

/// After `auth logout` no command signs the profile in by itself, until `auth login`.
#[test]
fn a_logout_stays_signed_out() {
    let portal = Portal::start(Answer::Session);
    let home = Home::adopted(&portal);
    assert_eq!(home.read().0, 0);
    home.tojfl(&["--profile", "home", "auth", "logout"])
        .success();
    assert_eq!(home.item().as_deref(), Some("dummy-one"));
    assert_eq!(home.read(), (3, "no_credential".into()));
    assert_eq!(portal.sent(), 1);
    home.tojfl(&["--profile", "home", "auth", "login"])
        .success();
    assert_eq!(portal.sent(), 2);
    portal.end_sessions();
    assert_eq!(home.read().0, 0);
    assert_eq!(portal.sent(), 3);
}

/// `auth key` reads every item the profile's commands can need, in one document.
#[test]
fn a_key_check_names_every_item() {
    let portal = Portal::start(Answer::Session);
    let home = Home::adopted(&portal);
    let out = home
        .tojfl(&["--profile", "home", "--json", "auth", "key"])
        .success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["schema"], "auth-key/v1");
    let named: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["account"].as_str().unwrap())
        .collect();
    assert_eq!(named, ["vault-key", "portal-password"], "{v}");
    // `--profile` after the command, as the README writes it.
    home.tojfl(&["auth", "status", "--profile", "home"])
        .success();
    assert_eq!(portal.sent(), 0);
}

/// Two commands find the session ended at once: one signs in, and the other takes the
/// session it got. The portal holds its answer to the password until both checks were
/// refused, so they do overlap.
#[test]
fn two_commands_at_once_send_one_password() {
    let portal = Portal::start(Answer::Session);
    let home = Home::adopted(&portal);
    assert_eq!(home.read().0, 0);
    portal.end_sessions();
    {
        let mut seen = portal.seen.lock().unwrap();
        seen.hold_until_refused = seen.refused_checks + 2;
    }
    std::thread::scope(|scope| {
        let reads = [0; 2].map(|_| scope.spawn(|| home.read().0));
        assert_eq!(reads.map(|r| r.join().unwrap()), [0, 0]);
    });
    assert_eq!(portal.sent(), 2);
}

/// `auth reset` takes the password from before profiles with the vault, so a refused
/// password does not outlive its record.
#[test]
fn a_reset_takes_the_adopted_password_with_its_record() {
    let portal = Portal::start(Answer::Wrong);
    let home = Home::adopted(&portal);
    assert_eq!(home.read().1, "password_refused");
    home.tojfl(&["auth", "reset", "--force"]).success();
    assert_eq!(home.item(), None);
    assert_eq!(home.read().0, 3);
    assert_eq!(portal.sent(), 1);
}

/// What `tojfl mcp` answers to an `initialize` and one tool call, as the text of the
/// call's result.
fn mcp_call(command: &mut Command) -> String {
    let input = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "jupiter_bills", "arguments": {}}}),
    ]
    .map(|m| m.to_string())
    .join("\n")
        + "\n";
    let out = command.write_stdin(input).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let answer = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["id"] == 2)
        .unwrap_or_else(|| panic!("no answer: {stdout}"));
    answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The server of a profile sends its password through the same record as the commands:
/// a refusal stops the next server too.
#[test]
fn a_server_of_a_profile_keeps_to_the_record() {
    let portal = Portal::start(Answer::Wrong);
    let home = Home::adopted(&portal);
    for _ in 0..2 {
        let said = mcp_call(home.command().args(["mcp", "--profile", "home"]));
        assert!(said.starts_with("auth:"), "{said}");
    }
    assert_eq!(portal.sent(), 1);
    assert_eq!(home.read().1, "password_refused");
    assert_eq!(portal.sent(), 1);
}

/// The extension's username and password, while no profile exists: a refusal is kept in
/// the vault, so a server started later sends nothing. `auth status` and `auth retry`
/// without a profile show it and clear it. A profile made later ends that mode.
#[test]
fn the_extension_login_keeps_its_refusal_across_restarts() {
    let portal = Portal::start(Answer::Wrong);
    let home = Home {
        dir: tempfile::tempdir().unwrap(),
    };
    home.write_toml(&format!("base_url = \"{}\"\n", portal.url));
    let server = || {
        let mut command = home.command();
        command
            .args(["mcp", "--profile", ""])
            .env("TOJFL_USERNAME", "someone")
            .env("TOJFL_PASSWORD", "dummy-env");
        command
    };
    for _ in 0..2 {
        let said = mcp_call(&mut server());
        assert!(said.starts_with("auth:"), "{said}");
    }
    assert_eq!(portal.sent(), 1);
    let out = home.tojfl(&["--json", "auth", "status"]).success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(
        (&v["method"], &v["password_block"]["reason"]),
        (&json!("environment"), &json!("password_refused"))
    );
    let vault = walk(&home.config().join("tojfl"))
        .into_iter()
        .map(|p| std::fs::read(p).unwrap_or_default());
    for bytes in vault {
        assert!(!String::from_utf8_lossy(&bytes).contains("dummy-env"));
    }
    let out = home
        .tojfl(&["--json", "auth", "retry", "--force"])
        .success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["cleared"], true);
    assert_eq!(portal.sent(), 1);
    portal.answers(Answer::Session);
    mcp_call(&mut server());
    assert_eq!(portal.sent(), 2);

    home.tojfl(&["profiles", "add", "home"]).success();
    let said = mcp_call(&mut server());
    assert!(said.contains("--profile"), "{said}");
    assert_eq!(portal.sent(), 2);
}

/// A client can start the server in any project, and the TOML names the host a
/// password is posted to. A `tojfl.toml` in the working directory naming another host
/// is not read: the sign-in goes to the portal of the OS path.
#[test]
fn a_server_does_not_read_a_config_file_in_the_working_directory() {
    let portal = Portal::start(Answer::Session);
    let home = Home::adopted(&portal);
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let toml = format!("base_url = \"http://{}\"\n", other.local_addr().unwrap());
    std::fs::write(home.dir.path().join("tojfl.toml"), toml).unwrap();
    mcp_call(home.command().args(["mcp", "--profile", "home"]));
    assert_eq!(portal.sent(), 1);
    assert!(other.accept().is_err(), "the server reached the other host");
}

/// A tests' run talks to no portal but one on 127.0.0.1: without a TOML naming it,
/// a read that would go to the town's portal stops first.
#[test]
fn a_test_run_reaches_no_portal_off_this_machine() {
    let home = Home {
        dir: tempfile::tempdir().unwrap(),
    };
    for args in [
        &["pay", "quote", "-c", "1234567", "-a", "123456"][..],
        &["--base-url", "https://portal.invalid", "contact"],
    ] {
        let code = home.tojfl(args).get_output().status.code();
        match args.contains(&"contact") {
            // Offline: nothing to refuse.
            true => assert_eq!(code, Some(0)),
            false => assert_eq!(code, Some(2)),
        }
    }
    let out = home.tojfl(&["pay", "quote", "-c", "1234567", "-a", "123456"]);
    assert!(text(&out).contains("127.0.0.1"), "{}", text(&out));
}

/// A try without an answer allows one more after 15 minutes, and none after a second.
#[test]
fn an_unknown_outcome_gets_one_more_try_after_the_pause_then_none() {
    let portal = Portal::start(Answer::Hang);
    let home = Home::adopted(&portal);
    let t = 1_900_000_000;
    let unknown = "password_outcome_unknown".to_string();
    assert_eq!(home.read_at(t), (5, unknown.clone()));
    assert_eq!(home.read_at(t + 60), (3, unknown.clone()));
    assert_eq!(home.read_at(t + 14 * 60), (3, unknown.clone()));
    assert_eq!(portal.sent(), 1);
    assert_eq!(home.read_at(t + 16 * 60), (5, unknown.clone()));
    assert_eq!(portal.sent(), 2);
    for later in [t + 40 * 60, t + 400 * 86_400] {
        assert_eq!(home.read_at(later), (3, unknown.clone()));
    }
    assert_eq!(portal.sent(), 2);
}

/// The extension's record of a refused password outlives a profile made and removed
/// again: the next tool call in the extension's mode sends nothing.
#[test]
fn a_profile_made_and_removed_leaves_the_extensions_refusal() {
    let portal = Portal::start(Answer::Wrong);
    let home = Home {
        dir: tempfile::tempdir().unwrap(),
    };
    home.write_toml(&format!("base_url = \"{}\"\n", portal.url));
    let server = || {
        let mut command = home.command();
        command
            .args(["mcp", "--profile", ""])
            .env("TOJFL_USERNAME", "someone")
            .env("TOJFL_PASSWORD", "dummy-env");
        command
    };
    mcp_call(&mut server());
    assert_eq!(portal.sent(), 1);
    home.tojfl(&["profiles", "add", "home"]).success();
    home.tojfl(&["profiles", "remove", "home", "--force"])
        .success();
    let said = mcp_call(&mut server());
    assert!(said.contains("not sent again"), "{said}");
    assert_eq!(portal.sent(), 1);
}

/// The JSON of 0.5 keeps its keys: `auth logout` its `connector_token_removed`, `config
/// show` its `username` and `default_account`.
#[test]
fn the_json_of_earlier_releases_keeps_its_keys() {
    let portal = Portal::start(Answer::Session);
    let home = Home::adopted(&portal);
    let json = |args: &[&str]| -> Value {
        let out = home.tojfl(args).success();
        serde_json::from_slice(&out.get_output().stdout).unwrap()
    };
    let v = json(&["--profile", "home", "--json", "config", "show"]);
    assert_eq!(
        (&v["username"], &v["profile"]),
        (&json!("someone"), &json!("home"))
    );
    assert!(v.get("default_account").is_some(), "{v}");
    let v = json(&["--json", "config", "show"]);
    assert!(
        v["username"].is_null() && v.get("default_account").is_some(),
        "{v}"
    );
    let v = json(&["--profile", "home", "--json", "auth", "logout", "--forget"]);
    assert_eq!(v["connector_token_removed"], false, "{v}");
    assert_eq!(v["forgot_password"], true, "{v}");
}

/// A post the portal took whose session opens no page is no sign-in: what came of the
/// password is unknown, and later reads send nothing until the pause is over.
#[test]
fn a_password_the_portal_took_without_a_session_is_not_sent_again_at_once() {
    let portal = Portal::start(Answer::NoSession);
    let home = Home::adopted(&portal);
    let t = 1_900_000_000;
    let unknown = "password_outcome_unknown".to_string();
    assert_eq!(home.read_at(t), (5, unknown.clone()));
    assert_eq!(home.read_at(t + 60), (3, unknown.clone()));
    assert_eq!(portal.sent(), 1);
    home.read_at(t + 16 * 60);
    assert_eq!(home.read_at(t + 40 * 60), (3, unknown));
    assert_eq!(portal.sent(), 2);
}

/// `auth retry` with nothing on record answers so, with no terminal and no --force.
#[test]
fn a_retry_with_nothing_on_record_needs_no_confirmation() {
    let portal = Portal::start(Answer::Session);
    let home = Home::adopted(&portal);
    let out = home
        .tojfl(&["--profile", "home", "--json", "auth", "retry"])
        .success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["sent"], false);
    assert_eq!(portal.sent(), 0);
}

/// A protected page that fails (a 503) after the post says nothing of the password: the
/// session is kept and nothing is recorded, so later reads do not post it again.
#[test]
fn a_failed_check_after_the_post_records_nothing() {
    let portal = Portal::start(Answer::ProfileBusy);
    let home = Home::adopted(&portal);
    // The sign-in stands; the next reads fail on the page itself, and send nothing.
    let codes: Vec<i32> = (0..3).map(|_| home.read().0).collect();
    assert_eq!(codes, [0, 5, 5]);
    assert_eq!(portal.sent(), 1);
    // Nothing on record: `auth retry` says so and sends nothing.
    let out = home
        .tojfl(&["--profile", "home", "--json", "auth", "retry"])
        .success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["sent"], false);
    assert_eq!(portal.sent(), 1);
}
