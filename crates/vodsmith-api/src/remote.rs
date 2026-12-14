//! A minimal HTTP/1.1 client for `127.0.0.1`: how `vodsmith mcp`
//! reaches the running app's API. One request per connection
//! (`Connection: close`), no TLS, no redirects; the server always answers with
//! a `Content-Length` JSON body.

use std::path::PathBuf;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Answers slower than this are treated as a dead app.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(60);
/// For requests that wait for background jobs (proxies of long recordings).
pub(crate) const LONG_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);
/// The largest answer read from the app; anything longer is refused rather
/// than buffered (the biggest real ones, transcripts, are a few MB).
const MAX_RESPONSE: u64 = 64 * 1024 * 1024;

pub(crate) struct Remote {
    target: Target,
}

#[derive(Clone)]
enum Target {
    /// One app on one port.
    Fixed { port: u16, token: String },
    /// Whatever episode the running editor has open now (the live file).
    Follow(PathBuf),
}

impl Remote {
    pub(crate) fn new(port: u16, token: String) -> Remote {
        Remote {
            target: Target::Fixed { port, token },
        }
    }

    /// Follows the editor through its live file, one lookup per call.
    pub(crate) fn follow(live_file: PathBuf) -> Remote {
        Remote {
            target: Target::Follow(live_file),
        }
    }

    /// Whether this follows the editor (rather than one fixed app).
    pub(crate) fn follows(&self) -> bool {
        matches!(self.target, Target::Follow(_))
    }

    /// The episode the followed editor has open now, if any. The live file
    /// is read on the blocking pool.
    pub(crate) async fn followed_episode(&self) -> Option<PathBuf> {
        match &self.target {
            Target::Follow(path) => {
                let path = path.clone();
                tokio::task::spawn_blocking(move || crate::live::read_live(&path))
                    .await
                    .ok()
                    .flatten()
                    .map(|i| i.episode_dir)
            }
            Target::Fixed { .. } => None,
        }
    }

    /// Port, token and (when following) the episode folder for this call.
    /// The live and token files are read on the blocking pool.
    async fn resolve(&self) -> Result<(u16, String, Option<PathBuf>), String> {
        let target = self.target.clone();
        tokio::task::spawn_blocking(move || resolve(&target))
            .await
            .map_err(|e| e.to_string())?
    }

    /// `GET` sends `params` (a JSON object of scalars) as the query string,
    /// anything else as the JSON body. Returns the status and the parsed
    /// envelope, or a message if the app could not be reached.
    pub(crate) async fn call(
        &self,
        method: Method,
        path: &str,
        params: &impl Serialize,
    ) -> Result<(StatusCode, serde_json::Value), String> {
        self.call_for(method, path, params, TIMEOUT).await
    }

    /// [`call`](Self::call) with its own limit on the wait for the answer.
    pub(crate) async fn call_for(
        &self,
        method: Method,
        path: &str,
        params: &impl Serialize,
        timeout: Duration,
    ) -> Result<(StatusCode, serde_json::Value), String> {
        let (port, token, episode) = self.resolve().await?;
        let params = serde_json::to_value(params).map_err(|e| e.to_string())?;
        let (target, body) = if method == Method::GET {
            (format!("{path}{}", query_string(&params)), String::new())
        } else {
            (path.to_string(), params.to_string())
        };
        let req = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            port,
            token,
            body.len()
        );
        let raw = tokio::time::timeout(timeout, round_trip(port, req.as_bytes()))
            .await
            .map_err(|_| "the VODsmith app did not answer in time".to_string())?
            .map_err(|e| format!("cannot reach the VODsmith app on port {port}: {e}"))?;
        let (status, mut body) = parse_response(&raw)?;
        // Following the editor: say which episode answered.
        if let (Some(dir), Some(o)) = (episode, body.as_object_mut()) {
            o.insert("episode".into(), dir.display().to_string().into());
        }
        Ok((status, body))
    }
}

fn resolve(target: &Target) -> Result<(u16, String, Option<PathBuf>), String> {
    match target {
        Target::Fixed { port, token } => Ok((*port, token.clone(), None)),
        Target::Follow(path) => {
            let info = crate::live::read_live(path)
                .ok_or_else(|| crate::live::LiveError::NotRunning.to_string())?;
            let token = std::fs::read_to_string(&info.token_path).map_err(|e| {
                crate::live::LiveError::Token(info.token_path.clone(), e).to_string()
            })?;
            Ok((info.port, token.trim().to_string(), Some(info.episode_dir)))
        }
    }
}

async fn round_trip(port: u16, req: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    s.write_all(req).await?;
    read_capped(s, MAX_RESPONSE).await
}

/// Reads `r` to the end, failing once it passes `max` bytes.
async fn read_capped(r: impl tokio::io::AsyncRead + Unpin, max: u64) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    r.take(max + 1).read_to_end(&mut out).await?;
    if out.len() as u64 > max {
        return Err(std::io::Error::other(format!(
            "the answer is larger than {} MB",
            max / (1024 * 1024)
        )));
    }
    Ok(out)
}

fn parse_response(raw: &[u8]) -> Result<(StatusCode, serde_json::Value), String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed answer from the VODsmith app")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .and_then(|c| StatusCode::from_u16(c).ok())
        .ok_or("malformed status line from the VODsmith app")?;
    let body = &raw[split + 4..];
    let value = serde_json::from_slice(body)
        .map_err(|e| format!("the VODsmith app answered with {status} and a non-JSON body: {e}"))?;
    Ok((status, value))
}

/// `?k=v&...` for the scalar members of a JSON object (nulls are left out).
fn query_string(params: &serde_json::Value) -> String {
    let Some(map) = params.as_object() else {
        return String::new();
    };
    let pairs: Vec<String> = map
        .iter()
        .filter_map(|(k, v)| {
            let v = match v {
                serde_json::Value::Null => return None,
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            Some(format!("{}={}", encode(k), encode(&v)))
        })
        .collect();
    if pairs.is_empty() {
        String::new()
    } else {
        format!("?{}", pairs.join("&"))
    }
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn query_strings_skip_nulls_and_escape() {
        assert_eq!(query_string(&json!(null)), "");
        assert_eq!(query_string(&json!({"a": null})), "");
        let q = query_string(&json!({"q": "a b&c", "limit": 5}));
        assert!(q.starts_with('?'));
        assert!(q.contains("q=a%20b%26c"));
        assert!(q.contains("limit=5"));
    }

    #[test]
    fn parses_a_response() {
        let raw = b"HTTP/1.1 409 Conflict\r\ncontent-length: 2\r\n\r\n{}";
        let (s, v) = parse_response(raw).unwrap();
        assert_eq!(s, StatusCode::CONFLICT);
        assert_eq!(v, json!({}));
        assert!(parse_response(b"nonsense").is_err());
    }

    #[tokio::test]
    async fn an_oversized_answer_is_refused() {
        let body = [b'x'; 100];
        assert_eq!(read_capped(&body[..], 100).await.unwrap().len(), 100);
        assert!(read_capped(&body[..], 99).await.is_err());
    }
}
