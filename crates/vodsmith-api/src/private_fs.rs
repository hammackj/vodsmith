//! Files only this user may read: the live file, the editor's request box,
//! the agent files, OAuth tokens and secrets. Folders are made 0700 and
//! files 0600, written atomically (temp file, fsync, rename), whatever the
//! umask and whatever an older file's permissions were. Also: whether the
//! process that wrote such a file is still the one running under its pid.

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

/// Creates `dir` and its missing parents with mode 0700. Folders that
/// exist already are left as they are.
pub fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

/// Writes `bytes` to `path` with mode 0600, atomically (the shared
/// [`vodsmith_media::library::write_atomic_with`]). Missing parent folders
/// are created 0700. The temp file is made 0600 before anything is written
/// to it.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    create_private_dir_all(dir)?;
    vodsmith_media::library::write_atomic_with(path, |f| {
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(bytes)
    })
    .map_err(|e| match e {
        vodsmith_media::MediaError::Io { path, source } => {
            std::io::Error::new(source.kind(), format!("{}: {source}", path.display()))
        }
        other => std::io::Error::other(other),
    })
}

/// How much later than the time recorded by a process its start may look.
/// The recorded time is taken after the start, but the wall clock can be
/// stepped (NTP) in between; a recycled pid is a process that started well
/// after the recorded time.
const START_SLACK_SECS: u64 = 60;

/// Kernel clock ticks per second in `/proc/<pid>/stat` (USER_HZ, 100 on
/// every Linux userland ABI).
const USER_HZ: u64 = 100;

/// When process `pid` started, in Unix seconds, if it exists.
fn process_started(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (comm) state ...`: comm may hold spaces and parentheses, so
    // count from the last `)`. starttime is field 22; `state` is field 3.
    let rest = &stat[stat.rfind(')')? + 1..];
    let ticks: u64 = rest.split_whitespace().nth(22 - 3)?.parse().ok()?;
    let btime: u64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    Some(btime + ticks / USER_HZ)
}

/// Whether the process that wrote `started` (Unix seconds, taken after it
/// started; 0 when unknown) under `pid` still runs: the pid exists and was
/// not handed to a newer process since.
pub fn pid_alive(pid: u32, started: u64) -> bool {
    if !Path::new("/proc").join(pid.to_string()).exists() {
        return false;
    }
    if started == 0 {
        return true;
    }
    process_started(pid).is_none_or(|s| s <= started + START_SLACK_SECS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn folders_are_0700_and_files_0600_even_over_a_loose_file() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("a").join("b");
        let file = dir.join("secret.json");
        write_private_atomic(&file, b"one").unwrap();
        assert_eq!(mode(&t.path().join("a")), 0o700);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&file), 0o600);
        // A world-readable file from before is replaced.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private_atomic(&file, b"two").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        assert_eq!(mode(&file), 0o600);
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec!["secret.json"], "no temp file left");
    }

    #[test]
    fn a_recycled_pid_is_not_alive() {
        let me = std::process::id();
        assert!(pid_alive(me, vodsmith_core::time::unix_secs()));
        assert!(pid_alive(me, 0), "no start time: the pid alone counts");
        let started = process_started(me).unwrap();
        assert!(started <= vodsmith_core::time::unix_secs() + 1);
        // Written by an older process under the same pid.
        assert!(!pid_alive(me, started - START_SLACK_SECS - 3600));
        assert!(!pid_alive(u32::MAX - 1, vodsmith_core::time::unix_secs()));
    }
}
