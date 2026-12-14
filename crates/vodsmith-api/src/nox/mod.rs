//! The Nox board sync (the optional `nox` feature): the client,
//! the board's rules, the settings and the sync (what to write when).
//! The rest of VODsmith reaches it through [`crate::hooks`].

pub mod client;
pub mod rules;
pub mod settings;
pub mod sync;
pub mod worker;

use client::{Client, NoxError};
use settings::NoxSettings;

/// The service token (`<config>/nox-token`), when one is set up.
fn token() -> Option<String> {
    let token = std::fs::read_to_string(settings::token_path()?).ok()?;
    let token = token.trim().to_string();
    (!token.is_empty()).then_some(token)
}

/// Whether the sync is set up: a server in the settings and a token.
pub fn configured() -> bool {
    NoxSettings::load().url.is_some() && token().is_some()
}

/// The CA to trust for `url`: the pinned `nox-ca.pem`; none for a plain
/// `http://` server (tests) or with `system_roots`. Without a pinned CA
/// this fails: the token is never sent to a server whose certificate
/// nothing vouches for, and the CA is never fetched behind the user's back.
fn pinned_ca(url: &str, s: &NoxSettings) -> Result<Option<Vec<u8>>, NoxError> {
    if !url.starts_with("https://") {
        return Ok(None);
    }
    let path = settings::ca_path()
        .ok_or_else(|| NoxError::Invalid("cannot find the config directory".into()))?;
    if path.is_file() {
        return std::fs::read(&path)
            .map(Some)
            .map_err(|e| NoxError::Invalid(format!("{}: {e}", path.display())));
    }
    if s.system_roots {
        return Ok(None);
    }
    Err(NoxError::Invalid(format!(
        "no pinned CA for {url} ({} is missing): run `vodsmith nox trust` and check \
         the fingerprint it shows, or set \"system_roots\": true in the nox \
         settings when the server has a public certificate",
        path.display()
    )))
}

/// Connects to the configured board when the sync is set up (a `url` in
/// the `nox` settings and a token in `<config>/nox-token`); `None` when it
/// is not (the sync is off).
pub fn connect_default() -> Option<Result<Client, NoxError>> {
    let s = NoxSettings::load();
    let url = s.url.clone()?;
    let token = token()?;
    let run = || -> Result<Client, NoxError> {
        let ca = pinned_ca(&url, &s)?;
        Ok(Client::connect(&url, &token, s.board(), ca.as_deref())?.with_names(s.names.clone()))
    };
    Some(run())
}
