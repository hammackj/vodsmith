//! Updating the AppImage in place from the GitHub releases.
//!
//! - [`appimage_path`]: whether this process runs from the AppImage (the
//!   AppImage runtime sets `$APPIMAGE`, its `AppRun` sets
//!   `$VODSMITH_APPDIR`), and the `.AppImage` file it runs from.
//! - [`latest_release`]: the newest published release (GitHub's
//!   `/releases/latest` leaves out drafts and prereleases).
//! - [`decide`]: whether that release is newer than this build, and its
//!   `VODsmith-<ver>-x86_64.AppImage` and `.sha256` assets.
//! - [`download_and_install`]: downloads the AppImage next to the running
//!   one, checks its SHA-256 and renames it over the old file. Replacing the
//!   running AppImage is safe: its mounted squashfs keeps the old inode open
//!   until the process exits, and the next start runs the new file.
//!
//! Every call blocks: run them on a thread of their own, never on the UI
//! thread or the async runtime.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The HTTP client the calls take.
pub use reqwest::blocking::Client as Http;

/// The newest published release.
pub const LATEST_URL: &str = "https://api.github.com/repos/hammackj/vodsmith/releases/latest";

/// This build's version (`0.1.0`).
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The asset name's start: `VODsmith-0.2.0-x86_64.AppImage`.
const ASSET_PREFIX: &str = "VODsmith-";

/// Which AppImage a release offers this build: each release has one per
/// flavor, and an update stays on the flavor that is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Flavor {
    /// `VODsmith-<ver>-x86_64.AppImage`: transcription on the CPU.
    Cpu,
    /// `VODsmith-<ver>-x86_64-cuda.AppImage`: transcription on the GPU
    /// (the `transcribe-cuda` build; needs the host's CUDA runtime).
    Cuda,
}

impl Flavor {
    /// The end of this flavor's asset name.
    pub fn suffix(self) -> &'static str {
        match self {
            Flavor::Cpu => "-x86_64.AppImage",
            Flavor::Cuda => "-x86_64-cuda.AppImage",
        }
    }

    /// Whether `name` is a VODsmith AppImage of this flavor (and not of
    /// the other: `-x86_64.AppImage` is not the end of a `-cuda` name, and
    /// the CPU name's version part may not end in `-cuda`).
    pub fn matches(self, name: &str) -> bool {
        let Some(rest) = name.strip_prefix(ASSET_PREFIX) else {
            return false;
        };
        let Some(version) = rest.strip_suffix(self.suffix()) else {
            return false;
        };
        !version.is_empty()
            && !version.contains('/')
            && !(self == Flavor::Cpu && version.ends_with("-x86_64-cuda"))
    }
}
/// Where the download goes before it replaces the AppImage, by version.
const PART_PREFIX: &str = ".VODsmith-update-";
const PART_SUFFIX: &str = ".part";

/// Why a check or an update failed.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("cannot reach GitHub: {0}")]
    Http(String),
    #[error("GitHub answered {status} for {url}")]
    Status { status: u16, url: String },
    #[error("{0}")]
    Invalid(String),
    #[error(
        "cannot update {}: its folder {} is not writable ({reason}); move the AppImage to a folder you own, such as ~/Applications",
        appimage.display(),
        dir.display()
    )]
    NotWritable {
        appimage: PathBuf,
        dir: PathBuf,
        reason: String,
    },
    #[error("the download of {name} does not match its checksum (want {want}, got {got})")]
    Checksum {
        name: String,
        want: String,
        got: String,
    },
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl UpdateError {
    fn io(path: &Path, source: std::io::Error) -> Self {
        UpdateError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

fn http_err(e: reqwest::Error) -> UpdateError {
    UpdateError::Http(e.to_string())
}

/// A GitHub release, as much of it as the updater reads.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Release {
    pub tag_name: String,
    pub html_url: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// One file of a release.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}

/// A release newer than this build, with what to download.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Update {
    /// `0.2.0` (the tag without its `v`).
    pub version: String,
    /// The release page (its notes).
    pub notes_url: String,
    /// `VODsmith-0.2.0-x86_64.AppImage`.
    pub appimage: Asset,
    /// `VODsmith-0.2.0-x86_64.AppImage.sha256`.
    pub sha256: Asset,
}

/// A release version: `vX.Y.Z` or `X.Y.Z`. Anything else (a prerelease
/// suffix, a missing part) is not a version the updater installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let mut parts = s.split('.');
        let mut next = || -> Option<u64> {
            let p = parts.next()?;
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse().ok()
        };
        let v = Version(next()?, next()?, next()?);
        parts.next().is_none().then_some(v)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The `.AppImage` file this process runs from: `$APPIMAGE` when the
/// AppImage's own `AppRun` started it (`$VODSMITH_APPDIR` set) and the file
/// is there. `None` for every other build (cargo, a package).
pub fn appimage_path() -> Option<PathBuf> {
    appimage_from(
        std::env::var_os("APPIMAGE"),
        std::env::var_os("VODSMITH_APPDIR"),
    )
}

/// [`appimage_path`] from the two variables' values.
pub fn appimage_from(appimage: Option<OsString>, appdir: Option<OsString>) -> Option<PathBuf> {
    appdir.filter(|d| !d.is_empty())?;
    let path = PathBuf::from(appimage.filter(|p| !p.is_empty())?);
    (path.is_absolute() && path.is_file()).then_some(path)
}

/// The HTTP client for the update calls: a VODsmith User-Agent (GitHub
/// refuses requests without one) and a timeout on each read, so a stalled
/// download fails instead of hanging, while a slow one can take as long
/// as it needs.
pub fn http() -> Result<Http, UpdateError> {
    Http::builder()
        .user_agent(concat!("VODsmith/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(http_err)
}

/// The newest published release of VODsmith.
pub fn latest_release(http: &Http) -> Result<Release, UpdateError> {
    let r = http
        .get(LATEST_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(http_err)?;
    let status = r.status();
    if !status.is_success() {
        return Err(UpdateError::Status {
            status: status.as_u16(),
            url: LATEST_URL.into(),
        });
    }
    r.json()
        .map_err(|e| UpdateError::Invalid(format!("GitHub's release answer cannot be read: {e}")))
}

/// Whether `release` updates a build at version `current` of `flavor`:
/// `Ok(None)` when
/// it is not newer (or a draft, a prerelease, a tag that is not `vX.Y.Z`),
/// `Ok(Some)` with its AppImage and checksum when it is, and an error when
/// it is newer but has no x86_64 AppImage and `.sha256` to install.
pub fn decide(
    release: &Release,
    current: &str,
    flavor: Flavor,
) -> Result<Option<Update>, UpdateError> {
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let Some(new) = Version::parse(&release.tag_name) else {
        return Ok(None);
    };
    let Some(cur) = Version::parse(current) else {
        return Err(UpdateError::Invalid(format!(
            "this build's version {current:?} is not X.Y.Z"
        )));
    };
    if new <= cur {
        return Ok(None);
    }
    // The release's own version's file first, else any of this flavor.
    let exact = format!("{ASSET_PREFIX}{new}{}", flavor.suffix());
    let image = release
        .assets
        .iter()
        .find(|a| a.name == exact)
        .or_else(|| release.assets.iter().find(|a| flavor.matches(&a.name)))
        .ok_or_else(|| {
            UpdateError::Invalid(format!(
                "release {} has no {exact} to install",
                release.tag_name
            ))
        })?;
    let sum_name = format!("{}.sha256", image.name);
    let sum = release
        .assets
        .iter()
        .find(|a| a.name == sum_name)
        .ok_or_else(|| {
            UpdateError::Invalid(format!(
                "release {} has no {sum_name} to check the download with",
                release.tag_name
            ))
        })?;
    Ok(Some(Update {
        version: new.to_string(),
        notes_url: release.html_url.clone(),
        appimage: image.clone(),
        sha256: sum.clone(),
    }))
}

/// The hex digest in a `sha256sum` line for `name`: `<hex>  <name>` (or
/// `<hex> *<name>`, or the digest alone). A line naming another file is an
/// error.
pub fn parse_sha256(text: &str, name: &str) -> Result<String, UpdateError> {
    let bad = || UpdateError::Invalid(format!("{name}.sha256 is not a sha256sum line"));
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(bad)?;
    let mut fields = line.split_whitespace();
    let hex = fields.next().ok_or_else(bad)?.to_ascii_lowercase();
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    if let Some(file) = fields.next() {
        let file = file.trim_start_matches('*');
        let base = Path::new(file).file_name().and_then(|f| f.to_str());
        if base != Some(name) {
            return Err(UpdateError::Invalid(format!(
                "{name}.sha256 is the checksum of {file}, not {name}"
            )));
        }
    }
    Ok(hex)
}

/// Where the download of `version` goes: beside the AppImage, so the
/// rename over it stays on one file system.
pub fn part_path(appimage: &Path, version: &str) -> Option<PathBuf> {
    Some(
        appimage
            .parent()?
            .join(format!("{PART_PREFIX}{version}{PART_SUFFIX}")),
    )
}

/// Downloads `update`'s AppImage beside `appimage`, checks it against the
/// release's `.sha256`, and renames it over `appimage`. `progress` gets
/// `(bytes so far, total)` as the download goes. Nothing is left behind on
/// an error; the AppImage is only replaced by a complete, checked file.
pub fn download_and_install(
    http: &Http,
    update: &Update,
    appimage: &Path,
    progress: &dyn Fn(u64, u64),
) -> Result<(), UpdateError> {
    let target = std::fs::canonicalize(appimage).map_err(|e| UpdateError::io(appimage, e))?;
    let sums = get(http, &update.sha256.browser_download_url)?
        .text()
        .map_err(http_err)?;
    let want = parse_sha256(&sums, &update.appimage.name)?;
    let body = get(http, &update.appimage.browser_download_url)?;
    let total = body
        .content_length()
        .filter(|n| *n > 0)
        .unwrap_or(update.appimage.size);
    install_from(
        body,
        &update.version,
        &update.appimage.name,
        &want,
        total,
        &target,
        progress,
    )
}

fn get(http: &Http, url: &str) -> Result<reqwest::blocking::Response, UpdateError> {
    let r = http.get(url).send().map_err(http_err)?;
    if !r.status().is_success() {
        return Err(UpdateError::Status {
            status: r.status().as_u16(),
            url: url.to_string(),
        });
    }
    Ok(r)
}

/// Removes the part file unless the install got as far as the rename.
struct PartGuard<'a> {
    path: &'a Path,
    armed: bool,
}

impl Drop for PartGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(self.path);
        }
    }
}

/// The install from a download `body` (the network half is
/// [`download_and_install`]): write it to the part file, check its
/// SHA-256 (`want`, lowercase hex) and size, give it the old file's
/// permissions (0755 if they cannot be read), fsync it and rename it over
/// `target`.
pub fn install_from(
    mut body: impl Read,
    version: &str,
    name: &str,
    want: &str,
    total: u64,
    target: &Path,
    progress: &dyn Fn(u64, u64),
) -> Result<(), UpdateError> {
    use std::os::unix::fs::PermissionsExt;

    let dir = target
        .parent()
        .ok_or_else(|| UpdateError::Invalid(format!("{} has no folder", target.display())))?;
    let part = part_path(target, version)
        .ok_or_else(|| UpdateError::Invalid(format!("{} has no folder", target.display())))?;
    let mut file = match std::fs::File::create(&part) {
        Ok(f) => f,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            return Err(UpdateError::NotWritable {
                appimage: target.to_path_buf(),
                dir: dir.to_path_buf(),
                reason: e.to_string(),
            });
        }
        Err(e) => return Err(UpdateError::io(&part, e)),
    };
    let mut guard = PartGuard {
        path: &part,
        armed: true,
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done: u64 = 0;
    progress(0, total);
    loop {
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(UpdateError::Http(format!("the download stopped: {e}"))),
        };
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|e| UpdateError::io(&part, e))?;
        done += n as u64;
        progress(done, total);
    }
    let got: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != want.to_ascii_lowercase() {
        return Err(UpdateError::Checksum {
            name: name.to_string(),
            want: want.to_string(),
            got,
        });
    }
    if total > 0 && done != total {
        return Err(UpdateError::Invalid(format!(
            "the download of {name} has {done} bytes, {total} expected"
        )));
    }
    let mode = std::fs::metadata(target)
        .map(|m| m.permissions().mode() & 0o7777)
        .unwrap_or(0o755)
        // It has to stay runnable whatever the old file was.
        | 0o500;
    file.set_permissions(std::fs::Permissions::from_mode(mode))
        .map_err(|e| UpdateError::io(&part, e))?;
    file.sync_all().map_err(|e| UpdateError::io(&part, e))?;
    drop(file);
    std::fs::rename(&part, target).map_err(|e| UpdateError::io(target, e))?;
    guard.armed = false;
    // The rename itself is durable once the folder is synced.
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trimmed `/releases/latest` answer.
    fn release_json(tag: &str, assets: &[&str]) -> String {
        let assets: Vec<String> = assets
            .iter()
            .map(|n| {
                format!(
                    r#"{{"name":"{n}","browser_download_url":"https://github.com/hammackj/vodsmith/releases/download/{tag}/{n}","size":1234,"content_type":"application/octet-stream"}}"#
                )
            })
            .collect();
        format!(
            r#"{{"url":"https://api.github.com/repos/hammackj/vodsmith/releases/1","html_url":"https://github.com/hammackj/vodsmith/releases/tag/{tag}","tag_name":"{tag}","name":"VODsmith {tag}","draft":false,"prerelease":false,"assets":[{}]}}"#,
            assets.join(",")
        )
    }

    fn release(tag: &str, assets: &[&str]) -> Release {
        serde_json::from_str(&release_json(tag, assets)).unwrap()
    }

    const FULL: &[&str] = &[
        "VODsmith-0.2.0-x86_64.AppImage.zsync",
        "VODsmith-0.2.0-x86_64.AppImage",
        "VODsmith-0.2.0-x86_64.AppImage.sha256",
    ];

    #[test]
    fn versions_parse_and_order() {
        assert_eq!(Version::parse("v0.2.0"), Some(Version(0, 2, 0)));
        assert_eq!(Version::parse("1.10.3"), Some(Version(1, 10, 3)));
        assert!(Version::parse("v0.10.0") > Version::parse("v0.9.9"));
        for bad in [
            "",
            "v",
            "v1.2",
            "v1.2.3.4",
            "v1.2.3-rc1",
            "1.x.0",
            "nightly",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_newer_release_picks_its_appimage_and_checksum() {
        let u = decide(&release("v0.2.0", FULL), "0.1.0", Flavor::Cpu)
            .unwrap()
            .unwrap();
        assert_eq!(u.version, "0.2.0");
        assert_eq!(
            u.notes_url,
            "https://github.com/hammackj/vodsmith/releases/tag/v0.2.0"
        );
        assert_eq!(u.appimage.name, "VODsmith-0.2.0-x86_64.AppImage");
        assert_eq!(u.appimage.size, 1234);
        assert!(
            u.appimage
                .browser_download_url
                .ends_with("/v0.2.0/VODsmith-0.2.0-x86_64.AppImage")
        );
        assert_eq!(u.sha256.name, "VODsmith-0.2.0-x86_64.AppImage.sha256");
    }

    #[test]
    fn the_same_or_an_older_release_is_no_update() {
        assert_eq!(
            decide(&release("v0.1.0", FULL), "0.1.0", Flavor::Cpu).unwrap(),
            None
        );
        assert_eq!(
            decide(&release("v0.0.9", FULL), "0.1.0", Flavor::Cpu).unwrap(),
            None
        );
        // Not a release version: left alone.
        assert_eq!(
            decide(&release("v0.2.0-rc1", FULL), "0.1.0", Flavor::Cpu).unwrap(),
            None
        );
        assert_eq!(
            decide(&release("nightly", FULL), "0.1.0", Flavor::Cpu).unwrap(),
            None
        );
    }

    #[test]
    fn drafts_and_prereleases_are_skipped() {
        let mut r = release("v0.2.0", FULL);
        r.prerelease = true;
        assert_eq!(decide(&r, "0.1.0", Flavor::Cpu).unwrap(), None);
        let mut r = release("v0.2.0", FULL);
        r.draft = true;
        assert_eq!(decide(&r, "0.1.0", Flavor::Cpu).unwrap(), None);
    }

    #[test]
    fn a_newer_release_without_its_files_says_what_is_missing() {
        let e = decide(&release("v0.2.0", &["source.tar.gz"]), "0.1.0", Flavor::Cpu).unwrap_err();
        assert!(
            e.to_string().contains("VODsmith-0.2.0-x86_64.AppImage"),
            "{e}"
        );
        let e = decide(
            &release("v0.2.0", &["VODsmith-0.2.0-x86_64.AppImage"]),
            "0.1.0",
            Flavor::Cpu,
        )
        .unwrap_err();
        assert!(e.to_string().contains(".sha256"), "{e}");
        // Other architectures and the zsync file are not the AppImage.
        let e = decide(
            &release(
                "v0.2.0",
                &[
                    "VODsmith-0.2.0-aarch64.AppImage",
                    "VODsmith-0.2.0-x86_64.AppImage.zsync",
                ],
            ),
            "0.1.0",
            Flavor::Cpu,
        )
        .unwrap_err();
        assert!(e.to_string().contains("no VODsmith-0.2.0"), "{e}");
    }

    /// Both flavors in one release, as the release workflow publishes them.
    const BOTH: &[&str] = &[
        "VODsmith-0.2.0-x86_64-cuda.AppImage",
        "VODsmith-0.2.0-x86_64-cuda.AppImage.sha256",
        "VODsmith-0.2.0-x86_64-cuda.AppImage.zsync",
        "VODsmith-0.2.0-x86_64.AppImage",
        "VODsmith-0.2.0-x86_64.AppImage.sha256",
        "VODsmith-0.2.0-x86_64.AppImage.zsync",
    ];

    #[test]
    fn each_flavor_updates_to_its_own_appimage() {
        let r = release("v0.2.0", BOTH);
        let cpu = decide(&r, "0.1.0", Flavor::Cpu).unwrap().unwrap();
        assert_eq!(cpu.appimage.name, "VODsmith-0.2.0-x86_64.AppImage");
        assert_eq!(cpu.sha256.name, "VODsmith-0.2.0-x86_64.AppImage.sha256");
        let cuda = decide(&r, "0.1.0", Flavor::Cuda).unwrap().unwrap();
        assert_eq!(cuda.appimage.name, "VODsmith-0.2.0-x86_64-cuda.AppImage");
        assert_eq!(
            cuda.sha256.name,
            "VODsmith-0.2.0-x86_64-cuda.AppImage.sha256"
        );
    }

    #[test]
    fn a_flavor_never_takes_the_other_ones_file() {
        // Only the CUDA file: the CPU build has nothing to install, and the
        // other way round.
        let cuda_only = release(
            "v0.2.0",
            &[
                "VODsmith-0.2.0-x86_64-cuda.AppImage",
                "VODsmith-0.2.0-x86_64-cuda.AppImage.sha256",
            ],
        );
        assert!(decide(&cuda_only, "0.1.0", Flavor::Cpu).is_err());
        let cpu_only = release(
            "v0.2.0",
            &[
                "VODsmith-0.2.0-x86_64.AppImage",
                "VODsmith-0.2.0-x86_64.AppImage.sha256",
            ],
        );
        let e = decide(&cpu_only, "0.1.0", Flavor::Cuda).unwrap_err();
        assert!(e.to_string().contains("x86_64-cuda.AppImage"), "{e}");
        for (name, cpu, cuda) in [
            ("VODsmith-0.2.0-x86_64.AppImage", true, false),
            ("VODsmith-0.2.0-x86_64-cuda.AppImage", false, true),
            ("VODsmith-0.2.0-x86_64-cuda.AppImage.sha256", false, false),
            ("VODsmith-0.2.0-x86_64.AppImage.zsync", false, false),
            ("VODsmith--x86_64.AppImage", false, false),
            ("Other-0.2.0-x86_64.AppImage", false, false),
        ] {
            assert_eq!(Flavor::Cpu.matches(name), cpu, "{name}");
            assert_eq!(Flavor::Cuda.matches(name), cuda, "{name}");
        }
    }

    #[test]
    fn an_appimage_named_for_another_version_still_matches() {
        let u = decide(
            &release(
                "v0.3.0",
                &[
                    "VODsmith-0.3.0rc-x86_64.AppImage",
                    "VODsmith-0.3.0rc-x86_64.AppImage.sha256",
                ],
            ),
            "0.2.0",
            Flavor::Cpu,
        )
        .unwrap()
        .unwrap();
        assert_eq!(u.appimage.name, "VODsmith-0.3.0rc-x86_64.AppImage");
    }

    #[test]
    fn unknown_fields_and_missing_flags_parse() {
        let r: Release = serde_json::from_str(
            r#"{"tag_name":"v1.0.0","html_url":"https://x","assets":[],"extra":{"a":1}}"#,
        )
        .unwrap();
        assert!(!r.draft && !r.prerelease);
    }

    #[test]
    fn sha256sum_lines_parse() {
        let hex = "a".repeat(64);
        let n = "VODsmith-0.2.0-x86_64.AppImage";
        assert_eq!(parse_sha256(&format!("{hex}  {n}\n"), n).unwrap(), hex);
        assert_eq!(parse_sha256(&format!("{hex} *{n}\n"), n).unwrap(), hex);
        assert_eq!(parse_sha256(&format!("\n{hex}\n"), n).unwrap(), hex);
        assert_eq!(
            parse_sha256(&format!("{}  {n}", "A".repeat(64)), n).unwrap(),
            hex
        );
        assert!(parse_sha256(&format!("{hex}  other.AppImage"), n).is_err());
        assert!(parse_sha256("abc  x", n).is_err());
        assert!(parse_sha256("", n).is_err());
    }

    #[test]
    fn the_appimage_is_found_only_when_both_variables_are_set() {
        let t = tempfile::tempdir().unwrap();
        let img = t.path().join("VODsmith.AppImage");
        std::fs::write(&img, b"x").unwrap();
        let some = |s: &Path| Some(s.as_os_str().to_owned());
        assert_eq!(
            appimage_from(some(&img), some(Path::new("/tmp/.mount_x"))),
            Some(img.clone())
        );
        assert_eq!(appimage_from(some(&img), None), None, "no AppRun");
        assert_eq!(appimage_from(None, some(t.path())), None);
        assert_eq!(appimage_from(Some("".into()), some(t.path())), None);
        let gone = t.path().join("gone.AppImage");
        assert_eq!(appimage_from(some(&gone), some(t.path())), None);
        assert_eq!(
            appimage_from(Some("rel.AppImage".into()), some(t.path())),
            None
        );
    }

    fn digest(b: &[u8]) -> String {
        Sha256::digest(b)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn install_replaces_the_appimage_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let img = t.path().join("VODsmith.AppImage");
        std::fs::write(&img, b"old").unwrap();
        std::fs::set_permissions(&img, std::fs::Permissions::from_mode(0o750)).unwrap();
        let new = vec![7u8; 600_000];
        let seen = std::cell::RefCell::new(Vec::new());
        install_from(
            std::io::Cursor::new(new.clone()),
            "0.2.0",
            "VODsmith-0.2.0-x86_64.AppImage",
            &digest(&new),
            new.len() as u64,
            &img,
            &|done, total| seen.borrow_mut().push((done, total)),
        )
        .unwrap();
        assert_eq!(std::fs::read(&img).unwrap(), new);
        let mode = std::fs::metadata(&img).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);
        assert_eq!(
            entries(t.path()),
            ["VODsmith.AppImage"],
            "no part file left"
        );
        let seen = seen.into_inner();
        assert_eq!(seen.first(), Some(&(0, 600_000)));
        assert_eq!(seen.last(), Some(&(600_000, 600_000)));
    }

    #[test]
    fn a_bad_checksum_or_size_leaves_the_appimage_alone() {
        let t = tempfile::tempdir().unwrap();
        let img = t.path().join("VODsmith.AppImage");
        std::fs::write(&img, b"old").unwrap();
        let e = install_from(
            std::io::Cursor::new(b"new".to_vec()),
            "0.2.0",
            "x.AppImage",
            &"0".repeat(64),
            3,
            &img,
            &|_, _| {},
        )
        .unwrap_err();
        assert!(matches!(e, UpdateError::Checksum { .. }), "{e}");
        let e = install_from(
            std::io::Cursor::new(b"new".to_vec()),
            "0.2.0",
            "x.AppImage",
            &digest(b"new"),
            4,
            &img,
            &|_, _| {},
        )
        .unwrap_err();
        assert!(e.to_string().contains("4 expected"), "{e}");
        assert_eq!(std::fs::read(&img).unwrap(), b"old");
        assert_eq!(entries(t.path()), ["VODsmith.AppImage"]);
    }

    #[test]
    fn a_failed_download_removes_its_part_file() {
        struct Broken(usize);
        impl Read for Broken {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0 == 0 {
                    return Err(std::io::Error::other("connection reset"));
                }
                self.0 -= 1;
                buf[0] = 1;
                Ok(1)
            }
        }
        let t = tempfile::tempdir().unwrap();
        let img = t.path().join("VODsmith.AppImage");
        std::fs::write(&img, b"old").unwrap();
        let e = install_from(
            Broken(5),
            "0.2.0",
            "x",
            &"0".repeat(64),
            0,
            &img,
            &|_, _| {},
        )
        .unwrap_err();
        assert!(e.to_string().contains("connection reset"), "{e}");
        assert_eq!(entries(t.path()), ["VODsmith.AppImage"]);
        assert_eq!(std::fs::read(&img).unwrap(), b"old");
    }

    #[test]
    fn an_unwritable_folder_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("ro");
        std::fs::create_dir(&dir).unwrap();
        let img = dir.join("VODsmith.AppImage");
        std::fs::write(&img, b"old").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        // Root can write anywhere: nothing to check then.
        let writable = std::fs::File::create(dir.join("probe")).is_ok();
        let r = install_from(
            std::io::Cursor::new(b"new".to_vec()),
            "0.2.0",
            "x",
            &digest(b"new"),
            3,
            &img,
            &|_, _| {},
        );
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        if writable {
            return;
        }
        let e = r.unwrap_err();
        assert!(matches!(e, UpdateError::NotWritable { .. }), "{e}");
        assert!(e.to_string().contains("not writable"), "{e}");
        assert_eq!(std::fs::read(&img).unwrap(), b"old");
    }

    #[test]
    fn the_part_file_sits_beside_the_appimage() {
        assert_eq!(
            part_path(Path::new("/home/u/Applications/VODsmith.AppImage"), "0.2.0"),
            Some(PathBuf::from(
                "/home/u/Applications/.VODsmith-update-0.2.0.part"
            ))
        );
    }
}
