use std::process::{Command, Output};

/// Without a display, so that no window can appear even if the arguments are ignored.
fn gui(arg: &str) -> Output {
    let home = env!("CARGO_TARGET_TMPDIR");
    Command::new(env!("CARGO_BIN_EXE_artsync-gui"))
        .arg(arg)
        .env_clear()
        .env("HOME", home)
        .output()
        .unwrap()
}

#[test]
fn help_and_version_do_not_open_the_window() {
    let help = gui("--help");
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: artsync-gui"));
    let version = gui("--version");
    assert!(version.status.success());
    let expected = format!("artsync-gui {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(String::from_utf8_lossy(&version.stdout), expected);
}

#[test]
fn unknown_arguments_are_refused() {
    let out = gui("--unknown");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--unknown"));
}
