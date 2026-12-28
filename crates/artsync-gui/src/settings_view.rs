//! Settings that apply to all jobs, and the look of the window.

use std::path::PathBuf;

use artsync_config::{
    Look, Notifications, Paths, Settings, Theme, UiState, load_settings, save_settings,
};
use artsync_core::names::{show, visible};
use artsync_core::session::Env;
use eframe::egui::{self, DragValue, RichText, Slider, Ui};

use crate::app::Request;
use crate::appearance::{PALETTES, palette_tile};
use crate::widgets::{self, FolderDialog, Icon, Tone, colored, icon};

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
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                centered(ui, |ui| {
                    ui.add_space(8.0);
                    ui.heading("Settings");
                    ui.label(colored(ui, Tone::Weak, "Changes apply at once."));
                    if let Some(e) = &self.error {
                        ui.label(colored(ui, Tone::Bad, visible(e)));
                    }
                    ui.add_space(6.0);
                    section(ui, icon::COLORS, "Appearance", |ui| {
                        look(ui, &mut state.look)
                    });
                    section(ui, icon::RUN, "Running jobs", |ui| {
                        name(
                            ui,
                            "Before a run",
                            "Without this, you are only asked if a safety rule is violated",
                        );
                        ui.checkbox(
                            &mut state.confirm_run,
                            "Show the plan and ask before every run",
                        )
                        .on_hover_text("E.g. too many deletions or not enough space");
                        ui.end_row();
                        if !self.is_broken {
                            self.queue(ui);
                        }
                    });
                    if !self.is_broken {
                        section(ui, icon::LOGS, "Logs", |ui| self.logs(ui, paths));
                    }
                    ui.label(colored(
                        ui,
                        Tone::Weak,
                        format!("Stored in {}", show(&paths.config_dir)),
                    ));
                })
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
            let l = name(ui, label, hint);
            ui.add(DragValue::new(value).range(1..=32)).labelled_by(l);
            ui.end_row();
        }
        let l = name(ui, "Notifications", "For runs of the service");
        let names = [
            (Notifications::Never, "never"),
            (Notifications::Problems, "only problems"),
            (Notifications::All, "all runs"),
        ];
        let n = &mut self.settings.notifications;
        let current = names.iter().find(|(v, _)| v == n).map_or("", |(_, t)| t);
        egui::ComboBox::from_id_salt("notifications")
            .selected_text(current)
            .show_ui(ui, |ui| {
                for (v, text) in names {
                    ui.selectable_value(n, v, text);
                }
            })
            .response
            .labelled_by(l);
        ui.end_row();
    }

    fn logs(&mut self, ui: &mut Ui, paths: &Paths) {
        if let Some(p) = self.browse.take() {
            self.logs_dir = p.to_string_lossy().into_owned();
        }
        let default = paths.logs_dir(&Settings::default());
        let l = name(ui, "Folder", "");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.logs_dir)
                    .hint_text(show(&default))
                    .desired_width(320.0),
            )
            .labelled_by(l);
            if ui.button("Browse…").clicked() {
                let start = paths.logs_dir(&self.settings);
                self.browse.open(&start, ui.ctx());
            }
            if ui.button("Open").clicked() {
                widgets::open(&paths.logs_dir(&self.settings));
            }
        });
        ui.end_row();
        let logs = &mut self.settings.logs;
        let dir = self.logs_dir.trim();
        logs.dir = (!dir.is_empty()).then(|| PathBuf::from(dir));
        name(ui, "Successful runs", "");
        ui.checkbox(&mut logs.keep_successful, "Keep their logs, too");
        ui.end_row();
        let l = name(ui, "Delete logs after", "0 keeps them forever");
        ui.add(DragValue::new(&mut logs.keep_days).suffix(" days"))
            .labelled_by(l);
        ui.end_row();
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

/// The part in the middle: long lines are hard to read, and settings far from their names, too.
fn centered(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    const WIDTH: f32 = 760.0;
    let mut rect = ui.available_rect_before_wrap();
    let width = rect.width().min(WIDTH);
    rect.min.x += ((rect.width() - width) / 2.0).round();
    rect.max.x = rect.min.x + width;
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), contents);
}

fn section(ui: &mut Ui, icon: Icon, title: &str, contents: impl FnOnce(&mut Ui)) {
    egui::Frame::group(ui.style())
        .fill(ui.visuals().faint_bg_color)
        .inner_margin(16.0)
        .corner_radius(10.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(icon.text(ui).size(18.0));
                ui.label(RichText::new(title).strong().size(16.0));
            });
            ui.separator();
            ui.add_space(4.0);
            egui::Grid::new(title)
                .num_columns(2)
                .min_col_width(NAMES)
                .max_col_width(ui.available_width() - NAMES)
                .spacing([20.0, 14.0])
                .show(ui, contents);
        });
    ui.add_space(12.0);
}

/// Width of the names of the settings.
const NAMES: f32 = 230.0;

/// The name of a setting, with an explanation below.
fn name(ui: &mut Ui, text: &str, hint: &str) -> egui::Id {
    ui.vertical(|ui| {
        ui.set_width(NAMES);
        ui.spacing_mut().item_spacing.y = 1.0;
        let l = ui.label(text);
        if !hint.is_empty() {
            let hint = colored(ui, Tone::Weak, hint).small();
            ui.add(egui::Label::new(hint).wrap());
        }
        l.id
    })
    .inner
}

fn look(ui: &mut Ui, look: &mut Look) {
    name(ui, "Brightness", "");
    ui.horizontal(|ui| {
        for (v, text) in [
            (Theme::System, "like the system"),
            (Theme::Light, "light"),
            (Theme::Dark, "dark"),
        ] {
            ui.selectable_value(&mut look.theme, v, text);
        }
    });
    ui.end_row();
    name(ui, "Theme", "Each has a light and a dark version");
    // The row has to be as high as the tiles.
    ui.vertical(|ui| {
        ui.horizontal_top(|ui| {
            for (p, text) in PALETTES {
                if palette_tile(ui, p, text, look.palette == p).clicked() {
                    look.palette = p;
                }
            }
        });
    });
    ui.end_row();
    let l = name(ui, "Font size of the tables", "");
    ui.add(Slider::new(&mut look.table_font, Look::TABLE_FONT).step_by(0.5))
        .labelled_by(l);
    ui.end_row();
    let l = name(ui, "Height of the rows", "Added to the height of the text");
    ui.add(Slider::new(&mut look.row_space, Look::ROW_SPACE).step_by(1.0))
        .labelled_by(l);
    ui.end_row();
    name(ui, "Rows", "");
    ui.checkbox(&mut look.row_frames, "Draw a frame around each row");
    ui.end_row();
    name(ui, "Size of everything", "");
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        // Not a slider: it would move away under the pointer.
        for z in [0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0] {
            ui.selectable_value(&mut look.zoom, z, format!("{:.0} %", z * 100.0));
        }
    });
    ui.end_row();
    ui.label("");
    if ui.button("Reset the appearance").clicked() {
        *look = Look::default();
    }
    ui.end_row();
}
