//! Opens the window although the graphics driver does not work.
//!
//! After an update of the NVIDIA driver, its libraries do not match the loaded kernel module
//! until the computer is restarted. Creating the OpenGL context then fails before the window
//! appears. The OpenGL implementation is chosen once per process, so the program starts itself
//! again with the one of Mesa that needs no graphics card.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

/// Marks the second start: there is only one, and the window tells why it is slower.
const MARKER: &str = "ARTSYNC_NO_GPU";
const MESA_EGL: &str = "/usr/share/glvnd/egl_vendor.d/50_mesa.json";
/// Without this, GTK 4 programs such as `zenity` crash because of the same driver.
const GTK_WITHOUT_GPU: (&str, &str) = ("GSK_RENDERER", "cairo");

/// In German, unlike the rest of the window, as requested by the user.
pub const HINT: &str = "Der Grafiktreiber funktioniert nicht, vermutlich wurde er gerade \
    aktualisiert. Bitte den Rechner neu starten. Bis dahin zeichnet artsync ohne Grafikkarte.";
const FAILURE: &str = "artsync kann kein Fenster öffnen, weil der Grafiktreiber nicht \
    funktioniert. Vermutlich wurde er gerade aktualisiert. Bitte den Rechner neu starten.";

/// Does this process draw without the graphics card?
pub fn is_active() -> bool {
    std::env::var_os(MARKER).is_some()
}

/// Is OpenGL the reason that there is no window?
pub fn is_graphics_error(e: &eframe::Error) -> bool {
    use eframe::Error;
    matches!(
        e,
        Error::Glutin(_) | Error::NoGlutinConfigs(..) | Error::OpenGL(_)
    )
}

/// Replaces this process by one that draws without the graphics card. Returns only if that is
/// not possible or was already tried, after telling the user. Must not be called once jobs
/// can be running.
pub fn restart(e: &eframe::Error) {
    eprintln!("warning: the graphics driver does not work: {e}");
    if !is_active() {
        match std::env::current_exe() {
            Ok(program) => {
                let e = command(&program, Path::new(MESA_EGL).exists()).exec();
                eprintln!("error: cannot start again without the graphics card: {e}");
            }
            Err(e) => eprintln!("error: cannot start again without the graphics card: {e}"),
        }
    }
    eprintln!("error: {FAILURE}");
    // Started from the menu, nobody sees the output.
    let dialog = Command::new("zenity")
        .env(GTK_WITHOUT_GPU.0, GTK_WITHOUT_GPU.1)
        .args(["--error", "--no-markup", "--title=artsync"])
        .arg(format!("--text={FAILURE}\n\n({e})"))
        .status();
    if let Err(e) = dialog {
        eprintln!("error: zenity: {e}");
    }
}

fn command(program: &Path, has_mesa_egl: bool) -> Command {
    let mut c = Command::new(program);
    c.args(std::env::args_os().skip(1))
        .env(MARKER, "1")
        .env("LIBGL_ALWAYS_SOFTWARE", "1")
        .env("__GLX_VENDOR_LIBRARY_NAME", "mesa")
        // For the folder dialogs, which can be programs of their own.
        .env(GTK_WITHOUT_GPU.0, GTK_WITHOUT_GPU.1);
    // With a wrong path, there would be no EGL at all.
    if has_mesa_egl {
        c.env("__EGL_VENDOR_LIBRARY_FILENAMES", MESA_EGL);
    }
    c
}
