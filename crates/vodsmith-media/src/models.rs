//! whisper ggml model registry, locations and download.
//!
//! URLs and SHA-256 sums are the Hugging Face `ggerganov/whisper.cpp` files,
//! recorded in `docs/decisions/0004-whisper.md`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::error::{MediaError, Result};

#[derive(Clone, Copy, Debug)]
pub struct ModelSpec {
    pub name: &'static str,
    pub file: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
}

macro_rules! spec {
    ($name:literal, $size:literal, $sha:literal) => {
        ModelSpec {
            name: $name,
            file: concat!("ggml-", $name, ".bin"),
            url: concat!(
                "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-",
                $name,
                ".bin"
            ),
            sha256: $sha,
            size: $size,
        }
    };
}

pub const MODELS: &[ModelSpec] = &[
    spec!(
        "tiny.en",
        77_704_715,
        "921e4cf8686fdd993dcd081a5da5b6c365bfde1162e72b08d75ac75289920b1f"
    ),
    spec!(
        "small.en",
        487_614_201,
        "c6138d6d58ecc8322097e0f987c32f1be8bb0a18532a3f88f734d1bbf9c41e5d"
    ),
    spec!(
        "medium.en",
        1_533_774_781,
        "cc37e93478338ec7700281a7ac30a10128929eb8f427dda2e865faa8f6da4356"
    ),
    spec!(
        "large-v3-turbo",
        1_624_555_275,
        "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69"
    ),
];

/// Model used when none is chosen (decision 0004).
pub const DEFAULT_MODEL: &str = "medium.en";

pub fn spec(name: &str) -> Option<&'static ModelSpec> {
    MODELS.iter().find(|m| m.name == name)
}

fn unknown(name: &str) -> MediaError {
    let known: Vec<&str> = MODELS.iter().map(|m| m.name).collect();
    MediaError::UnknownModel(format!(
        "unknown whisper model '{name}' (known: {})",
        known.join(", ")
    ))
}

/// `$VODSMITH_MODELS_DIR`, else `~/.local/share/vodsmith/models`.
pub fn models_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("VODSMITH_MODELS_DIR") {
        return Some(PathBuf::from(d));
    }
    crate::dirs::data_dir().map(|d| d.join("models"))
}

/// Path of an installed model: the file must exist and have the expected
/// size (a full checksum is only verified at download time).
pub fn installed_path(name: &str) -> Result<Option<PathBuf>> {
    let spec = spec(name).ok_or_else(|| unknown(name))?;
    let Some(dir) = models_dir() else {
        return Ok(None);
    };
    let p = dir.join(spec.file);
    Ok(match std::fs::metadata(&p) {
        Ok(m) if m.len() == spec.size => Some(p),
        _ => None,
    })
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let io = |e| MediaError::io(path, e);
    let mut f = std::fs::File::open(path).map_err(io)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Downloads model `name` into `dir` with `curl` (resumable), verifies the
/// SHA-256 and renames it into place. Returns the final path; an installed,
/// correctly sized model is verified and reused. `progress` gets 0..1.
pub fn download(
    name: &str,
    dir: &Path,
    cancel: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<PathBuf> {
    let spec = spec(name).ok_or_else(|| unknown(name))?;
    std::fs::create_dir_all(dir).map_err(|e| MediaError::io(dir, e))?;
    let dest = dir.join(spec.file);
    let part = dir.join(format!("{}.part", spec.file));
    if std::fs::metadata(&dest).is_ok_and(|m| m.len() == spec.size)
        && sha256_file(&dest)? == spec.sha256
    {
        progress(1.0);
        return Ok(dest);
    }
    let mut child = Command::new("curl")
        .args(["-fL", "--retry", "3", "-C", "-", "-s", "-o"])
        .arg(&part)
        .arg(spec.url)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| MediaError::Invalid(format!("cannot run curl: {e}")))?;
    loop {
        if cancel() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(MediaError::Cancelled);
        }
        if let Some(status) = child.try_wait().map_err(|e| MediaError::io(&part, e))? {
            if !status.success() {
                let mut msg = String::new();
                if let Some(mut e) = child.stderr.take() {
                    let _ = e.read_to_string(&mut msg);
                }
                return Err(MediaError::Invalid(format!(
                    "download of {} failed ({status}) {msg}",
                    spec.url
                )));
            }
            break;
        }
        let got = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        progress((got as f64 / spec.size as f64).min(1.0) as f32);
        std::thread::sleep(Duration::from_millis(200));
    }
    let sum = sha256_file(&part)?;
    if sum != spec.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(MediaError::Invalid(format!(
            "checksum mismatch for {name}: got {sum}, expected {}",
            spec.sha256
        )));
    }
    std::fs::rename(&part, &dest).map_err(|e| MediaError::io(&dest, e))?;
    progress(1.0);
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_consistent() {
        assert!(spec(DEFAULT_MODEL).is_some());
        for m in MODELS {
            assert_eq!(m.sha256.len(), 64, "{}", m.name);
            assert!(m.url.ends_with(m.file));
        }
        assert!(spec("nope").is_none());
        let e = installed_path("nope").unwrap_err().to_string();
        assert!(e.starts_with("unknown whisper model 'nope'"), "{e}");
    }

    #[test]
    fn sha256_of_known_content() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("x");
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(
            sha256_file(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn download_rejects_unknown_model() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(download("nope", tmp.path(), &|| false, &|_| {}).is_err());
    }
}
