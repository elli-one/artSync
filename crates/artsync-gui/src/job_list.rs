//! The main view: all jobs with their last results.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use artsync_config::{
    Color, GroupColors, Job, JobEntry, JobIcon, OnConnect, Paths, UiState, change_group,
    create_group, create_job, is_valid_name, job_file, load_job, move_job, remove_group,
    remove_job, rename_group, save_job,
};
use artsync_core::engine::Series;
use artsync_core::format::human_bytes;
use artsync_core::history;
use artsync_core::names::{show, visible};
use artsync_core::task::{Done, Origin, Phase, Task};
use eframe::egui::{self, RichText, Ui};

use crate::app::{App, Request};
use crate::appearance::{bold, color_picker, icon_picker, icon_text, rgb, row_fill};
use crate::data::{Data, Outdated, TargetState};
use crate::layout::{self, Page, button, button_if, card, field, list, primary, push, row};
use crate::schedule_form::ScheduleForm;
use crate::widgets::{
    self, Tone, cell, colored, column_name, duration, icon, keep_widths, menu_item, menu_item_if,
    status_icon, status_tone, when,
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
    NewGroup {
        /// The group in which it is created; empty for none.
        parent: String,
        name: String,
        error: Option<String>,
    },
    DeleteGroup {
        group: Vec<String>,
        error: Option<String>,
    },
    RenameGroup {
        group: Vec<String>,
        name: String,
        error: Option<String>,
    },
    Colors {
        group: Vec<String>,
        background: Option<Color>,
        text: Option<Color>,
        error: Option<String>,
    },
    Outdated {
        group: Vec<String>,
        choice: Limit,
        /// For `Limit::Own`.
        days: u32,
        /// What applies without a setting of the group.
        inherited: Option<u32>,
        error: Option<String>,
    },
    Icon {
        files: Vec<PathBuf>,
        icon: Option<JobIcon>,
    },
}

/// When the backups of a group are outdated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Limit {
    Inherited,
    Own,
    Never,
}

enum Row<'a> {
    Group { path: Vec<String>, jobs: usize },
    Job(&'a JobEntry),
}

/// Everything about a job that is shown and sorted by.
struct Shown {
    task: Option<Arc<Task>>,
    last: Option<(jiff::Timestamp, u64, String)>,
    outdated: Option<Outdated>,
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
        let select_all = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::A);
        if self.dialog.is_none()
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input_mut(|i| i.consume_shortcut(&select_all))
        {
            self.selected = data.tree.jobs.iter().map(|e| e.path.clone()).collect();
        }
        Page::show(ui, |ui, page| {
            card(ui, |ui| self.toolbar(ui, data, tasks, state, requests));
            if !data.tree.errors.is_empty() {
                card(ui, |ui| broken(ui, data));
            }
            page.rest(ui, 200.0, |ui| {
                if data.tree.jobs.is_empty() && data.tree.folders.is_empty() {
                    if welcome(ui, paths, requests) {
                        self.dialog = Some(new_group(&[]));
                    }
                } else {
                    self.table(ui, data, tasks, state, requests);
                }
            });
        });
        self.dialogs(ui.ctx(), data, tasks, paths, state, requests);
    }

    fn toolbar(
        &mut self,
        ui: &mut Ui,
        data: &Data,
        tasks: &[Arc<Task>],
        state: &UiState,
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
            let can_run = selected.iter().any(|e| e.job.enabled) && running.is_empty();
            let label = match selected.len() {
                0 | 1 => "Run".to_owned(),
                n => format!("Run selected ({n})"),
            };
            if primary(ui, can_run, Some(icon::RUN), &label)
                .on_hover_text("Runs the selected jobs. Select several with Ctrl, Shift or Ctrl+A.")
                .clicked()
            {
                self.run(&selected, state.confirm_run, requests);
            }
            if button_if(ui, one.is_some(), icon::COMPARE, "Compare")
                .on_hover_text("Show what a run would do; changes nothing")
                .clicked()
                && let Some(e) = one
            {
                requests.push(Request::Compare {
                    file: e.path.clone(),
                    delete_first: false,
                });
            }
            if button_if(ui, !running.is_empty(), icon::STOP, "Stop").clicked() {
                running.iter().for_each(|t| t.stop());
            }
            ui.add_space(12.0);
            if button_if(ui, one.is_some(), icon::EDIT, "Edit").clicked()
                && let Some(e) = one
            {
                requests.push(Request::Edit(e.path.clone()));
            }
            if button_if(ui, !selected.is_empty(), icon::DELETE, "Delete").clicked() {
                self.dialog = Some(Dialog::Delete(self.selected.iter().cloned().collect()));
            }
            ui.add_space(12.0);
            if button(ui, icon::NEW, "New job").clicked() {
                requests.push(Request::New(one.map_or(Vec::new(), |e| e.group.clone())));
            }
            if button(ui, icon::NEW_GROUP, "New group")
                .on_hover_text("Groups keep jobs together, e.g. all jobs of a backup disk")
                .clicked()
            {
                self.dialog = Some(new_group(&[]));
            }
        });
    }

    /// Starts one job, or several one after the other.
    fn run(&mut self, jobs: &[&JobEntry], confirm: bool, requests: &mut Vec<Request>) {
        if let [e] = jobs {
            requests.push(Request::RunNow(e.path.clone()));
            return;
        }
        let enabled: Vec<_> = jobs.iter().filter(|e| e.job.enabled).collect();
        let with_commands: Vec<&JobEntry> = enabled
            .iter()
            .map(|e| **e)
            .filter(|e| !e.job.hooks.is_empty())
            .collect();
        let approves = |e: &&JobEntry| e.job.automation.approves(&e.job.hooks);
        // Commands are only executed if the user has seen them.
        if confirm || !with_commands.iter().all(approves) {
            self.series(jobs, "Run the selected jobs", false);
            return;
        }
        let fingerprint = |e: &&JobEntry| (e.path.clone(), e.job.hooks.fingerprint());
        requests.push(Request::RunSeries(Series {
            files: enabled.iter().map(|e| e.path.clone()).collect(),
            ask: false,
            approved: with_commands.iter().map(fingerprint).collect(),
            parallel: false,
            origin: Origin::User,
        }));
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
        let now = jiff::Timestamp::now();
        let shown: BTreeMap<&Path, Shown> = data
            .tree
            .jobs
            .iter()
            .map(|e| {
                let last = data
                    .last_run(&e.path)
                    .map(|r| (r.started, r.duration_ms, r.status.to_string()));
                let task = App::task(tasks, &e.path);
                let shown = Shown {
                    task,
                    last,
                    outdated: data.outdated(e, now),
                };
                (e.path.as_path(), shown)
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
        let mut closed_groups = None;
        let dark = ui.visuals().dark_mode;
        let mut sort = None;
        let look = state.look.clone();
        let row_height = widgets::table_style(ui, &look);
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
                        column_name(ui, &look, format!("{name}{arrow}"));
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
                        let colors = data.tree.colors(path);
                        let mut background = None;
                        row.col(|ui| {
                            background = Some(reserve_background(ui));
                            ui.add_space((path.len() as f32 - 1.0) * 16.0);
                            let arrow = if is_closed { "⏵" } else { "⏷" };
                            let name = path.last().map_or("", String::as_str);
                            ui.label(arrow);
                            ui.label(icon::FOLDER.text(ui));
                            let mut name = RichText::new(visible(name)).font(bold(look.table_font));
                            if let Some(c) = colors.text {
                                name = name.color(rgb(c, dark));
                            }
                            cell(ui, name);
                        });
                        row.col(|ui| {
                            cell(ui, colored(ui, Tone::Weak, widgets::count(*jobs, "job")));
                        });
                        for name in &COLUMNS[2..COLUMNS.len() - 1] {
                            row.col(|ui| {
                                if *name == "Last run" {
                                    group_outdated(ui, path, data, &shown);
                                }
                            });
                        }
                        row.col(|ui| group_state(ui, path, data, &shown));
                        let r = row.response();
                        paint_background(background, &r, colors, dark, false);
                        widgets::row_frame(&r, &look, false);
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
                            let has_jobs = !members.is_empty();
                            if menu_item_if(ui, has_jobs, icon::RUN, "Run group…").clicked() {
                                let parallel = data
                                    .tree
                                    .groups
                                    .get(path)
                                    .is_some_and(|g| !g.run_sequential);
                                self.series(&members, &format!("Run the group {id}"), parallel);
                            }
                            if menu_item(ui, icon::SCHEDULE, "Schedule…").clicked() {
                                self.dialog = Some(schedule_of(path, &members, data));
                            }
                            if menu_item_if(ui, has_jobs, icon::SELECT, "Select all jobs").clicked()
                            {
                                self.selected = members.iter().map(|e| e.path.clone()).collect();
                            }
                            if menu_item(ui, icon::NEW, "New job here").clicked() {
                                requests.push(Request::New(path.clone()));
                            }
                            if menu_item(ui, icon::NEW_GROUP, "New group here…").clicked() {
                                self.dialog = Some(new_group(path));
                            }
                            if menu_item(ui, icon::HISTORY, "History").clicked() {
                                requests.push(Request::History(Some(format!("{id}/"))));
                            }
                            ui.separator();
                            let is_on = |on: bool| members.iter().any(|e| e.job.enabled == on);
                            for (on, icon, text) in [
                                (true, icon::ENABLE, "Enable all jobs"),
                                (false, icon::DISABLE, "Disable all jobs"),
                            ] {
                                if menu_item_if(ui, is_on(!on), icon, text).clicked() {
                                    enable(&members, on, requests);
                                }
                            }
                            ui.separator();
                            if menu_item(ui, icon::OPEN_ALL, "Expand all groups").clicked() {
                                closed_groups = Some(BTreeSet::new());
                            }
                            if menu_item(ui, icon::CLOSE_ALL, "Collapse all groups").clicked() {
                                let all = data.tree.folders.iter().map(|f| f.join("/"));
                                closed_groups = Some(all.collect());
                            }
                            ui.separator();
                            if menu_item(ui, icon::COLORS, "Colors…").clicked() {
                                let own = data.tree.groups.get(path);
                                self.dialog = Some(Dialog::Colors {
                                    group: path.clone(),
                                    background: own.and_then(|g| g.background),
                                    text: own.and_then(|g| g.text),
                                    error: None,
                                });
                            }
                            if menu_item(ui, icon::OUTDATED, "Outdated backups…").clicked() {
                                self.dialog = Some(outdated_of(path, data));
                            }
                            if menu_item(ui, icon::EDIT, "Rename…").clicked() {
                                self.dialog = Some(Dialog::RenameGroup {
                                    group: path.clone(),
                                    name: path.last().cloned().unwrap_or_default(),
                                    error: None,
                                });
                            }
                            let is_below =
                                |f: &Vec<String>| f.len() > path.len() && f.starts_with(path);
                            let is_empty = !has_jobs && !data.tree.folders.iter().any(is_below);
                            if menu_item_if(ui, is_empty, icon::DELETE, "Delete empty group…")
                                .clicked()
                            {
                                self.dialog = Some(Dialog::DeleteGroup {
                                    group: path.clone(),
                                    error: None,
                                });
                            }
                        });
                    }
                    Row::Job(e) => {
                        let is_selected = self.selected.contains(&e.path);
                        row.set_selected(is_selected);
                        let colors = data.tree.colors(&e.group);
                        let background =
                            job_row(&mut row, e, &shown[e.path.as_path()], data, colors);
                        let r = row.response();
                        paint_background(background, &r, colors, dark, is_selected);
                        widgets::row_frame(&r, &look, is_selected);
                        if r.double_clicked() {
                            requests.push(Request::Show(e.path.clone()));
                        } else if r.clicked() {
                            self.select(e, &order, modifiers);
                        }
                        if r.secondary_clicked() && !self.selected.contains(&e.path) {
                            self.select(e, &order, egui::Modifiers::NONE);
                        }
                        r.context_menu(|ui| {
                            self.menu(ui, e, data, state.confirm_run, requests);
                        });
                    }
                });
            });
        keep_widths(ui, state, "jobs", &widths);
        if let Some(id) = toggle
            && !state.closed_groups.remove(&id)
        {
            state.closed_groups.insert(id);
        }
        if let Some(c) = closed_groups {
            state.closed_groups = c;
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

    fn menu(
        &mut self,
        ui: &mut Ui,
        e: &JobEntry,
        data: &Data,
        confirm: bool,
        requests: &mut Vec<Request>,
    ) {
        let file = || e.path.clone();
        if self.selected.len() > 1 {
            let jobs = data.tree.jobs.iter();
            let selected: Vec<_> = jobs.filter(|e| self.selected.contains(&e.path)).collect();
            let can_run = selected.iter().any(|e| e.job.enabled);
            if menu_item_if(ui, can_run, icon::RUN, "Run the selected jobs").clicked() {
                self.run(&selected, confirm, requests);
            }
            if menu_item(ui, icon::SCHEDULE, "Run with options…").clicked() {
                self.series(&selected, "Run the selected jobs", false);
            }
            ui.separator();
            let is_on = |on: bool| selected.iter().any(|e| e.job.enabled == on);
            if menu_item_if(ui, is_on(false), icon::ENABLE, "Enable the selected jobs").clicked() {
                enable(&selected, true, requests);
            }
            if menu_item_if(ui, is_on(true), icon::DISABLE, "Disable the selected jobs").clicked() {
                enable(&selected, false, requests);
            }
            if menu_item(ui, icon::SYMBOL, "Symbol…").clicked() {
                self.dialog = Some(Dialog::Icon {
                    files: selected.iter().map(|e| e.path.clone()).collect(),
                    icon: e.job.icon.clone(),
                });
            }
            ui.separator();
            if menu_item(ui, icon::DELETE, "Delete the selected jobs…").clicked() {
                self.dialog = Some(Dialog::Delete(self.selected.iter().cloned().collect()));
            }
            return;
        }
        if menu_item_if(ui, e.job.enabled, icon::RUN, "Run").clicked() {
            self.run(&[e], confirm, requests);
        }
        if menu_item(ui, icon::COMPARE, "Compare").clicked() {
            requests.push(Request::Compare {
                file: file(),
                delete_first: false,
            });
        }
        ui.separator();
        if menu_item(ui, icon::EDIT, "Edit").clicked() {
            requests.push(Request::Edit(file()));
        }
        let (icon, text) = if e.job.enabled {
            (icon::DISABLE, "Disable")
        } else {
            (icon::ENABLE, "Enable")
        };
        if menu_item(ui, icon, text).clicked() {
            enable(&[e], !e.job.enabled, requests);
        }
        if menu_item(ui, icon::SYMBOL, "Symbol…").clicked() {
            self.dialog = Some(Dialog::Icon {
                files: vec![file()],
                icon: e.job.icon.clone(),
            });
        }
        if menu_item(ui, icon::COPY, "Duplicate…").clicked() {
            self.dialog = Some(Dialog::Move {
                file: file(),
                group: e.group.join("/"),
                key: format!("{} copy", e.key),
                copy: true,
                error: None,
            });
        }
        if menu_item(ui, icon::MOVE, "Move or rename…").clicked() {
            self.dialog = Some(Dialog::Move {
                file: file(),
                group: e.group.join("/"),
                key: e.key.clone(),
                copy: false,
                error: None,
            });
        }
        if menu_item(ui, icon::DELETE, "Delete…").clicked() {
            self.dialog = Some(Dialog::Delete(vec![file()]));
        }
        ui.separator();
        if menu_item(ui, icon::SOURCE, "Open source").clicked() {
            widgets::open(&e.job.source);
        }
        if menu_item(ui, icon::TARGET, "Open target").clicked() {
            widgets::open(&e.job.target);
        }
        if menu_item(ui, icon::HISTORY, "History").clicked() {
            requests.push(Request::History(Some(e.id())));
        }
    }

    fn dialogs(
        &mut self,
        ctx: &egui::Context,
        data: &Data,
        tasks: &[Arc<Task>],
        paths: &Paths,
        state: &mut UiState,
        requests: &mut Vec<Request>,
    ) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let mut close = false;
        let r = layout::dialog(ctx, "jobs-dialog", 520.0, |ui| {
            close = match &mut dialog {
                Dialog::Series { .. } => series_dialog(ui, &mut dialog, requests),
                Dialog::Move { .. } => move_dialog(ui, &mut dialog, data, paths, requests),
                Dialog::Schedule { .. } => schedule_dialog(ui, &mut dialog, paths, requests),
                Dialog::Delete(files) => delete_dialog(ui, files, data, requests),
                Dialog::NewGroup { .. } => new_group_dialog(ui, &mut dialog, data, paths, requests),
                Dialog::DeleteGroup { group, error } => {
                    delete_group_dialog(ui, group, error, paths, requests)
                }
                Dialog::RenameGroup { .. } => {
                    rename_group_dialog(ui, &mut dialog, tasks, paths, state, requests)
                }
                Dialog::Colors { .. } => colors_dialog(ui, &mut dialog, paths, requests),
                Dialog::Outdated { .. } => outdated_dialog(ui, &mut dialog, paths, requests),
                Dialog::Icon { files, icon } => icon_dialog(ui, files, icon, requests),
            };
        });
        if !close && !r.should_close() {
            self.dialog = Some(dialog);
        }
    }
}

/// Returns whether a group is to be created.
fn welcome(ui: &mut Ui, paths: &Paths, requests: &mut Vec<Request>) -> bool {
    let mut group = false;
    ui.add_space((ui.available_height() * 0.25).min(120.0));
    ui.vertical_centered(|ui| {
        layout::title(ui, "There are no jobs yet");
        ui.label("A job mirrors a source folder to a target folder.");
        let place = show(&paths.jobs_dir());
        layout::note(ui, &format!("They are stored in {place}"));
        ui.add_space(12.0);
        if button(ui, icon::IMPORT, "Import from FreeFileSync…").clicked() {
            requests.push(Request::Import);
        }
        if button(ui, icon::NEW, "Create a job").clicked() {
            requests.push(Request::New(Vec::new()));
        }
        group = button(ui, icon::NEW_GROUP, "Create a group…").clicked();
    });
    group
}

/// Files that cannot be shown as jobs.
fn broken(ui: &mut Ui, data: &Data) {
    let n = data.tree.errors.len();
    let title = colored(ui, Tone::Bad, format!("⚠ {n} files cannot be used"));
    egui::CollapsingHeader::new(title)
        .id_salt("broken")
        .show(ui, |ui| {
            let list = egui::ScrollArea::vertical().max_height(130.0);
            list.show(ui, |ui| {
                for e in &data.tree.errors {
                    ui.label(visible(&e.to_string()));
                }
            });
        });
}

/// All groups as text, and the empty one for jobs without a group.
pub fn groups(data: &Data) -> BTreeSet<String> {
    let all = data.tree.folders.iter().map(|f| f.join("/"));
    all.chain([String::new()]).collect()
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
    for f in &data.tree.folders {
        let is_empty = !data.tree.jobs.iter().any(|j| j.group.starts_with(f));
        let closed = |n: usize| state.closed_groups.contains(&f[..n].join("/"));
        if is_empty && !(1..f.len()).any(closed) {
            let at = place_of(&out, f);
            let path = f.clone();
            out.insert(at, Row::Group { path, jobs: 0 });
        }
    }
    out
}

/// Where a group without jobs belongs: by name among the groups with the same parent.
fn place_of(rows: &[Row<'_>], group: &[String]) -> usize {
    let (name, parent) = group.split_last().expect("a group has a name");
    let is_later = |r: &Row<'_>| match r {
        Row::Group { path, .. } => path
            .split_last()
            .is_some_and(|(n, p)| p == parent && n > name),
        Row::Job(_) => false,
    };
    let is_below_parent = |r: &Row<'_>| match r {
        Row::Group { path, .. } => path.starts_with(parent),
        Row::Job(e) => e.group.starts_with(parent),
    };
    let end = || rows.iter().rposition(is_below_parent).map_or(0, |i| i + 1);
    rows.iter().position(is_later).unwrap_or_else(end)
}

/// Enables or disables jobs in their files as they are now.
fn enable(jobs: &[&JobEntry], on: bool, requests: &mut Vec<Request>) {
    let files = jobs.iter().filter(|e| e.job.enabled != on);
    change_jobs(files.map(|e| e.path.as_path()), requests, |j| {
        j.enabled = on;
    });
}

fn change_jobs<'a>(
    files: impl Iterator<Item = &'a Path>,
    requests: &mut Vec<Request>,
    change: impl Fn(&mut Job),
) {
    let mut errors = Vec::new();
    for f in files {
        let changed = load_job(f).and_then(|mut job| {
            change(&mut job);
            save_job(f, &job)
        });
        errors.extend(changed.err().map(|e| e.to_string()));
    }
    if !errors.is_empty() {
        requests.push(Request::Error(errors.join("\n")));
    }
    requests.push(Request::Refresh);
}

/// A place in the first cell for the background, which has to be below the text. The size of
/// the row is only known at its end.
fn reserve_background(ui: &Ui) -> (egui::Painter, egui::layers::ShapeIdx) {
    let idx = ui.painter().add(egui::Shape::Noop);
    (ui.painter().clone(), idx)
}

fn paint_background(
    reserved: Option<(egui::Painter, egui::layers::ShapeIdx)>,
    row: &egui::Response,
    colors: GroupColors,
    dark: bool,
    is_selected: bool,
) {
    if let Some(c) = colors.background
        && let Some((mut painter, idx)) = reserved
        && !is_selected
        && !row.hovered()
    {
        let rect = row.rect.shrink2(egui::vec2(1.0, 1.5));
        let shape = egui::Shape::rect_filled(rect, 5.0, row_fill(c, dark));
        // Not only the first cell, to which the painter belongs.
        painter.set_clip_rect(row.interact_rect);
        painter.set(idx, shape);
    }
}

/// What the jobs of a group are doing, also if they are not shown.
fn group_state(ui: &mut Ui, group: &[String], data: &Data, shown: &BTreeMap<&Path, Shown>) {
    let members = data.tree.jobs.iter().filter(|e| e.group.starts_with(group));
    let active: Vec<_> = members
        .filter_map(|e| shown[e.path.as_path()].task.as_ref())
        .filter(|t| t.is_active())
        .collect();
    if active.is_empty() {
        return;
    }
    if active.iter().any(|t| t.phase() == Phase::Asking) {
        cell(ui, colored(ui, Tone::Warn, "waiting for you"));
        return;
    }
    let running = active.iter().filter(|t| t.phase() == Phase::Running);
    let running: Vec<f32> = running
        .filter_map(|t| t.progress())
        .map(|p| p.fraction())
        .collect();
    if running.is_empty() {
        cell(ui, format!("{} in progress", active.len()));
        return;
    }
    let mean = running.iter().sum::<f32>() / running.len() as f32;
    let text = format!(
        "{} running · {:.0} %",
        running.len(),
        (mean * 100.0).floor()
    );
    ui.add(egui::ProgressBar::new(mean).text(text));
}

fn outdated_tone(o: Outdated) -> Tone {
    if o.is_long { Tone::Bad } else { Tone::Warn }
}

fn days(n: i64) -> String {
    widgets::count(usize::try_from(n).unwrap_or(0), "day")
}

/// How many jobs of a group are outdated, also if they are not shown.
fn group_outdated(ui: &mut Ui, group: &[String], data: &Data, shown: &BTreeMap<&Path, Shown>) {
    let members = data.tree.jobs.iter().filter(|e| e.group.starts_with(group));
    let outdated: Vec<_> = members
        .filter_map(|e| Some((e, shown[e.path.as_path()].outdated?)))
        .collect();
    if outdated.is_empty() {
        return;
    }
    let is_long = outdated.iter().any(|(_, o)| o.is_long);
    let tone = if is_long { Tone::Bad } else { Tone::Warn };
    let text = format!("⚠ {} outdated", outdated.len());
    cell(ui, colored(ui, tone, text)).on_hover_ui(|ui| {
        const MOST: usize = 12;
        for (e, o) in outdated.iter().take(MOST) {
            let age = o
                .days
                .map_or("never".into(), |n| format!("{} ago", days(n)));
            ui.label(format!("{}: {age}", visible(&e.job.name)));
        }
        if outdated.len() > MOST {
            ui.label(format!("and {} more", outdated.len() - MOST));
        }
    });
}

/// The last run, or how long ago the last successful one was if that is too long.
fn last_run(ui: &mut Ui, s: &Shown) {
    let last = s.last.as_ref().map(|(t, ms, status)| {
        let took = duration(std::time::Duration::from_millis(*ms));
        (format!("{}  ({took})", when(*t)), status)
    });
    let Some(o) = s.outdated else {
        match last {
            Some((text, _)) => cell(ui, text),
            None => cell(ui, colored(ui, Tone::Weak, "never")),
        };
        return;
    };
    let is_good = |status: &str| status == "success" || status == "warnings";
    let text = match (o.days, &last) {
        (Some(n), Some((_, status))) if !is_good(status) => {
            format!("⚠ success {} ago", days(n))
        }
        (Some(n), _) => format!("⚠ {} ago", days(n)),
        (None, Some(_)) => "⚠ never successful".into(),
        (None, None) => "⚠ never".into(),
    };
    let limit = days(o.limit.into());
    cell(ui, colored(ui, outdated_tone(o), text)).on_hover_ui(|ui| {
        if let Some((text, status)) = &last {
            ui.label(format!("Last run: {text}, {status}"));
        }
        ui.label(format!("There should be a successful run every {limit}."));
    });
}

/// Returns the place for the background.
fn job_row(
    row: &mut egui_extras::TableRow<'_, '_>,
    e: &JobEntry,
    s: &Shown,
    data: &Data,
    colors: GroupColors,
) -> Option<(egui::Painter, egui::layers::ShapeIdx)> {
    let mut background = None;
    // Disabled jobs stay weak.
    let color = colors.text.filter(|_| e.job.enabled);
    row.col(|ui| {
        background = Some(reserve_background(ui));
        ui.add_space(e.group.len() as f32 * 16.0 + 4.0);
        if let Some(i) = &e.job.icon {
            ui.label(icon_text(ui, i, color));
        }
        if let Some(c) = color {
            let c = rgb(c, ui.visuals().dark_mode);
            ui.visuals_mut().override_text_color = Some(c);
        }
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
    row.col(|ui| last_run(ui, s));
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
    background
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
            let n = s.scan.as_ref().map_or(String::new(), |c| c.describe());
            cell(ui, format!("comparing, {n}"));
        }
        (Phase::Asking, _) => {
            cell(ui, colored(ui, Tone::Warn, "waiting for you"));
        }
        (Phase::Running, progress) if s.paused.is_some() => {
            let full = s.paused != Some(artsync_core::exec::PauseReason::User);
            let text = if full {
                "paused (target full)"
            } else {
                "paused"
            };
            match progress {
                Some(p) => {
                    let text = format!("{} % · {text}", p.percent());
                    let text = colored(ui, Tone::Warn, text);
                    ui.add(egui::ProgressBar::new(p.fraction()).text(text));
                }
                None => {
                    cell(ui, colored(ui, Tone::Warn, text));
                }
            }
        }
        (Phase::Running, Some(p)) => {
            let text = if p.is_finishing {
                "writing to the device".to_owned()
            } else {
                format!("{} % · {}/s", p.percent(), human_bytes(p.rate as u64))
            };
            ui.add(egui::ProgressBar::new(p.fraction()).text(text));
        }
        (Phase::Running, None) => {}
        (Phase::Done, _) => match &s.done {
            // Its plan was shown and closed.
            Some(Done::Compared) if t.is_discarded() => {}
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
    layout::title(ui, visible(title));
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
        if primary(ui, !files.is_empty(), Some(icon::RUN), "Start").clicked() {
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
        push(ui, "Cancel").clicked()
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
    layout::title(
        ui,
        format!("Schedule of the group {}", visible(&group.join("/"))),
    );
    ui.label(
        "All enabled jobs of the group run without asking. A job that violates a safety rule \
         is not executed.",
    );
    ui.add_space(6.0);
    form.show(ui);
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
        let save = primary(ui, schedule.is_ok(), None, "Save");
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
        push(ui, "Cancel").clicked()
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
    layout::title(ui, title);
    name_and_group(ui, group, key, &groups(data));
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
        if primary(ui, true, None, label).clicked() {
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
        push(ui, "Cancel").clicked()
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
    layout::text(ui, "File name", key, "");
    row(ui, "Group", "", |ui, id| {
        ui.horizontal(|ui| {
            const CHOOSE: f32 = 100.0;
            let width = layout::field_width(ui, CHOOSE);
            ui.add(field(group).desired_width(width))
                .labelled_by(id)
                .on_hover_text("Empty for no group; NAS/Photos is a group within NAS");
            list(ui, "groups", "choose", CHOOSE).show_ui(ui, |ui| {
                for g in groups {
                    let name = if g.is_empty() { "(no group)" } else { g };
                    if ui.selectable_label(g == group, visible(name)).clicked() {
                        group.clone_from(g);
                    }
                }
            });
        });
        let typed = parse_group(group).map(|g| g.join("/")).unwrap_or_default();
        if !typed.is_empty() && !groups.contains(&typed) {
            let text = format!("The new group {} will be created.", visible(&typed));
            ui.label(colored(ui, Tone::Info, text));
        }
    });
}

/// `NAS/Photos` as a path of names.
fn parse_group(text: &str) -> Result<Vec<String>, String> {
    let names = text.split('/').map(|g| g.trim().to_owned());
    let names: Vec<String> = names.filter(|g| !g.is_empty()).collect();
    match names.iter().find(|n| !is_valid_name(n)) {
        Some(n) => Err(format!("{n:?} cannot be used as a name")),
        None => Ok(names),
    }
}

pub fn target_file(paths: &Paths, group: &str, key: &str) -> Result<PathBuf, String> {
    let groups = parse_group(group)?;
    let key = key.trim();
    if !is_valid_name(key) {
        return Err(format!("{key:?} cannot be used as a name"));
    }
    Ok(job_file(&paths.jobs_dir(), &groups, key))
}

fn new_group(parent: &[String]) -> Dialog {
    Dialog::NewGroup {
        parent: parent.join("/"),
        name: String::new(),
        error: None,
    }
}

/// The field in which to type first.
fn group_name(ui: &mut Ui, name: &mut String) {
    let r = layout::text(ui, "Group name", name, "");
    if ui.memory(|m| m.focused().is_none()) {
        r.request_focus();
    }
}

fn new_group_dialog(
    ui: &mut Ui,
    d: &mut Dialog,
    data: &Data,
    paths: &Paths,
    requests: &mut Vec<Request>,
) -> bool {
    let Dialog::NewGroup {
        parent,
        name,
        error,
    } = d
    else {
        return true;
    };
    layout::title(ui, "New group");
    ui.label("A group keeps jobs together, e.g. all jobs of a backup disk.");
    ui.add_space(6.0);
    group_name(ui, name);
    let shown = |g: &str| {
        if g.is_empty() {
            "(no group)".into()
        } else {
            visible(g)
        }
    };
    row(ui, "Within", "", |ui, id| {
        list(ui, "parent", shown(parent), 300.0)
            .show_ui(ui, |ui| {
                for g in groups(data) {
                    let text = shown(&g);
                    ui.selectable_value(parent, g, text);
                }
            })
            .response
            .labelled_by(id);
    });
    if let Some(e) = error {
        ui.label(colored(ui, Tone::Bad, visible(e)));
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let can_create = !name.trim().is_empty();
        let with_job = primary(ui, can_create, None, "Create and add a job");
        let only = layout::push_if(ui, can_create, "Create");
        if with_job.clicked() || only.clicked() {
            let done = parse_group(&format!("{parent}/{name}")).and_then(|g| {
                if data.tree.folders.contains(&g) {
                    return Err("there is already a group with this name".to_owned());
                }
                create_group(&paths.jobs_dir(), &g).map_err(|e| e.to_string())?;
                Ok(g)
            });
            match done {
                Ok(g) => {
                    requests.push(Request::Refresh);
                    if with_job.clicked() {
                        requests.push(Request::New(g));
                    }
                    return true;
                }
                Err(e) => *error = Some(e),
            }
        }
        push(ui, "Cancel").clicked()
    })
    .inner
}

fn delete_group_dialog(
    ui: &mut Ui,
    group: &[String],
    error: &mut Option<String>,
    paths: &Paths,
    requests: &mut Vec<Request>,
) -> bool {
    layout::title(ui, "Delete the group?");
    ui.label(visible(&group.join("/")));
    ui.label("It contains no jobs. Its schedule, if it has one, is deleted, too.");
    if let Some(e) = error {
        ui.label(colored(ui, Tone::Bad, visible(e)));
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if primary(ui, true, None, "Delete").clicked() {
            match remove_group(&paths.jobs_dir(), group) {
                Ok(()) => {
                    requests.push(Request::Refresh);
                    return true;
                }
                Err(e) => *error = Some(e.to_string()),
            }
        }
        push(ui, "Cancel").clicked()
    })
    .inner
}

fn rename_group_dialog(
    ui: &mut Ui,
    d: &mut Dialog,
    tasks: &[Arc<Task>],
    paths: &Paths,
    state: &mut UiState,
    requests: &mut Vec<Request>,
) -> bool {
    let Dialog::RenameGroup { group, name, error } = d else {
        return true;
    };
    layout::title(ui, "Rename the group");
    ui.label("Its jobs, their history and its schedule are kept.");
    ui.add_space(6.0);
    group_name(ui, name);
    if let Some(e) = error {
        ui.label(colored(ui, Tone::Bad, visible(e)));
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if primary(ui, true, None, "Rename").clicked() {
            match rename(paths, group, name.trim(), tasks, state) {
                Ok(warning) => {
                    requests.extend(warning.map(Request::Error));
                    requests.push(Request::Refresh);
                    return true;
                }
                Err(e) => *error = Some(e),
            }
        }
        push(ui, "Cancel").clicked()
    })
    .inner
}

/// Renames a group everywhere. Returns what did not work afterwards.
fn rename(
    paths: &Paths,
    group: &[String],
    name: &str,
    tasks: &[Arc<Task>],
    state: &mut UiState,
) -> Result<Option<String>, String> {
    if !is_valid_name(name) {
        return Err(format!("{name:?} cannot be used as a name"));
    }
    let folder = |g: &[String]| {
        let mut p = paths.jobs_dir();
        p.extend(g);
        std::fs::canonicalize(&p).unwrap_or(p)
    };
    let from = folder(group);
    // The history of a run refers to the job file.
    let is_busy = |t: &Arc<Task>| t.is_active() && t.job.file.starts_with(&from);
    if tasks.iter().any(is_busy) {
        return Err("a job of the group is in progress".into());
    }
    let renamed = rename_group(&paths.jobs_dir(), group, name).map_err(|e| e.to_string())?;
    let (old, new) = (group.join("/"), renamed.join("/"));
    let id = |i: &str| match i.strip_prefix(&old) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{new}{rest}"),
        _ => i.to_owned(),
    };
    state.closed_groups = state.closed_groups.iter().map(|g| id(g)).collect();
    let hidden = std::mem::take(&mut state.hidden);
    state.hidden = hidden.into_iter().map(|(j, h)| (id(&j), h)).collect();
    let history = history::rename_group(
        &paths.history_file(),
        (&from, &old),
        (&folder(&renamed), &new),
    );
    Ok(history.err().map(|e| {
        format!("The group was renamed, but its earlier runs keep the old name in the history: {e}")
    }))
}

fn colors_dialog(ui: &mut Ui, d: &mut Dialog, paths: &Paths, requests: &mut Vec<Request>) -> bool {
    let Dialog::Colors {
        group,
        background,
        text,
        error,
    } = d
    else {
        return true;
    };
    layout::title(
        ui,
        format!("Colors of the group {}", visible(&group.join("/"))),
    );
    ui.label("For all jobs of the group, also in groups within it that have no own colors.");
    ui.add_space(6.0);
    row(ui, "Background", "", |ui, _| {
        color_picker(ui, "Background", "none", background);
    });
    row(ui, "Text", "", |ui, _| {
        color_picker(ui, "Text", "none", text);
    });
    row(ui, "Example", "", |ui, _| {
        let dark = ui.visuals().dark_mode;
        let fill = background.map_or(egui::Color32::TRANSPARENT, |c| row_fill(c, dark));
        egui::Frame::group(ui.style()).fill(fill).show(ui, |ui| {
            let mut example = RichText::new("Name of a job");
            if let Some(c) = text {
                example = example.color(rgb(*c, dark));
            }
            ui.label(example);
        });
    });
    if let Some(e) = error {
        ui.label(colored(ui, Tone::Bad, visible(e)));
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if primary(ui, true, None, "Save").clicked() {
            let saved = change_group(&paths.jobs_dir(), group, |g| {
                g.background = *background;
                g.text = *text;
            });
            match saved {
                Ok(()) => {
                    requests.push(Request::Refresh);
                    return true;
                }
                Err(e) => *error = Some(e.to_string()),
            }
        }
        push(ui, "Cancel").clicked()
    })
    .inner
}

fn outdated_of(group: &[String], data: &Data) -> Dialog {
    let default = data.env.as_ref().map(|e| e.settings.clone());
    let default = default.unwrap_or_default().outdated_days;
    let parent = &group[..group.len() - 1];
    let inherited = data.tree.outdated_days(parent, default);
    let own = data.tree.groups.get(group).and_then(|g| g.outdated_days);
    Dialog::Outdated {
        group: group.to_vec(),
        choice: match own {
            None => Limit::Inherited,
            Some(0) => Limit::Never,
            Some(_) => Limit::Own,
        },
        days: own.filter(|&n| n > 0).or(inherited).unwrap_or(7),
        inherited,
        error: None,
    }
}

fn outdated_dialog(
    ui: &mut Ui,
    d: &mut Dialog,
    paths: &Paths,
    requests: &mut Vec<Request>,
) -> bool {
    let Dialog::Outdated {
        group,
        choice,
        days: own,
        inherited,
        error,
    } = d
    else {
        return true;
    };
    let name = visible(&group.join("/"));
    layout::title(ui, format!("Outdated backups in the group {name}"));
    ui.label(
        "Jobs without a successful run for a longer time are marked in the job list. This also \
         applies to groups within it that have no own number.",
    );
    ui.add_space(6.0);
    let above = inherited.map_or("never".into(), |n| format!("after {}", days(n.into())));
    let origin = if group.len() == 1 {
        "as in the settings"
    } else {
        "like the group above"
    };
    row(ui, "Warn", "", |ui, _| {
        ui.radio_value(choice, Limit::Inherited, format!("{origin} ({above})"));
        ui.horizontal(|ui| {
            ui.radio_value(choice, Limit::Own, "after");
            let range = 1..=crate::settings_view::MAX_DAYS;
            let r = ui.add(egui::DragValue::new(own).range(range).suffix(" days"));
            if r.changed() {
                *choice = Limit::Own;
            }
        });
        ui.radio_value(choice, Limit::Never, "never");
    });
    if let Some(e) = error {
        ui.label(colored(ui, Tone::Bad, visible(e)));
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if primary(ui, true, None, "Save").clicked() {
            let value = match choice {
                Limit::Inherited => None,
                Limit::Own => Some(*own),
                Limit::Never => Some(0),
            };
            match change_group(&paths.jobs_dir(), group, |g| g.outdated_days = value) {
                Ok(()) => {
                    requests.push(Request::Refresh);
                    return true;
                }
                Err(e) => *error = Some(e.to_string()),
            }
        }
        push(ui, "Cancel").clicked()
    })
    .inner
}

fn icon_dialog(
    ui: &mut Ui,
    files: &[PathBuf],
    icon: &mut Option<JobIcon>,
    requests: &mut Vec<Request>,
) -> bool {
    layout::title(
        ui,
        match files.len() {
            1 => "Symbol of the job".to_owned(),
            n => format!("Symbol of {n} jobs"),
        },
    );
    icon_picker(ui, icon);
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if primary(ui, true, None, "Save").clicked() {
            change_jobs(files.iter().map(PathBuf::as_path), requests, |j| {
                j.icon.clone_from(icon);
            });
            return true;
        }
        push(ui, "Cancel").clicked()
    })
    .inner
}

fn delete_dialog(ui: &mut Ui, files: &[PathBuf], data: &Data, requests: &mut Vec<Request>) -> bool {
    layout::title(ui, "Delete jobs?");
    for f in files {
        let name = data.tree.jobs.iter().find(|e| e.path == *f);
        ui.label(name.map_or_else(|| show(f), |e| visible(&e.job.name)));
    }
    ui.label(
        "Only the settings are deleted, not the files in source and target. This cannot be undone.",
    );
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if primary(ui, true, None, "Delete").clicked() {
            for f in files {
                if let Err(e) = remove_job(f) {
                    requests.push(Request::Error(e.to_string()));
                }
            }
            requests.push(Request::Refresh);
            return true;
        }
        push(ui, "Cancel").clicked()
    })
    .inner
}
