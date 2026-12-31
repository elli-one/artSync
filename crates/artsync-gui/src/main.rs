//! `artsync-gui`: the graphical interface. It contains no logic of its own about what is
//! copied or deleted; everything goes through `artsync_core::session`.

mod app;
mod appearance;
mod data;
mod editor;
mod gpu_fallback;
mod history_view;
mod import_view;
mod job_list;
mod layout;
mod plan_view;
mod rule_dialog;
mod schedule_form;
mod settings_view;
#[cfg(test)]
mod tests;
mod widgets;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use artsync_config::{Paths, load_ui_state};
use clap::Parser;
use eframe::egui;

use app::App;

/// Graphical interface of artsync, a mirror backup tool. Without options, the window opens.
#[derive(Parser)]
#[command(version)]
struct Args {}

fn main() -> eframe::Result {
    // Before anything else: neither help nor a typing error may open the window.
    let Args {} = Args::parse();
    let Some(paths) = Paths::from_env() else {
        eprintln!("error: HOME is not set");
        std::process::exit(2);
    };
    let [w, h] = load_ui_state(&paths.ui_state_file())
        .window
        .unwrap_or([1280.0, 760.0]);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("artsync")
            // The name of the `.desktop` file, which has the icon.
            .with_app_id("io.github.elli_one.artsync")
            .with_inner_size([w.max(400.0), h.max(300.0)])
            .with_min_inner_size([640.0, 400.0]),
        // Also if another crate enables the other one, which needs far more memory of the
        // graphics card.
        renderer: eframe::Renderer::Glow,
        ..eframe::NativeOptions::default()
    };
    let finishing = Arc::new(OnceLock::new());
    let f = Arc::clone(&finishing);
    let result = eframe::run_native(
        "artsync",
        options,
        Box::new(move |cc| {
            let quit = Arc::new(AtomicBool::new(false));
            watch_signals(&quit, &cc.egui_ctx)?;
            let mut app = App::new(paths, &cc.egui_ctx, quit);
            app.shows_gpu_hint = gpu_fallback::is_active();
            let _ = f.set(Arc::clone(&app.finishing));
            Ok(Box::new(app))
        }),
    );
    // Nothing has been started yet if there is no `App`.
    if let Err(e) = &result
        && finishing.get().is_none()
        && gpu_fallback::is_graphics_error(e)
    {
        gpu_fallback::restart(e);
    }
    // The window is closed, but the device is still writing: the result belongs in the history.
    let rest = (finishing.get())
        .and_then(|f| f.lock().ok().map(|f| f.clone()))
        .unwrap_or_default();
    while rest.iter().any(|t| t.is_active()) {
        std::thread::sleep(Duration::from_millis(100));
    }
    result
}

/// Runs in progress are ended properly when the session ends.
fn watch_signals(quit: &Arc<AtomicBool>, ctx: &egui::Context) -> std::io::Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let mut signals = signal_hook::iterator::Signals::new([SIGHUP, SIGINT, SIGTERM])?;
    let (quit, ctx) = (Arc::clone(quit), ctx.clone());
    std::thread::spawn(move || {
        for _ in signals.forever() {
            if quit.swap(true, Ordering::Relaxed) {
                // The second one: the device may not respond.
                std::process::exit(130);
            }
            ctx.request_repaint();
        }
    });
    Ok(())
}
