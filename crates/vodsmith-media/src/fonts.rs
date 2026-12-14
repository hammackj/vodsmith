//! fontconfig lookups (`fc-list`, `fc-match`): the one place VODsmith asks
//! the system about installed fonts. Each call has a time limit and a
//! failed or missing tool answers `None`.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

/// How long one fontconfig call may take (a cold font cache can be slow).
const FC_TIMEOUT: Duration = Duration::from_secs(20);

/// The output of `program args`, when it ran and succeeded.
fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = crate::proc::output_with_timeout(Command::new(program).args(args), FC_TIMEOUT)
        .map_err(|e| tracing::debug!("{program}: {e}"))
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `fc-list args`: `None` when fontconfig is missing or fails.
pub fn fc_list(args: &[&str]) -> Option<String> {
    run("fc-list", args)
}

/// Families fontconfig knows (lower-case); `None` when `fc-list` is missing.
pub fn installed_families() -> Option<Vec<String>> {
    Some(
        fc_list(&[":", "family"])?
            .lines()
            .flat_map(|l| l.split(','))
            .map(|f| f.trim().to_lowercase())
            .collect(),
    )
}

/// The file fontconfig picks for `pattern` (e.g. `sans-serif:bold`). Its
/// best match, which may be a fallback for a family that is not installed.
pub fn match_file(pattern: &str) -> Option<PathBuf> {
    let file = run("fc-match", &["-f", "%{file}", pattern])?;
    let file = file.trim();
    (!file.is_empty()).then(|| PathBuf::from(file))
}

/// fontconfig's weight for a CSS / OpenType weight (fontconfig's
/// `FcWeightFromOpenType` table).
fn fc_weight(w: u16) -> u32 {
    match w {
        0..=149 => 0,
        150..=249 => 40,
        250..=349 => 50,
        350..=449 => 80,
        450..=549 => 100,
        550..=649 => 180,
        650..=749 => 200,
        750..=849 => 205,
        _ => 210,
    }
}

/// The file fontconfig picks for `family` at `weight`, if it really is that
/// family (`fc-match` always answers, with a fallback when it has to).
pub fn family_file(family: &str, weight: u16) -> Option<PathBuf> {
    let pattern = format!("{family}:weight={}", fc_weight(weight));
    let text = run("fc-match", &["-f", "%{family}\n%{file}", &pattern])?;
    let mut lines = text.lines();
    let families = lines.next()?;
    let file = lines.next()?;
    families
        .split(',')
        .any(|f| f.trim().eq_ignore_ascii_case(family))
        .then(|| PathBuf::from(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_weights_map_to_fontconfig_weights() {
        assert_eq!(fc_weight(400), 80);
        assert_eq!(fc_weight(700), 200);
        assert_eq!(fc_weight(900), 210);
    }

    #[test]
    fn a_family_that_is_not_installed_has_no_file() {
        assert_eq!(family_file("No Such Family VODsmith Test", 400), None);
    }
}
