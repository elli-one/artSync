//! Past runs and their logs.

use artsync_config::UiState;
use artsync_core::format::human_bytes;
use artsync_core::log::{self, LoggedProblem};
use artsync_core::names::{show, visible};
use artsync_core::runs::{self, Run};
use artsync_core::session::Env;
use eframe::egui::{self, Ui};

use crate::app::Request;
use crate::widgets::{
    self, Tone, cell, colored, duration, keep_widths, status_icon, status_tone, when,
};

const COLUMNS: [&str; 7] = [
    "Started", "Job", "Result", "Copied", "Deleted", "Size", "Duration",
];
const WIDTHS: [f32; 7] = [140.0, 380.0, 130.0, 80.0, 80.0, 100.0, 100.0];

pub struct HistoryView {
    env: Env,
    /// The latest first.
    runs: Result<Vec<Run>, String>,
    job: String,
    only_problems: bool,
    selected: Option<usize>,
    problems: Result<Vec<LoggedProblem>, String>,
}

impl HistoryView {
    /// `job` is an ID, or a group with `/` at the end.
    pub fn new(env: &Env, job: Option<String>) -> Self {
        let mut v = Self {
            env: env.clone(),
            runs: Ok(Vec::new()),
            job: job.unwrap_or_default(),
            only_problems: false,
            selected: None,
            problems: Ok(Vec::new()),
        };
        v.load();
        v
    }

    /// Reads the runs again and keeps the selected one.
    pub fn load(&mut self) {
        let key = |r: &Run| (r.started, r.job_file.clone());
        let before = self.selected.zip(self.runs.as_ref().ok());
        let before = before.and_then(|(i, r)| r.get(i)).map(key);
        let file = self.env.paths.history_file();
        self.runs = runs::all(&file, &self.env.paths.all_logs_dirs(&self.env.settings))
            .map(|mut r| {
                r.reverse();
                r
            })
            .map_err(|e| e.to_string());
        self.selected = match &self.runs {
            Ok(r) => before.and_then(|b| r.iter().position(|r| key(r) == b)),
            Err(_) => None,
        };
    }

    pub fn show(&mut self, ui: &mut Ui, state: &mut UiState, _requests: &mut Vec<Request>) {
        ui.horizontal(|ui| {
            let l = ui.label("Job or group");
            ui.add(egui::TextEdit::singleline(&mut self.job).desired_width(280.0))
                .labelled_by(l.id);
            ui.checkbox(&mut self.only_problems, "Only runs with problems");
            if ui.button("Read again").clicked() {
                self.load();
            }
        });
        let runs = match &self.runs {
            Ok(r) => r,
            Err(e) => {
                ui.label(colored(ui, Tone::Bad, visible(e)));
                return;
            }
        };
        let spec = self.job.trim().to_lowercase();
        let shown: Vec<usize> = runs
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                (spec.is_empty()
                    || r.matches(self.job.trim())
                    || r.job_id.to_lowercase().contains(&spec)
                    || r.job_name.to_lowercase().contains(&spec))
                    && !(self.only_problems && r.status == "success")
            })
            .map(|(i, _)| i)
            .collect();
        if shown.is_empty() {
            ui.label("No runs found.");
            return;
        }
        let mut clicked = None;
        egui::Panel::bottom("run")
            .resizable(true)
            .default_size(190.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| match self.selected.and_then(|i| runs.get(i)) {
                        Some(r) => details(ui, r, &self.problems),
                        None => {
                            ui.label("Select a run to see what went wrong in it.");
                        }
                    });
            });
        let look = state.look.clone();
        let height = widgets::table_style(ui, &look);
        let mut widths = Vec::new();
        widgets::table(ui, state, "history", &WIDTHS)
            .header(height, |mut h| {
                for c in COLUMNS {
                    h.col(|ui| {
                        ui.strong(c);
                    });
                }
            })
            .body(|body| {
                widths = body.widths().to_vec();
                body.rows(height, shown.len(), |mut row| {
                    let i = shown[row.index()];
                    let r = &runs[i];
                    row.set_selected(self.selected == Some(i));
                    run_row(&mut row, r);
                    let resp = row.response();
                    widgets::row_frame(&resp, &look, self.selected == Some(i));
                    if resp.clicked() {
                        clicked = Some(i);
                    }
                    if resp.double_clicked()
                        && let Some(l) = &r.log
                    {
                        widgets::open(l);
                    }
                });
            });
        keep_widths(ui, state, "history", &widths);
        if let Some(i) = clicked {
            self.problems = match &runs[i].log {
                Some(l) => log::problems(l).map_err(|e| e.to_string()),
                None => Ok(Vec::new()),
            };
            self.selected = Some(i);
        }
    }
}

fn run_row(row: &mut egui_extras::TableRow<'_, '_>, r: &Run) {
    let rec = r.record.as_ref();
    let status = r.status.replace('_', " ");
    row.col(|ui| {
        cell(ui, when(r.started));
    });
    row.col(|ui| {
        cell(ui, visible(&r.job_id));
    });
    row.col(|ui| {
        let text = format!("{} {status}", status_icon(&r.status));
        cell(ui, colored(ui, status_tone(&r.status), text));
    });
    let numbers = rec.map(|r| {
        [
            (r.copied + r.overwritten).to_string(),
            r.deleted.to_string(),
            human_bytes(r.bytes),
            duration(std::time::Duration::from_millis(r.duration_ms)),
        ]
    });
    for text in numbers.unwrap_or_default() {
        row.col(|ui| {
            cell(ui, text);
        });
    }
}

fn details(ui: &mut Ui, r: &Run, problems: &Result<Vec<LoggedProblem>, String>) {
    ui.horizontal(|ui| {
        ui.strong(format!("{}  {}", when(r.started), visible(&r.job_id)));
        match &r.log {
            Some(l) => {
                if ui.button("Open log").on_hover_text(show(l)).clicked() {
                    widgets::open(l);
                }
            }
            None if r.status == "success" => {
                ui.label(colored(ui, Tone::Weak, "Log discarded (no errors)"));
            }
            None => {
                ui.label(colored(ui, Tone::Weak, "The log no longer exists"));
            }
        }
    });
    if let Some(why) = r.record.as_ref().and_then(|r| r.reason.as_ref()) {
        ui.label(visible(why));
    }
    match problems {
        Err(e) => {
            ui.label(colored(ui, Tone::Bad, visible(e)));
        }
        Ok(list) => {
            for p in list.iter().take(500) {
                let tone = if p.serious { Tone::Bad } else { Tone::Warn };
                ui.label(colored(
                    ui,
                    tone,
                    format!("{}: {}", p.kind, visible(&p.text)),
                ));
            }
            if list.len() > 500 {
                ui.label(format!("… {} more, see the log", list.len() - 500));
            }
        }
    }
}
