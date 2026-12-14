//! The sign-in: OAuth 2.0 for an installed app (Google's loopback flow with
//! PKCE).
//!
//! [`begin`] listens on `127.0.0.1:<free port>` and makes the consent URL;
//! the user approves it in the browser, which comes back to the listener
//! with a code; [`Login::finish`] trades the code for tokens and saves them.
//! After that [`access_token`] hands out a fresh access token, refreshing it
//! with the stored refresh token when it is about to run out.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::blocking::Client as Http;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Endpoints, Files, YtError, api_error, http_err, now, write_private};

/// Upload videos and thumbnails (`youtube.upload`), and read the channel's
/// name and add videos to playlists (`youtube`).
pub const SCOPES: &str =
    "https://www.googleapis.com/auth/youtube.upload https://www.googleapis.com/auth/youtube";

/// The OAuth client: the `client_secret_*.json` Google Cloud gives a
/// "Desktop app" client (`{"installed": {...}}`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ClientSecret {
    pub client_id: String,
    pub client_secret: String,
}

pub fn load_client(path: &Path) -> Result<ClientSecret, YtError> {
    let bytes = std::fs::read(path).map_err(|_| YtError::NotConnected {
        client: path.display().to_string(),
    })?;
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| YtError::Invalid(format!("{}: {e}", path.display())))?;
    let inner = v.get("installed").or_else(|| v.get("web")).unwrap_or(&v);
    serde_json::from_value(inner.clone()).map_err(|e| {
        YtError::Invalid(format!(
            "{}: not an OAuth client file ({e}); download it from Google Cloud > APIs & Services > Credentials",
            path.display()
        ))
    })
}

/// What is kept after signing in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Token {
    pub refresh_token: String,
    pub access_token: String,
    /// Unix seconds.
    pub expires_at: i64,
    pub scope: String,
    /// The channel signed in to, when known.
    pub channel_id: Option<String>,
    pub channel_title: Option<String>,
}

pub fn load_token(path: &Path) -> Option<Token> {
    let t: Token = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (!t.refresh_token.is_empty()).then_some(t)
}

pub fn save_token(path: &Path, t: &Token) -> Result<(), YtError> {
    let bytes = serde_json::to_vec_pretty(t).map_err(|e| YtError::Invalid(e.to_string()))?;
    write_private(path, &bytes)
}

/// A PKCE pair: the verifier stays here, the challenge goes in the URL.
#[derive(Clone, Debug)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

pub fn challenge_of(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_token(bytes: usize) -> Result<String, YtError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| YtError::Invalid(format!("no randomness: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

pub fn pkce() -> Result<Pkce, YtError> {
    let verifier = random_token(48)?;
    Ok(Pkce {
        challenge: challenge_of(&verifier),
        verifier,
    })
}

/// The consent page's address.
pub fn auth_url(
    ep: &Endpoints,
    client: &ClientSecret,
    redirect: &str,
    state: &str,
    challenge: &str,
) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", &client.client_id)
        .append_pair("redirect_uri", redirect)
        .append_pair("response_type", "code")
        .append_pair("scope", SCOPES)
        .append_pair("state", state)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        // A refresh token, every time (a second sign-in replaces the first).
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .finish();
    format!("{}?{query}", ep.auth)
}

/// A sign-in in progress: the listener the browser comes back to.
pub struct Login {
    listener: TcpListener,
    /// Open this in the browser.
    pub url: String,
    redirect: String,
    state: String,
    pkce: Pkce,
    client: ClientSecret,
    ep: Endpoints,
}

pub fn begin(ep: &Endpoints, client: &ClientSecret) -> Result<Login, YtError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| YtError::Invalid(format!("cannot listen for the sign-in: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| YtError::Invalid(e.to_string()))?
        .port();
    let redirect = format!("http://127.0.0.1:{port}");
    let state = random_token(16)?;
    let pkce = pkce()?;
    let url = auth_url(ep, client, &redirect, &state, &pkce.challenge);
    Ok(Login {
        listener,
        url,
        redirect,
        state,
        pkce,
        client: client.clone(),
        ep: ep.clone(),
    })
}

/// The query of the browser's request (`GET /?code=…&state=… HTTP/1.1`).
fn read_query(stream: &TcpStream) -> Option<Vec<(String, String)>> {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let target = line.split_whitespace().nth(1)?;
    let query = target.split_once('?').map_or("", |(_, q)| q);
    Some(
        url::form_urlencoded::parse(query.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect(),
    )
}

/// `text` safe inside HTML: what Google (or anybody reaching the
/// redirect port) puts in the query is not markup.
fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn reply(mut stream: &TcpStream, ok: bool, text: &str) {
    let text = html_escape(text);
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>VODsmith</title>\
         <body style=\"font:16px sans-serif;margin:3em\"><h2>{}</h2><p>{text}</p>",
        if ok {
            "Connected to YouTube"
        } else {
            "Not connected"
        }
    );
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

impl Login {
    /// Waits (up to `timeout`) for the browser, then trades the code for the
    /// tokens. Requests without our `state` (a stray favicon fetch) are
    /// ignored.
    pub fn finish(self, http: &Http, timeout: Duration) -> Result<Token, YtError> {
        let deadline = Instant::now() + timeout;
        self.listener
            .set_nonblocking(true)
            .map_err(|e| YtError::Invalid(e.to_string()))?;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let Some(q) = read_query(&stream) else {
                        continue;
                    };
                    let get = |k: &str| q.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
                    if get("state").as_deref() != Some(self.state.as_str()) {
                        reply(&stream, false, "This page was not the sign-in.");
                        continue;
                    }
                    if let Some(err) = get("error") {
                        reply(&stream, false, &format!("Google said: {err}"));
                        return Err(YtError::Invalid(format!("the sign-in was refused: {err}")));
                    }
                    let Some(code) = get("code") else {
                        reply(&stream, false, "No code came back.");
                        continue;
                    };
                    let token = exchange(http, &self.ep, &self.client, &code, &self)?;
                    reply(
                        &stream,
                        true,
                        "You can close this tab and go back to VODsmith.",
                    );
                    return Ok(token);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err(YtError::Invalid(
                            "the sign-in timed out (nothing came back from the browser)".into(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(YtError::Invalid(e.to_string())),
            }
        }
    }
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    #[serde(default)]
    expires_in: i64,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

fn post_token(http: &Http, ep: &Endpoints, form: &[(&str, &str)]) -> Result<TokenReply, YtError> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form)
        .finish();
    let r = http
        .post(&ep.token)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .map_err(http_err)?;
    let status = r.status().as_u16();
    let text = r.text().map_err(http_err)?;
    if !(200..300).contains(&status) {
        return Err(api_error(status, &text));
    }
    serde_json::from_str(&text).map_err(|e| YtError::Invalid(format!("token reply: {e}")))
}

fn exchange(
    http: &Http,
    ep: &Endpoints,
    client: &ClientSecret,
    code: &str,
    login: &Login,
) -> Result<Token, YtError> {
    let r = post_token(
        http,
        ep,
        &[
            ("code", code),
            ("client_id", &client.client_id),
            ("client_secret", &client.client_secret),
            ("redirect_uri", &login.redirect),
            ("grant_type", "authorization_code"),
            ("code_verifier", &login.pkce.verifier),
        ],
    )?;
    let refresh_token = r
        .refresh_token
        .filter(|t| !t.is_empty())
        .ok_or_else(|| YtError::Invalid("Google sent no refresh token; sign in again".into()))?;
    Ok(Token {
        refresh_token,
        access_token: r.access_token,
        expires_at: now() + r.expires_in,
        scope: r.scope.unwrap_or_default(),
        channel_id: None,
        channel_title: None,
    })
}

/// A new access token for `t` (the refresh token stays).
pub fn refresh(
    http: &Http,
    ep: &Endpoints,
    client: &ClientSecret,
    t: &mut Token,
) -> Result<(), YtError> {
    let r = post_token(
        http,
        ep,
        &[
            ("client_id", &client.client_id),
            ("client_secret", &client.client_secret),
            ("refresh_token", &t.refresh_token),
            ("grant_type", "refresh_token"),
        ],
    )
    .map_err(|e| match e {
        YtError::Status { status: 400, .. } | YtError::Status { status: 401, .. } => {
            YtError::Invalid(format!(
                "the YouTube sign-in no longer works ({e}); run `vodsmith youtube connect` again"
            ))
        }
        e => e,
    })?;
    t.access_token = r.access_token;
    t.expires_at = now() + r.expires_in;
    if let Some(rt) = r.refresh_token.filter(|x| !x.is_empty()) {
        t.refresh_token = rt;
    }
    Ok(())
}

/// The signed-in session: the client and the token file.
#[derive(Clone, Debug)]
pub struct Auth {
    pub ep: Endpoints,
    pub client: ClientSecret,
    pub token_path: std::path::PathBuf,
}

impl Auth {
    /// From the config files; `NotConnected` without a client or a token.
    pub fn from_files(files: &Files, ep: Endpoints) -> Result<Auth, YtError> {
        let client = load_client(&files.client)?;
        if load_token(&files.token).is_none() {
            return Err(YtError::NotConnected {
                client: files.client.display().to_string(),
            });
        }
        Ok(Auth {
            ep,
            client,
            token_path: files.token.clone(),
        })
    }

    /// A valid access token, refreshed (and saved) when it has under a
    /// minute left. `force` refreshes anyway (after a 401).
    pub fn access_token(&self, http: &Http, force: bool) -> Result<String, YtError> {
        let mut t = load_token(&self.token_path).ok_or_else(|| YtError::NotConnected {
            client: String::new(),
        })?;
        if force || t.access_token.is_empty() || t.expires_at <= now() + 60 {
            refresh(http, &self.ep, &self.client, &mut t)?;
            save_token(&self.token_path, &t)?;
        }
        Ok(t.access_token)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_reply_page_escapes_what_came_in_the_query() {
        assert_eq!(
            super::html_escape("Google said: <script>alert('x')</script> & \"y\""),
            "Google said: &lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; &quot;y&quot;"
        );
    }

    use super::*;
    use crate::youtube::fake::{Fake, Reply};

    #[test]
    fn the_challenge_is_the_url_safe_sha256_of_the_verifier() {
        // `printf %s VERIFIER | openssl dgst -sha256 -binary | base64`, made
        // URL safe without padding.
        assert_eq!(
            challenge_of("dBjftJeZ4CVP-mJ92K9eKqtGiO8IMRwQQ5mCi_pMz-s"),
            "P0Ji37sGVnamOFhSsUBIwFZlrd1GICYAlrHrg8fTLhA"
        );
        let p = pkce().unwrap();
        assert_eq!(p.challenge, challenge_of(&p.verifier));
        assert!(p.verifier.len() >= 43, "PKCE wants 43 to 128 characters");
    }

    #[test]
    fn the_client_file_is_read_as_google_writes_it() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("c.json");
        std::fs::write(
            &f,
            r#"{"installed":{"client_id":"abc.apps.googleusercontent.com","client_secret":"s3","redirect_uris":["http://localhost"]}}"#,
        )
        .unwrap();
        let c = load_client(&f).unwrap();
        assert_eq!(c.client_id, "abc.apps.googleusercontent.com");
        assert_eq!(c.client_secret, "s3");
        assert!(matches!(
            load_client(&dir.path().join("none.json")),
            Err(YtError::NotConnected { .. })
        ));
    }

    #[test]
    fn signing_in_trades_the_code_and_keeps_the_token_private() {
        let fake = Fake::start(|req| {
            assert_eq!(req.path, "/token");
            let form: Vec<(String, String)> = url::form_urlencoded::parse(&req.body)
                .map(|(a, b)| (a.into_owned(), b.into_owned()))
                .collect();
            let get = |k: &str| form.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
            assert_eq!(get("code").as_deref(), Some("the-code"));
            assert_eq!(get("grant_type").as_deref(), Some("authorization_code"));
            assert!(get("code_verifier").is_some());
            Reply::json(
                200,
                r#"{"access_token":"at1","expires_in":3599,"refresh_token":"rt1","scope":"s"}"#,
            )
        });
        let ep = fake.endpoints();
        let client = ClientSecret {
            client_id: "id".into(),
            client_secret: "secret".into(),
        };
        let login = begin(&ep, &client).unwrap();
        assert!(login.url.contains("code_challenge_method=S256"));
        assert!(login.url.contains("access_type=offline"));
        let state = url::Url::parse(&login.url)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        let redirect = login.redirect.clone();
        // The browser: a stray request first, then the real one.
        let browser = std::thread::spawn(move || {
            let addr = redirect.trim_start_matches("http://");
            for path in [
                "/favicon.ico".to_string(),
                format!("/?state={state}&code=the-code"),
            ] {
                let mut s = TcpStream::connect(addr).unwrap();
                write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
                let mut out = String::new();
                let _ = std::io::Read::read_to_string(&mut s, &mut out);
            }
        });
        let token = login.finish(&Http::new(), Duration::from_secs(10)).unwrap();
        browser.join().unwrap();
        assert_eq!(token.refresh_token, "rt1");
        assert_eq!(token.access_token, "at1");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("youtube-token.json");
        save_token(&path, &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(load_token(&path), Some(token));
    }

    #[test]
    fn an_expiring_token_is_refreshed_and_saved() {
        let fake = Fake::start(|req| {
            assert!(String::from_utf8_lossy(&req.body).contains("grant_type=refresh_token"));
            Reply::json(200, r#"{"access_token":"fresh","expires_in":3600}"#)
        });
        let dir = tempfile::tempdir().unwrap();
        let files = Files::in_dir(dir.path());
        std::fs::write(
            &files.client,
            r#"{"installed":{"client_id":"id","client_secret":"s"}}"#,
        )
        .unwrap();
        save_token(
            &files.token,
            &Token {
                refresh_token: "rt".into(),
                access_token: "stale".into(),
                expires_at: now() + 10,
                ..Token::default()
            },
        )
        .unwrap();
        let auth = Auth::from_files(&files, fake.endpoints()).unwrap();
        let http = Http::new();
        assert_eq!(auth.access_token(&http, false).unwrap(), "fresh");
        let saved = load_token(&files.token).unwrap();
        assert_eq!(saved.refresh_token, "rt", "the refresh token stays");
        assert!(saved.expires_at > now() + 3000);
        // Still fresh: no second call.
        assert_eq!(auth.access_token(&http, false).unwrap(), "fresh");
        assert_eq!(fake.count(), 1);
    }
}
