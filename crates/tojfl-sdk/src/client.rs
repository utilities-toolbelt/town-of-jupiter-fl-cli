//! Low-level HTTP client for the portal.
//!
//! Wraps a blocking `reqwest` client with a cookie jar and manual redirect
//! following. We follow redirects by hand (rather than letting reqwest do it)
//! so we can observe every `Set-Cookie` — that's how DNN hands us the forms-auth
//! cookie during login, and we need to capture it to persist the session.

use crate::error::{Error, Result};
use pk_cli_core::transport::require_secure_url;
use reqwest::blocking::{Client as HttpClient, Response};
use reqwest::cookie::Jar;
use reqwest::header::{HeaderMap, HeaderValue, LOCATION, SET_COOKIE, USER_AGENT};
use reqwest::redirect::Policy;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

const UA: &str =
    "tojfl/0.1 (+https://github.com/utilities-toolbelt/town-of-jupiter-fl-cli) reqwest";
const MAX_REDIRECTS: usize = 10;
/// Total send attempts (so 2 retries) on a transient failure. The portal is an
/// old single-TLS-suite server that occasionally resets or 503s; long-lived
/// callers (dashboards, cron) benefit from riding out a blip.
const MAX_ATTEMPTS: u32 = 3;
const RETRY_BASE: Duration = Duration::from_millis(200);

/// Whether an HTTP status is worth retrying — a server-side transient (rate
/// limit or gateway/unavailable). 500 is excluded: it can mean the request was
/// processed and then failed, so retrying could double-apply it.
fn is_transient_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 502 | 503 | 504)
}

/// Whether a transport error is worth retrying: no or incomplete response
/// (connect failure, timeout, reset), so a retry can't double-process a request.
fn is_transient_error(e: &reqwest::Error) -> bool {
    e.is_timeout() || e.is_connect() || e.is_request()
}

/// Exponential backoff after attempt `attempt` (1-based) failed: 200ms, 400ms,
/// 800ms… capped so the exponent can't overflow.
fn backoff_delay(attempt: u32) -> Duration {
    RETRY_BASE * 2u32.pow(attempt.min(6).saturating_sub(1))
}

/// A form action, a bill link and a redirect target all come from the portal's
/// response, and the cookie jar and on login the password go with the request.
fn require_secure_portal_url(url: &Url) -> Result<()> {
    require_secure_url(url.as_str()).map_err(|e| Error::Portal(e.to_string()))
}

/// Plain `http` to this machine is for a base the user chose. A redirect's target
/// is the server's choice, so a hop from `https` has to stay on it.
fn require_secure_hop(current: &Url, next: &Url) -> Result<()> {
    require_secure_portal_url(next)?;
    if current.scheme() == "https" && next.scheme() != "https" {
        return Err(Error::Portal(format!(
            "refusing a redirect that leaves https ({})",
            next.origin().ascii_serialization()
        )));
    }
    Ok(())
}

/// An error status on the login post that says the form was not processed: refused
/// before the application (400, 403, 404, 429) or a gateway's (502, 503, 504). Any
/// other, a 500 above all, came after the application read the password.
fn unjudged(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 400 | 403 | 404 | 429 | 502 | 503 | 504)
}

/// What came of posting the login form ([`Client::post_login`]).
#[derive(Debug)]
pub enum Posted {
    /// The page the post ended on.
    Answered(String),
    /// The password did not reach the portal, or the portal refused the post with an
    /// error status before it judged anything (400, 403, 404, 429, 502, 503, 504).
    NotSent(Error),
    /// The password went out, and no page says what came of it, or a 500 or another
    /// 5xx but 502-504 came after the portal read it.
    Unanswered(Error),
}

/// A cookie-aware HTTP client bound to a single portal base URL.
pub struct Client {
    http: HttpClient,
    jar: Arc<Jar>,
    base: Url,
    /// Latest observed value for each cookie name, kept for session persistence.
    cookies: RefCell<BTreeMap<String, String>>,
}

impl Client {
    /// Build a client for `base_url` with the given request timeout.
    pub fn new(base_url: &str, timeout: Duration) -> Result<Client> {
        let base = Url::parse(base_url)
            .map_err(|e| Error::Config(format!("invalid base url `{base_url}`: {e}")))?;
        // The password and the session cookies go to this host.
        require_secure_url(base.as_str()).map_err(|e| Error::Config(e.to_string()))?;
        let jar = Arc::new(Jar::default());
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static(UA));
        let http = HttpClient::builder()
            .cookie_provider(jar.clone())
            .redirect(Policy::none())
            .timeout(timeout)
            .default_headers(headers)
            .build()?;
        Ok(Client {
            http,
            jar,
            base,
            cookies: RefCell::new(BTreeMap::new()),
        })
    }

    pub fn base(&self) -> &Url {
        &self.base
    }

    /// Resolve a path (or absolute URL) against the base.
    pub fn url(&self, path: &str) -> Result<Url> {
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            Url::parse(path).map_err(|e| Error::invalid(format!("bad url `{path}`: {e}")))?
        } else {
            self.base
                .join(path)
                .map_err(|e| Error::invalid(format!("bad path `{path}`: {e}")))?
        };
        require_secure_portal_url(&url)?;
        Ok(url)
    }

    /// Seed the jar and persistence map from previously saved cookie strings.
    pub fn seed_cookies(&self, cookies: &[String]) {
        for raw in cookies {
            self.jar.add_cookie_str(raw, &self.base);
            if let Some((name, value)) = raw.split(';').next().and_then(|nv| nv.split_once('=')) {
                self.cookies
                    .borrow_mut()
                    .insert(name.trim().to_string(), value.trim().to_string());
            }
        }
    }

    /// Current cookies as `name=value` strings, suitable for saving a session.
    pub fn snapshot_cookies(&self) -> Vec<String> {
        self.cookies
            .borrow()
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect()
    }

    /// True once we appear to hold a DNN forms-auth cookie.
    pub fn has_auth_cookie(&self) -> bool {
        self.cookies.borrow().keys().any(|k| {
            k.eq_ignore_ascii_case(".DOTNETNUKE") || k.eq_ignore_ascii_case("DNNPersonalization")
        })
    }

    fn record_cookies(&self, resp: &Response) {
        for hv in resp.headers().get_all(SET_COOKIE).iter() {
            if let Ok(s) = hv.to_str() {
                if let Some((name, value)) = s.split(';').next().and_then(|nv| nv.split_once('=')) {
                    self.cookies
                        .borrow_mut()
                        .insert(name.trim().to_string(), value.trim().to_string());
                }
            }
        }
    }

    /// Send a request, retrying transient transport errors and 429/5xx-gateway
    /// responses with exponential backoff. `make` rebuilds the request for each
    /// attempt (a `RequestBuilder` is single-use).
    fn send_retrying(
        &self,
        make: impl Fn() -> reqwest::blocking::RequestBuilder,
    ) -> Result<Response> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            match make().send() {
                Ok(resp) => {
                    if is_transient_status(resp.status()) && attempt < MAX_ATTEMPTS {
                        std::thread::sleep(backoff_delay(attempt));
                        continue;
                    }
                    // Retries exhausted on a transient status: surface it as an
                    // error (→ Upstream/exit 5) rather than handing back the
                    // error-page body as if it were the requested content.
                    if is_transient_status(resp.status()) {
                        // A transient status is always >= 400, so this errors.
                        return resp.error_for_status().map_err(Error::from);
                    }
                    return Ok(resp);
                }
                Err(e) if is_transient_error(&e) && attempt < MAX_ATTEMPTS => {
                    std::thread::sleep(backoff_delay(attempt));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// GET a page, following redirects manually and capturing cookies.
    pub fn get(&self, path: &str) -> Result<Response> {
        let mut url = self.url(path)?;
        let mut resp = self.send_retrying(|| self.http.get(url.clone()))?;
        self.record_cookies(&resp);
        let mut hops = 0;
        while resp.status().is_redirection() && hops < MAX_REDIRECTS {
            url = self.redirect_target(&resp, &url)?;
            resp = self.send_retrying(|| self.http.get(url.clone()))?;
            self.record_cookies(&resp);
            hops += 1;
        }
        Ok(resp)
    }

    /// GET a page and return its body text.
    pub fn get_text(&self, path: &str) -> Result<String> {
        Ok(self.get(path)?.text()?)
    }

    /// GET a URL and return the raw response body bytes (for binary downloads
    /// such as statement PDFs).
    pub fn get_bytes(&self, path: &str) -> Result<Vec<u8>> {
        Ok(self.get(path)?.bytes()?.to_vec())
    }

    /// POST a form-urlencoded body, following redirects (as GET) and capturing
    /// cookies. Returns the final response.
    pub fn post_form(&self, path: &str, form: &[(String, String)]) -> Result<Response> {
        let url = self.url(path)?;
        // The action comes from the page and the body holds the password or the
        // account numbers, so it goes to the portal and nowhere else.
        if url.origin() != self.base.origin() {
            return Err(Error::Portal(format!(
                "refusing to post a form to {}: it is not the portal",
                url.origin().ascii_serialization()
            )));
        }
        // Safe to retry: the portal's POSTs are idempotent form-postbacks that
        // re-fetch state (login, lookups) — none create a resource, so a replay
        // can't double-submit anything.
        let mut resp = self.send_retrying(|| self.http.post(url.clone()).form(form))?;
        self.record_cookies(&resp);
        let mut current = url;
        let mut hops = 0;
        while resp.status().is_redirection() && hops < MAX_REDIRECTS {
            current = self.redirect_target(&resp, &current)?;
            resp = self.send_retrying(|| self.http.get(current.clone()))?;
            self.record_cookies(&resp);
            hops += 1;
        }
        Ok(resp)
    }

    /// POST a form and return the final body text.
    pub fn post_form_text(&self, path: &str, form: &[(String, String)]) -> Result<String> {
        Ok(self.post_form(path, form)?.text()?)
    }

    /// POST the login form once, never again on a failure: each send of a password
    /// can count toward the account's lock. Then follow redirects as GET and return
    /// the final body text.
    ///
    /// [`Posted::NotSent`]: the password did not reach the portal, or the portal
    /// answered the post itself with an error status that judges nothing (400, 403,
    /// 404, 429, 502, 503, 504). [`Posted::Unanswered`]: it went out and no page came
    /// back that says what came of it, or a 500 or another 5xx but 502-504.
    pub fn post_login(&self, path: &str, form: &[(String, String)]) -> Posted {
        let url = match self.url(path) {
            Ok(url) => url,
            Err(e) => return Posted::NotSent(e),
        };
        if url.origin() != self.base.origin() {
            return Posted::NotSent(Error::Portal(format!(
                "refusing to post a form to {}: it is not the portal",
                url.origin().ascii_serialization()
            )));
        }
        let resp = match self.http.post(url.clone()).form(form).send() {
            Ok(resp) => resp,
            Err(e) if e.is_connect() || e.is_builder() => return Posted::NotSent(e.into()),
            Err(e) => return Posted::Unanswered(e.into()),
        };
        self.record_cookies(&resp);
        let status = resp.status();
        if status.is_client_error() || status.is_server_error() {
            let e = resp.error_for_status().err().map_or_else(
                || Error::Portal(format!("the portal answered the sign-in with {status}")),
                Error::from,
            );
            return match unjudged(status) {
                true => Posted::NotSent(e),
                // The application read the form and then failed: it may have counted
                // the password.
                false => Posted::Unanswered(e),
            };
        }
        let after = || -> Result<String> {
            let (mut resp, mut current, mut hops) = (resp, url, 0);
            while resp.status().is_redirection() && hops < MAX_REDIRECTS {
                current = self.redirect_target(&resp, &current)?;
                resp = self.send_retrying(|| self.http.get(current.clone()))?;
                self.record_cookies(&resp);
                hops += 1;
            }
            Ok(resp.error_for_status()?.text()?)
        };
        match after() {
            Ok(body) => Posted::Answered(body),
            Err(e) => Posted::Unanswered(e),
        }
    }

    fn redirect_target(&self, resp: &Response, current: &Url) -> Result<Url> {
        let loc = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| Error::parse("redirect response had no Location header"))?;
        let next = current
            .join(loc)
            .map_err(|e| Error::parse(format!("bad redirect location `{loc}`: {e}")))?;
        require_secure_hop(current, &next)?;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        backoff_delay, is_transient_status, require_secure_hop, Client, Error, MAX_ATTEMPTS,
    };
    use reqwest::StatusCode;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use url::Url;

    /// Spawn a throwaway HTTP server that replies to up to `max_conns`
    /// connections with `status_line`, counting how many it received.
    fn spawn_status_server(
        status_line: &'static str,
        max_conns: usize,
    ) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            for _ in 0..max_conns {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                seen.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx"
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (format!("http://{addr}"), count)
    }

    /// One connection answered with a 302 to `location`.
    fn spawn_redirect_server(location: &'static str) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            seen.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
        });
        (format!("http://{addr}"), count)
    }

    #[test]
    fn a_base_url_off_https_is_refused() {
        let err = Client::new("http://portal.invalid", Duration::from_secs(1))
            .err()
            .expect("refused");
        assert!(matches!(err, Error::Config(_)), "{err}");
        assert!(err.to_string().contains("only https is allowed"), "{err}");
        assert!(Client::new("http://127.0.0.1:9", Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn a_form_action_or_bill_link_off_https_is_refused_before_anything_is_sent() {
        let client = Client::new("https://portal.invalid", Duration::from_secs(1)).unwrap();
        for url in ["http://portal.invalid/Pay", "HTTP://portal.invalid/Pay"] {
            let err = client.url(url).unwrap_err();
            assert!(matches!(err, Error::Portal(_)), "{err}");
        }
        assert!(client.url("/Pay").is_ok());
    }

    #[test]
    fn a_network_failure_does_not_print_the_statement_link() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let base = format!("http://127.0.0.1:{port}");
        let client = Client::new(&base, Duration::from_secs(1)).unwrap();
        let err = client.get("/Bill.aspx?BH=dummy-token").unwrap_err();
        assert!(matches!(err, Error::Http(_)), "{err}");
        let message = err.to_string();
        for leak in ["Bill.aspx", "dummy-token"] {
            assert!(!message.contains(leak), "{message}");
        }
    }

    #[test]
    fn a_form_goes_only_to_the_portal() {
        let client = Client::new("https://portal.invalid", Duration::from_secs(1)).unwrap();
        for action in [
            "https://other.invalid/collect",
            "http://127.0.0.1:8080/Login",
        ] {
            let err = client.post_form(action, &[]).unwrap_err();
            assert!(matches!(err, Error::Portal(_)), "{err}");
        }
    }

    #[test]
    fn a_hop_from_https_stays_on_https_even_to_this_machine() {
        let https = Url::parse("https://portal.invalid/a").unwrap();
        let local = Url::parse("http://127.0.0.1:8080/a").unwrap();
        assert!(require_secure_hop(&https, &local).is_err());
        assert!(require_secure_hop(&https, &https).is_ok());
        assert!(require_secure_hop(&local, &local).is_ok());
    }

    #[test]
    fn a_redirect_off_https_is_refused_before_the_next_hop() {
        let (base, count) = spawn_redirect_server("http://portal.invalid/Next");
        let client = Client::new(&base, Duration::from_secs(5)).unwrap();
        let err = client.get("/start").unwrap_err();
        assert!(matches!(err, Error::Portal(_)), "{err}");
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    /// A 500 to the login post may come after the password was read; a gateway's
    /// status or a refusal before the form was processed judged nothing.
    #[test]
    fn an_error_status_on_the_login_post_is_judged_by_where_it_came_from() {
        for (status, sent) in [
            ("500 Internal Server Error", false),
            ("501 Not Implemented", false),
            ("502 Bad Gateway", true),
            ("503 Service Unavailable", true),
            ("504 Gateway Timeout", true),
            ("400 Bad Request", true),
            ("403 Forbidden", true),
            ("404 Not Found", true),
            ("429 Too Many Requests", true),
        ] {
            let (base, count) = spawn_status_server(status, 1);
            let client = Client::new(&base, Duration::from_secs(5)).unwrap();
            let posted = client.post_login("/Login.aspx", &[]);
            let not_sent = matches!(posted, super::Posted::NotSent(_));
            assert_eq!(not_sent, sent, "{status}: {posted:?}");
            assert_eq!(count.load(Ordering::SeqCst), 1, "{status}: posted once");
        }
    }

    #[test]
    fn transient_statuses_are_retryable() {
        for s in [429u16, 502, 503, 504] {
            assert!(
                is_transient_status(StatusCode::from_u16(s).unwrap()),
                "{s} retryable"
            );
        }
        // 500 excluded (may have processed); success/auth/notfound are not transient.
        for s in [200u16, 401, 404, 500] {
            assert!(
                !is_transient_status(StatusCode::from_u16(s).unwrap()),
                "{s} not retryable"
            );
        }
    }

    #[test]
    fn backoff_grows_and_is_bounded() {
        assert_eq!(backoff_delay(1), Duration::from_millis(200));
        assert_eq!(backoff_delay(2), Duration::from_millis(400));
        assert_eq!(backoff_delay(3), Duration::from_millis(800));
        // Capped exponent — never overflows for large attempt counts.
        assert!(backoff_delay(100) <= Duration::from_millis(200) * 32);
    }

    #[test]
    fn transient_status_is_retried_then_errors() {
        let (base, count) = spawn_status_server("503 Service Unavailable", MAX_ATTEMPTS as usize);
        let client = Client::new(&base, Duration::from_secs(5)).unwrap();
        let err = client.get("/").unwrap_err();
        assert!(
            matches!(err, Error::Http(_)),
            "exhausted 503 → Http error, got {err:?}"
        );
        assert_eq!(
            count.load(Ordering::SeqCst),
            MAX_ATTEMPTS as usize,
            "should try exactly MAX_ATTEMPTS times"
        );
    }

    #[test]
    fn non_transient_status_is_returned_without_retry() {
        let (base, count) = spawn_status_server("404 Not Found", 1);
        let client = Client::new(&base, Duration::from_secs(5)).unwrap();
        let resp = client
            .get("/")
            .expect("404 is returned as Ok for callers to inspect");
        assert_eq!(resp.status().as_u16(), 404);
        assert_eq!(count.load(Ordering::SeqCst), 1, "404 must not be retried");
    }
}
