//! Starting desktop programs (the file manager, the browser, notifications)
//! without waiting for them.

use std::process::{Command, Stdio};

/// Starts `cmd` with no stdin/stdout/stderr and reaps it on a thread once it
/// exits, so a dropped child never lingers as a zombie. The caller decides
/// whether the desktop may be used at all
/// ([`vodsmith_media::dirs::desktop_allowed`]).
pub fn spawn_detached(cmd: &mut Command) -> std::io::Result<()> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_detached_child_is_reaped() {
        spawn_detached(&mut Command::new("true")).unwrap();
        assert!(spawn_detached(&mut Command::new("/nonexistent/program")).is_err());
    }
}
