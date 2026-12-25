//! Settings that apply to all jobs, and the look of the window.

use std::path::PathBuf;

use artsync_config::{
    Look, Notifications, Paths, Settings, Theme, UiState, load_settings, save_settings,
};
use artsync_core::names::{show, visible};
use artsync_core::session::Env;
use eframe::egui::{self, DragValue, Slider, Ui};

use crate::app::Request;
use crate::widgets::{self, FolderDialog, Tone, colored};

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
                ui.heading("Settings");
                ui.label(colored(ui, Tone::Weak, "Changes apply at once."));
                if let Some(e) = &self.error {
                    ui.label(colored(ui, Tone::Bad, visible(e)));
                }
                ui.add_space(6.0);
                section(ui, "Appearance", |ui| look(ui, &mut state.look));
                section(ui, "Running jobs", |ui| {
                    ui.label("Before a run");
                    ui.checkbox(
                        &mut state.confirm_run,
                        "Show the plan and ask before every run",
                    )
                    .on_hover_text(
                        "Otherwise, a job starts at once. You are only asked if a safety rule \
                             is violated, e.g. too many deletions or not enough space.",
                    );
                    ui.end_row();
                    if !self.is_broken {
                        self.queue(ui);
                    }
                });
                if !self.is_broken {
                    section(ui, "Logs", |ui| self.logs(ui, paths));
                }
                ui.label(colored(
                    ui,
                    Tone::Weak,
                    format!("Stored in {}", show(&paths.config_dir)),
                ));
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
                "With a target on the same disk or server. More than one is usually slower.",
                &mut q.per_device,
            ),
        ] {
            let l = ui.label(label);
            ui.add(DragValue::new(value).range(1..=32))
                .on_hover_text(hint)
                .labelled_by(l.id);
            ui.end_row();
        }
        let l = ui.label("Notifications");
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
            .on_hover_text("For runs of the service")
            .labelled_by(l.id);
        ui.end_row();
    }

    fn logs(&mut self, ui: &mut Ui, paths: &Paths) {
        if let Some(p) = self.browse.take() {
            self.logs_dir = p.to_string_lossy().into_owned();
        }
        let default = paths.logs_dir(&Settings::default());
        let l = ui.label("Folder");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.logs_dir)
                    .hint_text(show(&default))
                    .desired_width(320.0),
            )
            .labelled_by(l.id);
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
        ui.label("Successful runs");
        ui.checkbox(&mut logs.keep_successful, "Keep their logs, too");
        ui.end_row();
        let l = ui.label("Delete logs after");
        ui.add(DragValue::new(&mut logs.keep_days).suffix(" days"))
            .on_hover_text("0 keeps them forever")
            .labelled_by(l.id);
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

fn section(ui: &mut Ui, title: &str, contents: impl FnOnce(&mut Ui)) {
    egui::Frame::group(ui.style())
        .inner_margin(12.0)
        .corner_radius(6.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width().min(680.0));
            ui.strong(title);
            ui.add_space(4.0);
            egui::Grid::new(title)
                .num_columns(2)
                .min_col_width(170.0)
                .spacing([12.0, 8.0])
                .show(ui, contents);
        });
    ui.add_space(8.0);
}

fn look(ui: &mut Ui, look: &mut Look) {
    ui.label("Colors");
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
    let l = ui.label("Font size of the tables");
    ui.add(Slider::new(&mut look.table_font, Look::TABLE_FONT).step_by(0.5))
        .labelled_by(l.id);
    ui.end_row();
    let l = ui.label("Height of the rows");
    ui.add(Slider::new(&mut look.row_space, Look::ROW_SPACE).step_by(1.0))
        .on_hover_text("Added to the height of the text")
        .labelled_by(l.id);
    ui.end_row();
    ui.label("Rows");
    ui.checkbox(&mut look.row_frames, "Draw a frame around each row");
    ui.end_row();
    ui.label("Size of everything");
    ui.horizontal(|ui| {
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
