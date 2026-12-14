//! A small Nox REST client for the YouTube board. Blocking: it runs
//! on the sync worker's thread, never on the async runtime.
//!
//! The service token acts as the owner's full Nox user (it cannot be scoped),
//! so this client only ever calls the configured board's routes
//! (`/boards/{board}/…`) and its cards' (`/cards/…`). Every id that goes
//! into a path is checked first ([`check_id`]), so none can step outside
//! those routes. A server with a private CA (Caddy's internal one) is
//! trusted through the pinned `nox-ca.pem` only; the token is never sent on
//! a connection whose certificate was not checked.

use std::path::Path;
use std::time::Duration;

use reqwest::blocking::Client as Http;
use serde::Deserialize;
use serde_json::{Value, json};

use super::settings::Names;

/// Why a call failed.
#[derive(Debug, thiserror::Error)]
pub enum NoxError {
    #[error("Nox: {0}")]
    Http(String),
    #[error("Nox answered {status}: {message}")]
    Status { status: u16, message: String },
    #[error("Nox: {0}")]
    Invalid(String),
}

fn http_err(e: reqwest::Error) -> NoxError {
    NoxError::Http(e.to_string())
}

/// A response's JSON body (`null` when empty), or the error it reports.
/// A body that is not JSON (a proxy's HTML error page) is kept as text, so
/// a failed call says what came back instead of a JSON parse error.
fn answer(r: reqwest::blocking::Response) -> Result<Value, NoxError> {
    let status = r.status().as_u16();
    let text = r.text().map_err(http_err)?;
    let v: Value = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    };
    if !(200..300).contains(&status) {
        let message = v
            .get("error")
            .and_then(Value::as_str)
            .map_or_else(|| v.to_string(), String::from);
        return Err(NoxError::Status { status, message });
    }
    Ok(v)
}

/// A column of the board.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Column {
    pub id: String,
    pub title: String,
}

/// A card as the sync needs it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Card {
    pub id: String,
    /// `YT-1185`.
    pub reference: String,
    pub title: String,
    pub column: String,
    pub description: String,
    /// As stored: `2026-10-29`, an ISO time, or empty.
    pub due: String,
    pub labels: Vec<String>,
    pub attachments: Vec<(String, String)>,
    /// The cards that depend on this one (an episode's shorts): id, title.
    pub depended_on_by: Vec<(String, String)>,
}

fn card_of(v: &Value, prefix: &str) -> Card {
    let s = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let reference = match v.get("ref").and_then(Value::as_str) {
        Some(r) => r.to_string(),
        None => v
            .get("number")
            .and_then(Value::as_i64)
            .map(|n| format!("{prefix}-{n}"))
            .unwrap_or_default(),
    };
    let names = |k: &str, f: &str| -> Vec<String> {
        v.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get(f).and_then(Value::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    let attachments = v
        .get("attachments")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some((
                        x.get("id")?.as_str()?.to_string(),
                        x.get("name")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    Card {
        id: s("id"),
        reference,
        title: s("title"),
        column: s("columnTitle"),
        description: s("description"),
        due: s("dueDate"),
        labels: names("labels", "name"),
        attachments,
        depended_on_by: v
            .get("dependedOnBy")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        Some((
                            x.get("id")?.as_str()?.to_string(),
                            x.get("title")?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// A connection to one board.
pub struct Client {
    base: String,
    token: String,
    http: Http,
    board: String,
    prefix: String,
    columns: Vec<Column>,
    names: Names,
}

/// The HTTP client: the pinned CA when there is one.
fn http(ca_pem: Option<&[u8]>) -> Result<Http, NoxError> {
    let mut b = Http::builder()
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("VODsmith/", env!("CARGO_PKG_VERSION")));
    if let Some(pem) = ca_pem {
        let cert = reqwest::Certificate::from_pem(pem).map_err(|e| {
            NoxError::Invalid(format!("the pinned CA is not a PEM certificate: {e}"))
        })?;
        b = b.add_root_certificate(cert);
    }
    b.build().map_err(http_err)
}

/// `id` (a card, column, board or attachment id, or a card reference such
/// as `YT-12`) when it is safe to put into a request path: letters, digits,
/// `-` and `_` only.
pub fn check_id(id: &str) -> Result<&str, NoxError> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(id)
    } else {
        Err(NoxError::Invalid(format!("{id:?} is not a Nox id")))
    }
}

/// The DER bytes of the first certificate in `pem`.
fn first_der(pem: &[u8]) -> Result<Vec<u8>, NoxError> {
    use base64::Engine as _;
    let text = std::str::from_utf8(pem)
        .map_err(|_| NoxError::Invalid("the CA certificate is not PEM text".into()))?;
    let begin = "-----BEGIN CERTIFICATE-----";
    let end = "-----END CERTIFICATE-----";
    let a = text
        .find(begin)
        .ok_or_else(|| NoxError::Invalid("no certificate in the PEM".into()))?
        + begin.len();
    let b = text[a..]
        .find(end)
        .ok_or_else(|| NoxError::Invalid("an unfinished certificate in the PEM".into()))?
        + a;
    let b64: String = text[a..b].split_whitespace().collect();
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| NoxError::Invalid(format!("the certificate is not base64: {e}")))
}

/// The SHA-256 fingerprint of the (first) certificate in `pem`, as
/// `openssl x509 -fingerprint -sha256` prints it (`AB:CD:…`).
pub fn fingerprint(pem: &[u8]) -> Result<String, NoxError> {
    use sha2::Digest as _;
    reqwest::Certificate::from_pem(pem)
        .map_err(|e| NoxError::Invalid(format!("the CA certificate is not PEM: {e}")))?;
    let digest = sha2::Sha256::digest(first_der(pem)?);
    Ok(digest
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":"))
}

/// Whether `given` (any case, with or without colons or spaces) is
/// `fingerprint`.
pub fn same_fingerprint(given: &str, fingerprint: &str) -> bool {
    let norm = |s: &str| -> String {
        s.chars()
            .filter(char::is_ascii_hexdigit)
            .map(|c| c.to_ascii_uppercase())
            .collect()
    };
    let g = norm(given);
    g.len() == 64 && g == norm(fingerprint)
}

/// Fetches the server's CA certificate from `base` WITHOUT credentials,
/// over a connection whose certificate is not checked (there is nothing to
/// check it against yet). The caller shows its [`fingerprint`] and pins it
/// only once the user confirmed it. A server that wants sign-in for its CA
/// answers 401: the user gets the CA file another way.
pub fn fetch_ca_unauthenticated(base: &str) -> Result<Vec<u8>, NoxError> {
    // No token on this client, ever: anyone in the path could read it.
    let insecure = Http::builder()
        .timeout(Duration::from_secs(30))
        .danger_accept_invalid_certs(true)
        .build()
        .map_err(http_err)?;
    let r = insecure
        .get(format!("{}/me/ca-certificate", base.trim_end_matches('/')))
        .send()
        .map_err(http_err)?;
    let status = r.status().as_u16();
    let body = r.bytes().map_err(http_err)?;
    if status != 200 {
        return Err(NoxError::Status {
            status,
            message: "the server does not hand out its CA certificate without sign-in".into(),
        });
    }
    fingerprint(&body)?;
    Ok(body.to_vec())
}

/// Pins `pem` (checked to be a certificate) as the server's CA at `to`,
/// readable by the owner only.
pub fn pin_ca(pem: &[u8], to: &Path) -> Result<(), NoxError> {
    fingerprint(pem)?;
    vodsmith_media::library::write_atomic(to, pem).map_err(|e| NoxError::Invalid(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| NoxError::Invalid(format!("{}: {e}", to.display())))?;
    }
    Ok(())
}

impl Client {
    /// Connects to `board` (an id, or a board name such as `YouTube`) at
    /// `base` with `token`, trusting `ca_pem` (none: the system roots, or a
    /// plain `http://` server in tests).
    pub fn connect(
        base: &str,
        token: &str,
        board: &str,
        ca_pem: Option<&[u8]>,
    ) -> Result<Client, NoxError> {
        let mut c = Client {
            base: base.trim_end_matches('/').to_string(),
            token: token.trim().to_string(),
            http: http(ca_pem)?,
            board: board.to_string(),
            prefix: String::new(),
            columns: Vec::new(),
            names: Names::default(),
        };
        let boards = c.get("/boards")?;
        let found = boards
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| {
                b.get("id").and_then(Value::as_str) == Some(board)
                    || b.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.eq_ignore_ascii_case(board))
            })
            .ok_or_else(|| NoxError::Invalid(format!("no board {board:?} on Nox")))?;
        c.board = check_id(found.get("id").and_then(Value::as_str).unwrap_or(board))?.to_string();
        c.prefix = found
            .get("prefix")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        c.columns = serde_json::from_value(c.get(&format!("/boards/{}/columns", c.board))?)
            .map_err(|e| NoxError::Invalid(e.to_string()))?;
        Ok(c)
    }

    /// The board's column and label names (the defaults unless set).
    pub fn with_names(mut self, names: Names) -> Client {
        self.names = names;
        self
    }

    pub fn names(&self) -> &Names {
        &self.names
    }

    pub fn board(&self) -> &str {
        &self.board
    }

    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    fn column_id(&self, title: &str) -> Result<&str, NoxError> {
        self.columns
            .iter()
            .find(|c| c.title.eq_ignore_ascii_case(title))
            .map(|c| c.id.as_str())
            .ok_or_else(|| NoxError::Invalid(format!("the board has no column {title:?}")))
            .and_then(check_id)
    }

    /// Board routes and card routes only (see the module docs); no `..`
    /// or other odd segments.
    fn allowed(&self, path: &str) -> bool {
        let segments_ok = path.split('/').skip(1).all(|seg| check_id(seg).is_ok());
        segments_ok
            && (path == "/boards"
                || path.starts_with(&format!("/boards/{}/", self.board))
                || path.starts_with("/cards/"))
    }

    /// An authenticated request to `path`, which must be one of this
    /// board's routes.
    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> Result<reqwest::blocking::RequestBuilder, NoxError> {
        if !self.allowed(path) {
            return Err(NoxError::Invalid(format!("refusing to call {path}")));
        }
        Ok(self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token))
    }

    fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, NoxError> {
        let mut req = self.request(method, path)?;
        if let Some(b) = body {
            req = req.json(&b);
        }
        answer(req.send().map_err(http_err)?)
    }

    fn get(&self, path: &str) -> Result<Value, NoxError> {
        self.call(reqwest::Method::GET, path, None)
    }

    /// Cards of the board whose title or description holds every word of
    /// `q` (all of them when empty), up to 500.
    pub fn search(&self, q: &str) -> Result<Vec<Card>, NoxError> {
        let path = format!("/boards/{}/cards/search", self.board);
        let r = self
            .request(reqwest::Method::GET, &path)?
            .query(&[("q", q), ("limit", "500")])
            .send()
            .map_err(http_err)?;
        let v = answer(r)?;
        Ok(v.get("cards")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|c| card_of(c, &self.prefix)).collect())
            .unwrap_or_default())
    }

    /// One card, by id or reference.
    pub fn card(&self, id: &str) -> Result<Card, NoxError> {
        let id = check_id(id)?;
        Ok(card_of(&self.get(&format!("/cards/{id}"))?, &self.prefix))
    }

    /// A new card in `column` (a title), labelled like it.
    pub fn create(&self, column: &str, title: &str, due: Option<&str>) -> Result<Card, NoxError> {
        let col = self.column_id(column)?.to_string();
        let mut body = json!({ "title": title, "labels": [column] });
        if let Some(d) = due {
            body["dueDate"] = json!(d);
        }
        let v = self.call(
            reqwest::Method::POST,
            &format!("/boards/{}/columns/{col}/cards", self.board),
            Some(body),
        )?;
        let mut c = card_of(&v, &self.prefix);
        c.column = column.to_string();
        Ok(c)
    }

    /// Changes fields of a card (`title`, `description`, `dueDate`,
    /// `addLabels`, `removeLabels`, `cover`).
    pub fn patch(&self, id: &str, fields: Value) -> Result<(), NoxError> {
        let id = check_id(id)?;
        self.call(
            reqwest::Method::PATCH,
            &format!("/cards/{id}"),
            Some(fields),
        )
        .map(|_| ())
    }

    /// Moves a card to the bottom of `column` (a title) and makes its stage
    /// label that column's.
    pub fn move_to(&self, id: &str, column: &str, stage_labels: &[&str]) -> Result<(), NoxError> {
        let id = check_id(id)?;
        let col = self.column_id(column)?.to_string();
        self.call(
            reqwest::Method::POST,
            &format!("/cards/{id}/move"),
            Some(json!({ "toColumnId": col })),
        )?;
        let remove: Vec<&str> = stage_labels
            .iter()
            .copied()
            .filter(|l| !l.eq_ignore_ascii_case(column))
            .collect();
        self.patch(id, json!({ "addLabels": [column], "removeLabels": remove }))
    }

    /// Labels a card `add` and takes `remove` off it.
    pub fn relabel(&self, id: &str, add: &[&str], remove: &[&str]) -> Result<(), NoxError> {
        self.patch(id, json!({ "addLabels": add, "removeLabels": remove }))
    }

    /// Uploads `file` to a card (an upload ticket, then the bytes); returns
    /// the attachment id.
    pub fn upload(&self, id: &str, file: &Path) -> Result<String, NoxError> {
        let id = check_id(id)?;
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| NoxError::Invalid(format!("{} is not a file", file.display())))?;
        let mime = if name.ends_with(".png") {
            "image/png"
        } else {
            "image/jpeg"
        };
        let ticket = self.call(
            reqwest::Method::POST,
            &format!("/cards/{id}/upload-tickets"),
            Some(json!({ "filename": name, "mimeType": mime })),
        )?;
        let path = ticket
            .get("path")
            .and_then(Value::as_str)
            .filter(|p| p.starts_with("/upload-ticket/"))
            .ok_or_else(|| NoxError::Invalid("no upload ticket path".into()))?;
        let bytes = std::fs::read(file)
            .map_err(|e| NoxError::Invalid(format!("{}: {e}", file.display())))?;
        // The ticket is the credential: no token on the upload itself.
        let r = self
            .http
            .put(format!("{}{path}", self.base))
            .body(bytes)
            .send()
            .map_err(http_err)?;
        answer(r)?
            .get("id")
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(|| NoxError::Invalid("the upload gave no attachment id".into()))
    }

    pub fn delete_attachment(&self, id: &str, attachment: &str) -> Result<(), NoxError> {
        let (id, attachment) = (check_id(id)?, check_id(attachment)?);
        self.call(
            reqwest::Method::DELETE,
            &format!("/cards/{id}/attachments/{attachment}"),
            None,
        )
        .map(|_| ())
    }

    pub fn set_cover(&self, id: &str, attachment: &str) -> Result<(), NoxError> {
        self.patch(
            id,
            json!({ "cover": { "attachmentId": attachment, "size": "normal" } }),
        )
    }

    pub fn comment(&self, id: &str, text: &str) -> Result<(), NoxError> {
        let id = check_id(id)?;
        self.call(
            reqwest::Method::POST,
            &format!("/cards/{id}/comments"),
            Some(json!({ "text": text })),
        )
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway self-signed certificate (`CN=Test CA`).
    const PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBWDCB/qADAgECAhQuI0UehdsRR0JtKtKmKVUEIALobzAKBggqhkjOPQQDAjAS
MRAwDgYDVQQDDAdUZXN0IENBMB4XDTI2MTIwMzIwNTgwOFoXDTM2MTEzMDIwNTgw
OFowEjEQMA4GA1UEAwwHVGVzdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IA
BP/uTJWtG4BuLQcMZVuJBP4wfWEvAQKXTknKtPYK50/jxy2UKj2pTcKI3GOOV493
bjMiaPJcHG5AJNRsJ+BXnlijMjAwMB0GA1UdDgQWBBTBOi3b3KSxUut94tSOJUVF
xYYG1DAPBgNVHRMBAf8EBTADAQH/MAoGCCqGSM49BAMCA0kAMEYCIQCuduXn1+f+
NZ2wQi5/zGAyNcT/pst4veduzQrRq6vLzgIhAOwHFcXB8qRyzDriDSYwdlYkqOz+
5+IFy6aCHLbwsSVK
-----END CERTIFICATE-----
";
    /// `openssl x509 -noout -fingerprint -sha256` of [`PEM`].
    const FP: &str = "2F:FF:10:D5:BD:07:CD:0A:4C:D5:01:1F:D1:2E:3D:B3:2D:F4:6D:95:C3:99:86:0A:21:F0:9B:B2:F4:01:DD:25";

    #[test]
    fn the_fingerprint_is_openssls_and_compares_loosely() {
        assert_eq!(fingerprint(PEM.as_bytes()).unwrap(), FP);
        assert!(same_fingerprint(&FP.replace(':', "").to_lowercase(), FP));
        assert!(same_fingerprint(&FP.replace(':', " "), FP));
        assert!(!same_fingerprint(&FP[..40], FP), "a prefix is not enough");
        assert!(!same_fingerprint("", FP));
        assert!(fingerprint(b"not a certificate").is_err());
    }

    #[test]
    fn a_pinned_ca_is_private() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("nox-ca.pem");
        pin_ca(PEM.as_bytes(), &p).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), PEM.as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(pin_ca(b"junk", &t.path().join("x.pem")).is_err());
    }

    #[test]
    fn ids_cannot_leave_the_boards_routes() {
        assert!(check_id("9wbveta").is_ok());
        assert!(check_id("YT-1185").is_ok());
        for bad in ["", "..", "../boards/X", "a/b", "a?b", "a%2Fb", "a b", "a.b"] {
            assert!(check_id(bad).is_err(), "{bad:?}");
        }
        let c = Client {
            base: "http://127.0.0.1:9".into(),
            token: "t".into(),
            http: http(None).unwrap(),
            board: "b1".into(),
            prefix: "YT".into(),
            columns: vec![Column {
                id: "c1".into(),
                title: "Editing".into(),
            }],
            names: Names::default(),
        };
        assert!(c.allowed("/boards"));
        assert!(c.allowed("/boards/b1/columns"));
        assert!(c.allowed("/cards/abc/comments"));
        assert!(!c.allowed("/cards/../boards/X"));
        assert!(!c.allowed("/boards/b2/columns"));
        assert!(!c.allowed("/me/tokens"));
        // Every id a caller gives is checked before any request.
        for r in [
            c.card("../boards/X").map(|_| ()),
            c.comment("../me", "x"),
            c.patch("a/b", json!({})),
            c.delete_attachment("a", "../../x"),
            c.move_to("..", "Editing", &[]),
        ] {
            assert!(
                matches!(r, Err(NoxError::Invalid(ref m)) if m.contains("not a Nox id")),
                "{r:?}"
            );
        }
    }
}
