//! Settings that apply to all jobs, and the look of the window.

use std::path::PathBuf;

use artsync_config::{
    Look, Notifications, Paths, Settings, Theme, UiState, load_settings, save_settings,
};
use artsync_core::names::{show, visible};
use artsync_core::session::Env;
use eframe::egui::{self, DragValue, Slider, Ui};

use crate::app::Request;
use crate::appearance::{PALETTES, palette_tile, skin};
use crate::layout::{
    button, choice, field, message, note, push, row, scroll, section, toggle_value, two_columns,
    unnamed,
};
use crate::widgets::{self, FolderDialog, Tone, icon};

/// Of the time after which a backup is outdated.
pub const MAX_DAYS: u32 = 3650;

pub struct SettingsView {
    settings: Settings,
    /// As in the file.
    saved: Settings,
    logs_dir: String,
    browse: FolderDialog,
    error: Option<String>,
    /// The file cannot be read; it must not be replaced.
    is_broken: bool,
}

impl SettingsView {
    pub fn new(paths: &Paths) -> Self {
        let (settings, error) = match load_settings(&paths.settings_file()) {
            Ok(s) => (s, None),
            Err(e) => (Settings::default(), Some(e.to_string())),
        };
        let dir = settings.logs.dir.as_ref();
        Self {
            logs_dir: dir.map_or(String::new(), |d| d.to_string_lossy().into_owned()),
            saved: settings.clone(),
            settings,
            browse: FolderDialog::default(),
            is_broken: error.is_some(),
            error,
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        paths: &Paths,
        state: &mut UiState,
        requests: &mut Vec<Request>,
    ) {
        scroll(ui, |ui| {
            if let Some(e) = &self.error {
                section(ui, "Problem", |ui| message(ui, Tone::Bad, visible(e)));
            }
            two_columns(ui, |ui, side| {
                if side == 0 {
                    section(ui, "Appearance", |ui| look(ui, &mut state.look));
                    return;
                }
                section(ui, "Running jobs", |ui| {
                    row(
                        ui,
                        "Before a run",
                        "Without this, you are only asked if a safety rule is violated",
                        |ui, _| {
                            ui.checkbox(
                                &mut state.confirm_run,
                                "Show the plan and ask before every run",
                            )
                            .on_hover_text("E.g. too many deletions or not enough space");
                        },
                    );
                    if !self.is_broken {
                        self.queue(ui);
                    }
                });
                if !self.is_broken {
                    section(ui, "Outdated backups", |ui| {
                        let hint = "Without a successful run; 0 never warns. \
                                    Groups can have their own number";
                        row(ui, "Warn after", hint, |ui, id| {
                            let days = &mut self.settings.outdated_days;
                            ui.add(DragValue::new(days).range(0..=MAX_DAYS).suffix(" days"))
                                .labelled_by(id);
                        });
                    });
                    section(ui, "Logs", |ui| self.logs(ui, paths));
                }
                let place = show(&paths.config_dir);
                note(ui, &format!("Changes apply at once. Stored in {place}"));
            });
        });
        self.save(ui, paths, requests);
    }

    fn queue(&mut self, ui: &mut Ui) {
        let q = &mut self.settings.queue;
        for (label, hint, value) in [
            (
                "Jobs at the same time",
                "Altogether; more have to wait",
                &mut q.max_parallel,
            ),
            (
                "Jobs per target device",
                "On the same disk or server; more than one is usually slower",
                &mut q.per_device,
            ),
        ] {
            row(ui, label, hint, |ui, id| {
                ui.add(DragValue::new(value).range(1..=32)).labelled_by(id);
            });
        }
        choice(
            ui,
            "Notifications",
            "For runs of the service",
            &mut self.settings.notifications,
            &[
                (Notifications::Never, "never"),
                (Notifications::Problems, "only problems"),
                (Notifications::All, "all runs"),
            ],
        );
    }

    fn logs(&mut self, ui: &mut Ui, paths: &Paths) {
        if let Some(p) = self.browse.take() {
            self.logs_dir = p.to_string_lossy().into_owned();
        }
        let default = paths.logs_dir(&Settings::default());
        row(ui, "Folder", "", |ui, id| {
            ui.add(field(&mut self.logs_dir).hint_text(show(&default)))
                .labelled_by(id);
            ui.horizontal_wrapped(|ui| {
                if button(ui, icon::FOLDER, "Browse…").clicked() {
                    let start = paths.logs_dir(&self.settings);
                    self.browse.open(&start, ui.ctx());
                }
                if button(ui, icon::LOGS, "Open").clicked() {
                    widgets::open(&paths.logs_dir(&self.settings));
                }
            });
        });
        let logs = &mut self.settings.logs;
        let dir = self.logs_dir.trim();
        logs.dir = (!dir.is_empty()).then(|| PathBuf::from(dir));
        row(ui, "Successful runs", "", |ui, _| {
            ui.checkbox(&mut logs.keep_successful, "Keep their logs, too");
        });
        row(ui, "Delete logs after", "0 keeps them forever", |ui, id| {
            ui.add(DragValue::new(&mut logs.keep_days).suffix(" days"))
                .labelled_by(id);
        });
    }

    /// Not with every pixel or letter.
    fn save(&mut self, ui: &Ui, paths: &Paths, requests: &mut Vec<Request>) {
        let is_busy = ui.input(|i| i.pointer.any_down()) || ui.ctx().egui_wants_keyboard_input();
        if self.is_broken || self.settings == self.saved || is_busy {
            return;
        }
        self.write(paths, requests);
    }

    /// Saves what is not saved yet.
    pub fn write(&mut self, paths: &Paths, requests: &mut Vec<Request>) {
        if self.is_broken || self.settings == self.saved {
            return;
        }
        let file = paths.settings_file();
        match load_settings(&file) {
            Ok(now) if now == self.saved => {}
            other => {
                *self = Self::new(paths);
                if other.is_ok() {
                    let text = "The settings were changed by something else and read again.";
                    self.error = Some(text.into());
                }
                return;
            }
        }
        let result = Env::new(paths.clone(), self.settings.clone())
            .and_then(|_| save_settings(&file, &self.settings).map_err(|e| e.to_string()));
        self.error = result.err();
        if self.error.is_none() {
            self.saved = self.settings.clone();
            requests.push(Request::Refresh);
        }
    }
}

fn look(ui: &mut Ui, look: &mut Look) {
    row(ui, "Brightness", "", |ui, _| {
        ui.horizontal_wrapped(|ui| {
            for (v, text) in [
                (Theme::System, "like the system"),
                (Theme::Light, "light"),
                (Theme::Dark, "dark"),
            ] {
                toggle_value(ui, &mut look.theme, v, text);
            }
        });
    });
    let hint = "Each has a light and a dark version";
    row(ui, "Theme", hint, |ui, _| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 8.0);
            for (p, text) in PALETTES {
                if palette_tile(ui, p, text, look.palette == p).clicked() {
                    look.palette = p;
                }
            }
        });
    });
    row(ui, "Font size of the tables", "", |ui, id| {
        slider_colors(ui);
        ui.add(Slider::new(&mut look.table_font, Look::TABLE_FONT).step_by(0.5))
            .labelled_by(id);
    });
    let hint = "Added to the height of the text";
    row(ui, "Height of the rows", hint, |ui, id| {
        slider_colors(ui);
        ui.add(Slider::new(&mut look.row_space, Look::ROW_SPACE).step_by(1.0))
            .labelled_by(id);
    });
    row(ui, "Rows", "", |ui, _| {
        ui.checkbox(&mut look.row_frames, "Draw a frame around each row");
    });
    row(ui, "Size of everything", "", |ui, _| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(5.0, 6.0);
            // Not a slider: it would move away under the pointer.
            for z in [0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0] {
                let text = format!("{:.0} %", z * 100.0);
                toggle_value(ui, &mut look.zoom, z, &text);
            }
        });
    });
    unnamed(ui, |ui| {
        if push(ui, "Reset the appearance").clicked() {
            *look = Look::default();
        }
    });
}

/// The rail is as light as the card in the light themes.
fn slider_colors(ui: &mut Ui) {
    let line = skin(ui).frame;
    ui.visuals_mut().widgets.inactive.bg_fill = line;
}
