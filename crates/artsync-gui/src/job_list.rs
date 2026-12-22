//! The main view: all jobs with their last results.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use artsync_config::{
    JobEntry, OnConnect, Paths, UiState, change_group, create_job, is_valid_name, job_file,
    move_job, remove_job,
};
use artsync_core::engine::Series;
use artsync_core::format::human_bytes;
use artsync_core::names::{show, visible};
use artsync_core::task::{Done, Origin, Phase, Task};
use eframe::egui::{self, RichText, Ui};

use crate::app::{App, Request};
use crate::data::{Data, TargetState};
use crate::schedule_form::ScheduleForm;
use crate::widgets::{
    self, Tone, cell, colored, duration, keep_widths, status_icon, status_tone, when,
};

const COLUMNS: [&str; 7] = [
    "Name", "Source", "Target", "Last run", "Result", "Next run", "Status",
];
const WIDTHS: [f32; 7] = [220.0, 215.0, 215.0, 185.0, 90.0, 125.0, 150.0];

#[derive(Default)]
pub struct JobList {
    selected: BTreeSet<PathBuf>,
    /// Start of a selection with Shift.
    anchor: Option<PathBuf>,
    dialog: Option<Dialog>,
}

enum Dialog {
    Series {
        title: String,
        files: Vec<PathBuf>,
        disabled: usize,
        /// Job and command.
        commands: Vec<(String, String)>,
        /// Fingerprints of the commands by file.
        fingerprints: BTreeMap<PathBuf, String>,
        ask: bool,
        allow_hooks: bool,
        parallel: bool,
    },
    Schedule {
        group: Vec<String>,
        form: ScheduleForm,
        sequential: bool,
        /// Jobs with commands that were not approved.
        not_approved: Vec<String>,
        error: Option<String>,
    },
    Move {
        file: PathBuf,
        group: String,
        key: String,
        /// Keep the original.
        copy: bool,
        error: Option<String>,
    },
    Delete(Vec<PathBuf>),
}

enum Row<'a> {
    Group { path: Vec<String>, jobs: usize },
    Job(&'a JobEntry),
}

/// Everything about a job that is shown and sorted by.
struct Shown {
    task: Option<Arc<Task>>,
    last: Option<(jiff::Timestamp, u64, String)>,
}

impl JobList {
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        data: &Data,
        tasks: &[Arc<Task>],
        paths: &Paths,
        state: &mut UiState,
        requests: &mut Vec<Request>,
    ) {
        self.selected
            .retain(|p| data.tree.jobs.iter().any(|e| e.path == *p));
        self.toolbar(ui, data, tasks, requests);
        ui.separator();
        if !data.tree.errors.is_empty() {
            let n = data.tree.errors.len();
            let title = colored(ui, Tone::Bad, format!("⚠ {n} files cannot be used"));
            egui::CollapsingHeader::new(title)
                .id_salt("broken")
                .show(ui, |ui| {
                    for e in &data.tree.errors {
                        ui.label(visible(&e.to_string()));
                    }
                });
        }
        if data.tree.jobs.is_empty() {
            welcome(ui, paths, requests);
        } else {
            self.table(ui, data, tasks, state, requests);
        }
        self.dialogs(ui.ctx(), data, paths, requests);
    }

    fn toolbar(
        &mut self,
        ui: &mut Ui,
        data: &Data,
        tasks: &[Arc<Task>],
        requests: &mut Vec<Request>,
    ) {
        let selected: Vec<&JobEntry> = data
            .tree
            .jobs
            .iter()
            .filter(|e| self.selected.contains(&e.path))
            .collect();
        let one = match selected.as_slice() {
            [e] => Some(*e),
            _ => None,
        };
        let running: Vec<_> = selected
            .iter()
            .filter_map(|e| App::task(tasks, &e.path))
            .filter(|t| t.is_active())
            .collect();
        ui.horizontal_wrapped(|ui| {
            let button = |ui: &mut Ui, on: bool, text: &str| {
                ui.add_enabled(on, egui::Button::new(text)).clicked()
            };
            if button(ui, one.is_some(), "Compare")
                && let Some(e) = one
            {
                requests.push(Request::Compare {
                    file: e.path.clone(),
                    delete_first: false,
                });
            }
            let can_run = selected.iter().any(|e| e.job.enabled) && running.is_empty();
            if button(ui, can_run, "▶ Run") {
                self.run(&selected, "Run the selected jobs", requests);
            }
            if button(ui, !running.is_empty(), "⏹ Stop") {
                running.iter().for_each(|t| t.stop());
            }
            ui.separator();
            if button(ui, one.is_some(), "Edit")
                && let Some(e) = one
            {
                requests.push(Request::Edit(e.path.clone()));
            }
            if button(ui, true, "New") {
                requests.push(Request::New(one.map_or(Vec::new(), |e| e.group.clone())));
            }
            if button(ui, true, "Import…") {
                requests.push(Request::Import);
            }
            if button(ui, true, "History") {
                requests.push(Request::History(one.map(JobEntry::id)));
            }
            ui.separator();
            if button(ui, !data.tree.jobs.is_empty(), "Run all…") {
                let all: Vec<_> = data.tree.jobs.iter().collect();
                self.series(&all, "Run all jobs", false);
            }
        });
    }

    fn run(&mut self, jobs: &[&JobEntry], title: &str, requests: &mut Vec<Request>) {
        if let [e] = jobs {
            requests.push(Request::Run {
                file: e.path.clone(),
                compared: None,
                delete_first: false,
            });
        } else {
            self.series(jobs, title, false);
        }
    }

    fn series(&mut self, jobs: &[&JobEntry], title: &str, parallel: bool) {
        let enabled = || jobs.iter().filter(|e| e.job.enabled);
        self.dialog = Some(Dialog::Series {
            title: title.to_owned(),
            files: enabled().map(|e| e.path.clone()).collect(),
            disabled: jobs.len() - enabled().count(),
            commands: enabled()
                .flat_map(|e| {
                    let all = e.job.hooks.all();
                    let commands = all.into_iter().flat_map(|(_, c)| c.to_vec());
                    commands.map(|c| (e.id(), c)).collect::<Vec<_>>()
                })
                .collect(),
            fingerprints: enabled()
                .filter(|e| !e.job.hooks.is_empty())
                .map(|e| (e.path.clone(), e.job.hooks.fingerprint()))
                .collect(),
            ask: true,
            allow_hooks: false,
            parallel,
        });
    }

    fn table(
        &mut self,
        ui: &mut Ui,
        data: &Data,
        tasks: &[Arc<Task>],
        state: &mut UiState,
        requests: &mut Vec<Request>,
    ) {
        let shown: BTreeMap<&Path, Shown> = data
            .tree
            .jobs
            .iter()
            .map(|e| {
                let last = data
                    .last_run(&e.path)
                    .map(|r| (r.started, r.duration_ms, r.status.to_string()));
                let task = App::task(tasks, &e.path);
                (e.path.as_path(), Shown { task, last })
            })
            .collect();
        let rows = rows(data, &shown, state);
        let order: Vec<&JobEntry> = rows
            .iter()
            .filter_map(|r| match r {
                Row::Job(e) => Some(*e),
                Row::Group { .. } => None,
            })
            .collect();
        let mut widths = Vec::new();
        let mut toggle = None;
        let mut sort = None;
        let row_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
        let modifiers = ui.input(|i| i.modifiers);
        widgets::table(ui, state, "jobs", &WIDTHS)
            .header(row_height, |mut h| {
                for name in COLUMNS {
                    let (_, r) = h.col(|ui| {
                        let arrow = match &state.sort {
                            Some((c, descending)) if c == name => {
                                if *descending {
                                    " ⏷"
                                } else {
                                    " ⏶"
                                }
                            }
                            _ => "",
                        };
                        ui.strong(format!("{name}{arrow}"));
                    });
                    if r.clicked() {
                        sort = Some(name);
                    }
                }
            })
            .body(|body| {
                widths = body.widths().to_vec();
                body.rows(row_height, rows.len(), |mut row| match &rows[row.index()] {
                    Row::Group { path, jobs } => {
                        let id = path.join("/");
                        let is_closed = state.closed_groups.contains(&id);
                        row.col(|ui| {
                            ui.add_space((path.len() as f32 - 1.0) * 16.0);
                            let arrow = if is_closed { "⏵" } else { "⏷" };
                            let name = path.last().map_or("", String::as_str);
                            cell(
                                ui,
                                RichText::new(format!("{arrow} {}", visible(name))).strong(),
                            );
                        });
                        row.col(|ui| {
                            cell(ui, colored(ui, Tone::Weak, widgets::count(*jobs, "job")));
                        });
                        for _ in 2..COLUMNS.len() {
                            row.col(|_| {});
                        }
                        let r = row.response();
                        if r.clicked() {
                            toggle = Some(id.clone());
                        }
                        r.context_menu(|ui| {
                            let members: Vec<&JobEntry> = data
                                .tree
                                .jobs
                                .iter()
                                .filter(|e| e.group.starts_with(path))
                                .collect();
                            if ui.button("Run group…").clicked() {
                                let parallel = data
                                    .tree
                                    .groups
                                    .get(path)
                                    .is_some_and(|g| !g.run_sequential);
                                self.series(&members, &format!("Run the group {id}"), parallel);
                            }
                            if ui.button("Schedule…").clicked() {
                                self.dialog = Some(schedule_of(path, &members, data));
                            }
                            if ui.button("Select all jobs").clicked() {
                                self.selected = members.iter().map(|e| e.path.clone()).collect();
                            }
                            if ui.button("New job here").clicked() {
                                requests.push(Request::New(path.clone()));
                            }
                            if ui.button("History").clicked() {
                                requests.push(Request::History(Some(format!("{id}/"))));
                            }
                        });
                    }
                    Row::Job(e) => {
                        row.set_selected(self.selected.contains(&e.path));
                        job_row(&mut row, e, &shown[e.path.as_path()], data);
                        let r = row.response();
                        if r.double_clicked() {
                            requests.push(Request::Show(e.path.clone()));
                        } else if r.clicked() {
                            self.select(e, &order, modifiers);
                        }
                        if r.secondary_clicked() && !self.selected.contains(&e.path) {
                            self.select(e, &order, egui::Modifiers::NONE);
                        }
                        r.context_menu(|ui| self.menu(ui, e, data, requests));
                    }
                });
            });
        keep_widths(state, "jobs", &widths);
        if let Some(id) = toggle
            && !state.closed_groups.remove(&id)
        {
            state.closed_groups.insert(id);
        }
        if let Some(name) = sort {
            // Ascending, descending, order of the groups.
            state.sort = match state.sort.take() {
                Some((c, false)) if c == name => Some((c, true)),
                Some((c, true)) if c == name => None,
                _ => Some((name.to_owned(), false)),
            };
        }
    }

    fn select(&mut self, e: &JobEntry, order: &[&JobEntry], m: egui::Modifiers) {
        let position = |p: &Path| order.iter().position(|e| e.path == p);
        if m.shift
            && let Some(a) = self.anchor.as_deref().and_then(position)
            && let Some(b) = position(&e.path)
        {
            let range = &order[a.min(b)..=a.max(b)];
            self.selected = range.iter().map(|e| e.path.clone()).collect();
            return;
        }
        if !m.command {
            self.selected.clear();
        }
        if !self.selected.remove(&e.path) {
            self.selected.insert(e.path.clone());
        }
        self.anchor = Some(e.path.clone());
    }

    fn menu(&mut self, ui: &mut Ui, e: &JobEntry, data: &Data, requests: &mut Vec<Request>) {
        let file = || e.path.clone();
        if self.selected.len() > 1 {
            let jobs = data.tree.jobs.iter();
            let selected: Vec<_> = jobs.filter(|e| self.selected.contains(&e.path)).collect();
            if ui.button("Run the selected jobs…").clicked() {
                self.series(&selected, "Run the selected jobs", false);
            }
            if ui.button("Delete the selected jobs…").clicked() {
                self.dialog = Some(Dialog::Delete(self.selected.iter().cloned().collect()));
            }
            return;
        }
        if ui.button("Compare").clicked() {
            requests.push(Request::Compare {
                file: file(),
                delete_first: false,
            });
        }
        if ui
            .add_enabled(e.job.enabled, egui::Button::new("Run"))
            .clicked()
        {
            self.run(&[e], "", requests);
        }
        ui.separator();
        if ui.button("Edit").clicked() {
            requests.push(Request::Edit(file()));
        }
        if ui.button("Duplicate…").clicked() {
            self.dialog = Some(Dialog::Move {
                file: file(),
                group: e.group.join("/"),
                key: format!("{} copy", e.key),
                copy: true,
                error: None,
            });
        }
        if ui.button("Move or rename…").clicked() {
            self.dialog = Some(Dialog::Move {
                file: file(),
                group: e.group.join("/"),
                key: e.key.clone(),
                copy: false,
                error: None,
            });
        }
        if ui.button("Delete…").clicked() {
            self.dialog = Some(Dialog::Delete(vec![file()]));
        }
        ui.separator();
        if ui.button("Open source").clicked() {
            widgets::open(&e.job.source);
        }
        if ui.button("Open target").clicked() {
            widgets::open(&e.job.target);
        }
        if ui.button("History").clicked() {
            requests.push(Request::History(Some(e.id())));
        }
    }

    fn dialogs(
        &mut self,
        ctx: &egui::Context,
        data: &Data,
        paths: &Paths,
        requests: &mut Vec<Request>,
    ) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let mut close = false;
        let r = egui::Modal::new(egui::Id::unique("jobs-dialog")).show(ctx, |ui| {
            ui.set_width(500.0);
            close = match &mut dialog {
                Dialog::Series { .. } => series_dialog(ui, &mut dialog, requests),
                Dialog::Move { .. } => move_dialog(ui, &mut dialog, data, paths, requests),
                Dialog::Schedule { .. } => schedule_dialog(ui, &mut dialog, paths, requests),
                Dialog::Delete(files) => delete_dialog(ui, files, data, requests),
            };
        });
        if !close && !r.should_close() {
            self.dialog = Some(dialog);
        }
    }
}

fn welcome(ui: &mut Ui, paths: &Paths, requests: &mut Vec<Request>) {
    ui.add_space(60.0);
    ui.vertical_centered(|ui| {
        ui.heading("There are no jobs yet");
        ui.label("A job mirrors a source folder to a target folder.");
        ui.label(colored(
            ui,
            Tone::Weak,
            format!("They are stored in {}", show(&paths.jobs_dir())),
        ));
        ui.add_space(12.0);
        if ui.button("Import from FreeFileSync…").clicked() {
            requests.push(Request::Import);
        }
        if ui.button("Create a job").clicked() {
            requests.push(Request::New(Vec::new()));
        }
    });
}

/// The rows from top to bottom, without what is in closed groups.
fn rows<'a>(data: &'a Data, shown: &BTreeMap<&Path, Shown>, state: &UiState) -> Vec<Row<'a>> {
    let mut jobs: Vec<&JobEntry> = data.tree.jobs.iter().collect();
    if let Some((column, descending)) = &state.sort {
        // Groups stay together, in the order in which they first appear.
        let mut groups: Vec<&[String]> = Vec::new();
        for e in &jobs {
            if !groups.contains(&e.group.as_slice()) {
                groups.push(&e.group);
            }
        }
        let text = |e: &JobEntry| match column.as_str() {
            "Source" => show(&e.job.source).to_lowercase(),
            "Target" => show(&e.job.target).to_lowercase(),
            "Last run" => {
                let last = shown[e.path.as_path()].last.as_ref();
                last.map_or(String::new(), |l| format!("{:020}", l.0.as_millisecond()))
            }
            "Result" => {
                let last = shown[e.path.as_path()].last.as_ref();
                last.map_or(String::new(), |l| l.2.clone())
            }
            "Next run" => {
                // Those without one come last.
                let next = data.next_runs.get(&e.path);
                next.map_or("~".into(), |n| format!("{:020}", n.at.as_millisecond()))
            }
            _ => e.job.name.to_lowercase(),
        };
        jobs.sort_by(|a, b| {
            let group = |e: &JobEntry| groups.iter().position(|g| *g == e.group);
            let order = text(a).cmp(&text(b));
            group(a)
                .cmp(&group(b))
                .then(if *descending { order.reverse() } else { order })
        });
    }
    let mut out = Vec::new();
    let mut current: &[String] = &[];
    for e in jobs {
        let same = current
            .iter()
            .zip(&e.group)
            .take_while(|(a, b)| a == b)
            .count();
        let closed = |n: usize| state.closed_groups.contains(&e.group[..n].join("/"));
        for n in same + 1..=e.group.len() {
            if !(1..n).any(closed) {
                let path = e.group[..n].to_vec();
                let all = data.tree.jobs.iter();
                let jobs = all.filter(|j| j.group.starts_with(&path)).count();
                out.push(Row::Group { path, jobs });
            }
        }
        current = &e.group;
        if !(1..=e.group.len()).any(closed) {
            out.push(Row::Job(e));
        }
    }
    out
}

fn job_row(row: &mut egui_extras::TableRow<'_, '_>, e: &JobEntry, s: &Shown, data: &Data) {
    row.col(|ui| {
        ui.add_space(e.group.len() as f32 * 16.0 + 4.0);
        let name = visible(&e.job.name);
        if e.job.enabled {
            cell(ui, name);
        } else {
            cell(ui, colored(ui, Tone::Weak, format!("{name} (disabled)")));
        }
    });
    row.col(|ui| {
        cell(ui, show(&e.job.source));
    });
    row.col(|ui| {
        match data.targets.get(&e.path) {
            Some(TargetState::Missing(why)) => {
                cell(ui, colored(ui, Tone::Bad, "✖")).on_hover_text(visible(why));
            }
            _ => {
                cell(ui, colored(ui, Tone::Good, "✔")).on_hover_text("The device is connected");
            }
        }
        cell(ui, show(&e.job.target));
    });
    row.col(|ui| match &s.last {
        Some((t, ms, _)) => {
            let took = duration(std::time::Duration::from_millis(*ms));
            cell(ui, format!("{}  ({took})", when(*t)));
        }
        None => {
            cell(ui, colored(ui, Tone::Weak, "never"));
        }
    });
    row.col(|ui| {
        if let Some((_, _, status)) = &s.last {
            let text = format!("{} {status}", status_icon(status));
            cell(ui, colored(ui, status_tone(status), text));
        }
    });
    row.col(|ui| {
        if let Some(n) = data.next_runs.get(&e.path) {
            let mut why = n.schedule.clone();
            if let Some(g) = &n.group {
                why += &format!(" (group {})", visible(g));
            }
            cell(ui, when(n.at)).on_hover_text(why);
        } else if e.job.enabled {
            match e.job.automation.on_connect {
                OnConnect::Nothing => {}
                OnConnect::Ask => {
                    cell(ui, "asks when connected");
                }
                OnConnect::Run => {
                    cell(ui, "when connected");
                }
            }
        }
    });
    row.col(|ui| {
        if let Some(t) = &s.task {
            task_state(ui, t);
        }
    });
}

/// What a task is doing, in one line.
fn task_state(ui: &mut Ui, t: &Task) {
    let progress = t.progress();
    let s = t.state();
    if s.phase != Phase::Done && t.is_stopping() {
        cell(ui, colored(ui, Tone::Warn, "stopping …"));
        return;
    }
    match (s.phase, progress) {
        (Phase::Queued, _) => {
            cell(ui, colored(ui, Tone::Weak, "queued"));
        }
        (Phase::Commands, _) => {
            cell(ui, "running commands");
        }
        (Phase::Scanning, _) => {
            let n = s.scan.as_ref().map_or(0, |c| {
                c.entries_seen.load(std::sync::atomic::Ordering::Relaxed)
            });
            cell(ui, format!("scanning, {n} entries"));
        }
        (Phase::Asking, _) => {
            cell(ui, colored(ui, Tone::Warn, "waiting for you"));
        }
        (Phase::Running, _) if s.paused.is_some() => {
            let full = s.paused != Some(artsync_core::exec::PauseReason::User);
            let text = if full {
                "paused (target full)"
            } else {
                "paused"
            };
            cell(ui, colored(ui, Tone::Warn, text));
        }
        (Phase::Running, Some(p)) => {
            let bar = egui::ProgressBar::new(p.fraction())
                .text(format!("{}/s", human_bytes(p.rate as u64)));
            ui.add(bar);
        }
        (Phase::Running, None) => {}
        (Phase::Done, _) => match &s.done {
            Some(Done::Compared) => {
                cell(ui, "compared");
            }
            Some(Done::NotStarted(why)) => {
                let text = colored(ui, Tone::Warn, "not started");
                let r = cell(ui, text);
                if !why.is_empty() {
                    r.on_hover_text(visible(&why.join("; ")));
                }
            }
            Some(Done::Failed(e)) => {
                cell(ui, colored(ui, Tone::Bad, "error")).on_hover_text(visible(e));
            }
            // In the column for the result.
            Some(Done::Finished { .. }) | None => {}
        },
    }
}

fn series_dialog(ui: &mut Ui, d: &mut Dialog, requests: &mut Vec<Request>) -> bool {
    let Dialog::Series {
        title,
        files,
        disabled,
        commands,
        fingerprints,
        ask,
        allow_hooks,
        parallel,
    } = d
    else {
        return true;
    };
    ui.heading(visible(title));
    let mut text = format!("{}.", widgets::count(files.len(), "job"));
    if *disabled > 0 {
        text += &format!(" {disabled} are disabled and skipped.");
    }
    ui.label(text);
    ui.label("A job that fails or cannot start does not stop the others.");
    ui.checkbox(
        parallel,
        "Run jobs with different target devices at the same time",
    );
    ui.add_space(6.0);
    ui.radio_value(ask, true, "Show me every plan before it is executed");
    ui.radio_value(ask, false, "Run without asking");
    if !*ask {
        ui.indent("unattended", |ui| {
            ui.label(
                "Files are overwritten and deleted without further questions. A job that violates \
                 a safety rule, e.g. too many deletions or a missing disk, is not executed.",
            );
            if !commands.is_empty() {
                ui.label("These jobs contain commands:");
                egui::ScrollArea::vertical()
                    .max_height(140.0)
                    .show(ui, |ui| {
                        for (id, c) in commands.iter() {
                            ui.label(format!("{}:", visible(id)));
                            ui.monospace(visible(c));
                        }
                    });
                ui.checkbox(allow_hooks, "Execute these commands");
                if !*allow_hooks {
                    ui.label(colored(
                        ui,
                        Tone::Warn,
                        "Without this, these jobs do not start.",
                    ));
                }
            }
        });
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let start = ui.add_enabled(!files.is_empty(), egui::Button::new("▶ Start"));
        if start.clicked() {
            requests.push(Request::RunSeries(Series {
                files: files.clone(),
                ask: *ask,
                approved: if *allow_hooks {
                    fingerprints.clone()
                } else {
                    BTreeMap::new()
                },
                parallel: *parallel,
                origin: Origin::User,
            }));
            return true;
        }
        ui.button("Cancel").clicked()
    })
    .inner
}

fn schedule_of(group: &[String], members: &[&JobEntry], data: &Data) -> Dialog {
    let options = data.tree.groups.get(group);
    let not_approved = members.iter().filter(|e| {
        e.job.enabled && !e.job.hooks.is_empty() && !e.job.automation.approves(&e.job.hooks)
    });
    Dialog::Schedule {
        group: group.to_vec(),
        form: ScheduleForm::of(options.and_then(|o| o.schedule.as_ref())),
        sequential: options.is_none_or(|o| o.run_sequential),
        not_approved: not_approved.map(|e| visible(&e.job.name)).collect(),
        error: None,
    }
}

fn schedule_dialog(
    ui: &mut Ui,
    d: &mut Dialog,
    paths: &Paths,
    requests: &mut Vec<Request>,
) -> bool {
    let Dialog::Schedule {
        group,
        form,
        sequential,
        not_approved,
        error,
    } = d
    else {
        return true;
    };
    ui.heading(format!(
        "Schedule of the group {}",
        visible(&group.join("/"))
    ));
    ui.label(
        "All enabled jobs of the group run without asking. A job that violates a safety rule \
         is not executed.",
    );
    ui.add_space(6.0);
    egui::Grid::new("group-schedule")
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| form.show(ui));
    let mut parallel = !*sequential;
    ui.checkbox(
        &mut parallel,
        "Run jobs with different target devices at the same time",
    );
    *sequential = !parallel;
    if !not_approved.is_empty() {
        let text = format!(
            "These jobs contain commands that are not approved, and do not start: {}. \
             Approve them in the editor of the job.",
            not_approved.join(", ")
        );
        ui.label(colored(ui, Tone::Warn, text));
    }
    let schedule = form.result();
    if let Some(e) = error.as_ref().or(schedule.as_ref().err()) {
        ui.label(colored(ui, Tone::Bad, visible(e)));
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let save = ui.add_enabled(schedule.is_ok(), egui::Button::new("Save"));
        if save.clicked()
            && let Ok(schedule) = schedule
        {
            let saved = change_group(&paths.jobs_dir(), group, |g| {
                g.schedule = schedule;
                g.run_sequential = *sequential;
            });
            match saved {
                Ok(()) => {
                    requests.push(Request::Refresh);
                    return true;
                }
                Err(e) => *error = Some(e.to_string()),
            }
        }
        ui.button("Cancel").clicked()
    })
    .inner
}

fn move_dialog(
    ui: &mut Ui,
    d: &mut Dialog,
    data: &Data,
    paths: &Paths,
    requests: &mut Vec<Request>,
) -> bool {
    let Dialog::Move {
        file,
        group,
        key,
        copy,
        error,
    } = d
    else {
        return true;
    };
    let title = if *copy {
        "Duplicate the job"
    } else {
        "Move or rename the job"
    };
    ui.heading(title);
    let groups: BTreeSet<String> = data.tree.jobs.iter().map(|e| e.group.join("/")).collect();
    name_and_group(ui, group, key, &groups);
    if *copy {
        ui.label("The copy is disabled until you enable it in the editor.");
    } else {
        ui.label("Earlier runs stay in the history under the old name.");
    }
    if let Some(e) = error {
        ui.label(colored(ui, Tone::Bad, visible(e)));
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let label = if *copy { "Duplicate" } else { "Move" };
        if ui.button(label).clicked() {
            let done = target_file(paths, group, key).and_then(|to| {
                if *copy {
                    let e = data.tree.jobs.iter().find(|e| e.path == *file);
                    let mut job = e.ok_or("the job no longer exists")?.job.clone();
                    job.name = format!("{} (copy)", job.name);
                    // With the same target, both would undo what the other one did.
                    job.enabled = false;
                    // The approval was for the other job.
                    job.automation.approved_commands = None;
                    create_job(&to, &job).map_err(|e| e.to_string())
                } else if to == *file {
                    Ok(())
                } else {
                    move_job(file, &to).map_err(|e| e.to_string())
                }
            });
            match done {
                Ok(()) => {
                    requests.push(Request::Refresh);
                    return true;
                }
                Err(e) => *error = Some(e),
            }
        }
        ui.button("Cancel").clicked()
    })
    .inner
}

/// Fields for the location of a job file.
pub fn name_and_group(
    ui: &mut Ui,
    group: &mut String,
    key: &mut String,
    groups: &BTreeSet<String>,
) {
    egui::Grid::new("location").num_columns(2).show(ui, |ui| {
        let l = ui.label("File name");
        ui.text_edit_singleline(key).labelled_by(l.id);
        ui.end_row();
        let l = ui.label("Group");
        ui.horizontal(|ui| {
            ui.text_edit_singleline(group)
                .labelled_by(l.id)
                .on_hover_text("Empty for no group; NAS/Photos is a group within NAS");
            egui::ComboBox::from_id_salt("groups")
                .selected_text("existing")
                .show_ui(ui, |ui| {
                    for g in groups {
                        let name = if g.is_empty() { "(no group)" } else { g };
                        if ui.selectable_label(g == group, visible(name)).clicked() {
                            group.clone_from(g);
                        }
                    }
                });
        });
        ui.end_row();
    });
}

pub fn target_file(paths: &Paths, group: &str, key: &str) -> Result<PathBuf, String> {
    let groups: Vec<String> = group
        .split('/')
        .map(|g| g.trim().to_owned())
        .filter(|g| !g.is_empty())
        .collect();
    let key = key.trim();
    match groups
        .iter()
        .map(String::as_str)
        .chain([key])
        .find(|n| !is_valid_name(n))
    {
        Some(n) => Err(format!("{n:?} cannot be used as a name")),
        None => Ok(job_file(&paths.jobs_dir(), &groups, key)),
    }
}

fn delete_dialog(ui: &mut Ui, files: &[PathBuf], data: &Data, requests: &mut Vec<Request>) -> bool {
    ui.heading("Delete jobs?");
    for f in files {
        let name = data.tree.jobs.iter().find(|e| e.path == *f);
        ui.label(name.map_or_else(|| show(f), |e| visible(&e.job.name)));
    }
    ui.label(
        "Only the settings are deleted, not the files in source and target. This cannot be undone.",
    );
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui.button("Delete").clicked() {
            for f in files {
                if let Err(e) = remove_job(f) {
                    requests.push(Request::Error(e.to_string()));
                }
            }
            requests.push(Request::Refresh);
            return true;
        }
        ui.button("Cancel").clicked()
    })
    .inner
}
