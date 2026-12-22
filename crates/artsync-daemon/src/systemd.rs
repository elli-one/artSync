//! Installs the service for the current user.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const UNIT: &str = "artsync.service";

/// `~/.config/systemd/user/artsync.service`; `config_dir` is `~/.config/artsync`.
pub fn unit_file(config_dir: &Path) -> Option<PathBuf> {
    Some(config_dir.parent()?.join("systemd/user").join(UNIT))
}

pub fn unit(program: &Path) -> String {
    let program = program.to_string_lossy();
    // Inside of quotation marks.
    let program = program
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!(
        "[Unit]
Description=artsync: scheduled backups

[Service]
ExecStart=\"{program}\" run
Restart=on-failure
RestartSec=10
# The copy in progress is discarded and the log completed; commands at the end may take longer.
KillMode=mixed
TimeoutStopSec=5min
# Other programs come first.
Nice=5
IOSchedulingClass=best-effort
IOSchedulingPriority=6

[Install]
WantedBy=default.target
"
    )
}

pub fn install(config_dir: &Path) -> io::Result<PathBuf> {
    let file = unit_file(config_dir).ok_or(io::ErrorKind::NotFound)?;
    let program = std::env::current_exe()?;
    if let Some(d) = file.parent() {
        fs::create_dir_all(d)?;
    }
    fs::write(&file, unit(&program))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT])?;
    // Also if another version is running.
    systemctl(&["restart", UNIT])?;
    Ok(file)
}

/// Returns `false` if it was not installed.
pub fn uninstall(config_dir: &Path) -> io::Result<bool> {
    let file = unit_file(config_dir).ok_or(io::ErrorKind::NotFound)?;
    if !file.exists() {
        return Ok(false);
    }
    systemctl(&["disable", "--now", UNIT])?;
    fs::remove_file(&file)?;
    systemctl(&["daemon-reload"])?;
    Ok(true)
}

fn systemctl(args: &[&str]) -> io::Result<()> {
    let s = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()?;
    if s.success() {
        Ok(())
    } else {
        let what = args.join(" ");
        Err(io::Error::other(format!("systemctl --user {what}: {s}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn special_characters_in_the_path() {
        let u = unit(Path::new("/a b/100%/$x/\"y"));
        assert!(
            u.contains("ExecStart=\"/a b/100%%/$$x/\\\"y\" run\n"),
            "{u}"
        );
        let f = unit_file(Path::new("/h/.config/artsync")).unwrap();
        assert_eq!(f, Path::new("/h/.config/systemd/user/artsync.service"));
    }
}
