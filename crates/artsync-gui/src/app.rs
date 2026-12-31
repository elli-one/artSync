//! The window: tabs, dialogs that belong to no tab, and what the views ask for.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use artsync_config::{JobEntry, Look, Paths, Theme, UiState, load_ui_state, save_ui_state};
use artsync_core::engine::{Engine, Series, Start, Started};
use artsync_core::format::human_bytes;
use artsync_core::names::visible;
use artsync_core::task::{Choice, Done, Notify, Phase, Task};
use artsync_daemon::client::{Client, ServiceState};
use eframe::egui::{self, RichText, Ui};

use crate::appearance::{self, serif, skin};
use crate::data::{Data, Watcher};
use crate::editor::Editor;
use crate::gpu_fallback;
use crate::history_view::HistoryView;
use crate::import_view::ImportView;
use crate::job_list::{self, JobList};
use crate::layout::{self, MARGIN, Nav};
use crate::plan_view::PlanView;
use crate::settings_view::SettingsView;
use crate::widgets::{Tone, colored, icon};

pub enum Tab {
    Plan(Box<PlanView>),
    Edit(Box<Editor>),
    History(Box<HistoryView>),
    Import(Box<ImportView>),
    Settings(Box<SettingsView>),
}

impl Tab {
    /// The entry of the navigation it belongs to.
    fn nav(&self) -> Option<Nav> {
        match self {
            Self::Plan(_) | Self::Edit(_) => None,
            Self::History(_) => Some(Nav::History),
            Self::Import(_) => Some(Nav::Import),
            Self::Settings(_) => Some(Nav::Settings),
        }
    }
}

/// What a view wants the application to do.
pub enum Request {
    Compare {
        file: PathBuf,
        delete_first: bool,
    },
    Run {
        file: PathBuf,
        /// The task with the plan that the user has seen, and what they decided.
        compared: Option<(u64, Choice)>,
        delete_first: bool,
    },
    /// Starts a job at once, unless the user wants to see every plan before.
    RunNow(PathBuf),
    RunSeries(Series),
    /// Shows the plan or run of a job.
    Show(PathBuf),
    Edit(PathBuf),
    New(Vec<String>),
    Import,
    Settings,
    History(Option<String>),
    Refresh,
    Error(String),
    CloseTab,
}

pub struct App {
    pub paths: Paths,
    pub data: Data,
    watcher: Watcher,
    pub ui_state: UiState,
    saved_state: UiState,
    /// What the window looks like now.
    look: Option<Look>,
    state_changed: Option<Instant>,
    pub jobs: JobList,
    pub tabs: Vec<Tab>,
    /// 0 is the job list, n the tab n-1.
    pub active: usize,
    /// The latest task of each job, the oldest first.
    pub tasks: Vec<Arc<Task>>,
    /// For the jobs that run in this window, because there is no service.
    engine: Engine,
    /// The service, if it is running. It does everything that is started from then on.
    client: Client,
    error: Option<String>,
    /// Set by a signal.
    pub quit: Arc<AtomicBool>,
    ask_quit: bool,
    pub quitting: bool,
    /// The graphics driver does not work, see `gpu_fallback`. Until the user closes the hint.
    pub shows_gpu_hint: bool,
    /// What the program waits for after the window was closed.
    pub finishing: Arc<Mutex<Vec<Arc<Task>>>>,
}

impl App {
    pub fn new(paths: Paths, ctx: &egui::Context, quit: Arc<AtomicBool>) -> Self {
        appearance::prepare(ctx);
        let ui_state = load_ui_state(&paths.ui_state_file());
        let c = ctx.clone();
        let notify: Notify = Arc::new(move || {
            // Many small files must not keep the graphics card busy.
            c.request_repaint_after(Duration::from_millis(50));
        });
        Self {
            engine: Engine::new(paths.clone(), Arc::clone(&notify)),
            client: Client::start(paths.clone(), notify),
            data: Data::load(&paths),
            watcher: Watcher::start(paths.clone(), ctx.clone()),
            paths,
            saved_state: ui_state.clone(),
            look: None,
            ui_state,
            state_changed: None,
            jobs: JobList::default(),
            tabs: Vec::new(),
            active: 0,
            tasks: Vec::new(),
            error: None,
            quit,
            ask_quit: false,
            quitting: false,
            shows_gpu_hint: false,
            finishing: Arc::default(),
        }
    }

    fn entry(&self, file: &Path) -> Option<&JobEntry> {
        let real = |e: &&JobEntry| std::fs::canonicalize(&e.path).is_ok_and(|p| p == file);
        let jobs = &self.data.tree.jobs;
        jobs.iter()
            .find(|e| e.path == file)
            .or_else(|| jobs.iter().find(real))
    }

    fn groups(&self) -> BTreeSet<String> {
        job_list::groups(&self.data)
    }

    /// The task shown for a job file as in the job tree.
    pub fn task(tasks: &[Arc<Task>], file: &Path) -> Option<Arc<Task>> {
        let real = std::fs::canonicalize(file).ok()?;
        tasks.iter().find(|t| t.job.file == real).cloned()
    }

    fn active_tasks(&self) -> impl Iterator<Item = &Arc<Task>> {
        self.tasks.iter().filter(|t| t.is_active())
    }

    pub fn service(&self) -> ServiceState {
        self.client.state()
    }

    fn start(&mut self, what: Start) -> Result<Started, String> {
        let started = if self.client.is_connected() {
            let files: &[PathBuf] = match &what {
                Start::Compare { .. } => &[],
                Start::Run { file, .. } | Start::Direct(file) => std::slice::from_ref(file),
                Start::Series(s) => &s.files,
            };
            // Started before there was a service.
            let here = |f: &PathBuf| Self::task(&self.engine.tasks(), f);
            let mut here = files.iter().filter_map(here);
            if let Some(t) = here.find(|t| t.is_active() && !t.dry_run) {
                return Err(format!("{} is already in progress", visible(&t.job.id)));
            }
            self.client.start_jobs(what)?
        } else {
            self.engine.start(what)?
        };
        if !started.errors.is_empty() {
            self.error = Some(started.errors.join("\n"));
        }
        self.collect_tasks();
        Ok(started)
    }

    /// Takes over the tasks of the service and of this window.
    fn collect_tasks(&mut self) {
        let mut all = self.engine.tasks();
        all.extend(self.client.tasks());
        // The IDs grow with time.
        all.sort_by_key(|t| std::cmp::Reverse(t.id));
        let mut seen = BTreeSet::new();
        all.retain(|t| seen.insert(t.job.file.clone()));
        all.reverse();
        self.tasks = all;
        // The tab of a job shows its latest task.
        for tab in &mut self.tabs {
            if let Tab::Plan(v) = tab
                && let Some(t) = self.tasks.iter().find(|t| t.job.file == v.task.job.file)
                && t.id > v.task.id
            {
                v.replace_task(Arc::clone(t));
            }
        }
    }

    /// Opens the tab of a job, or creates it.
    fn show_task(&mut self, t: &Arc<Task>) {
        let of_job = |tab: &Tab| matches!(tab, Tab::Plan(v) if v.task.job.file == t.job.file);
        let i = self.tabs.iter().position(of_job).unwrap_or_else(|| {
            self.tabs
                .push(Tab::Plan(Box::new(PlanView::new(Arc::clone(t)))));
            self.tabs.len() - 1
        });
        self.active = i + 1;
    }

    fn open_tab(&mut self, tab: Tab) {
        self.tabs.push(tab);
        self.active = self.tabs.len();
    }

    pub fn handle(&mut self, r: Request) {
        if let Err(e) = self.try_handle(r) {
            self.error = Some(e);
        }
    }

    fn try_handle(&mut self, r: Request) -> Result<(), String> {
        match r {
            Request::Compare { file, delete_first } => {
                let s = self.start(Start::Compare { file, delete_first })?;
                s.tasks.iter().for_each(|t| self.show_task(t));
            }
            Request::Run {
                file,
                compared,
                delete_first,
            } => {
                let s = self.start(Start::Run {
                    file,
                    delete_first,
                    compared,
                })?;
                s.tasks.iter().for_each(|t| self.show_task(t));
            }
            Request::RunNow(file) => {
                let what = if self.ui_state.confirm_run {
                    Start::Run {
                        file,
                        delete_first: false,
                        compared: None,
                    }
                } else {
                    Start::Direct(file)
                };
                let s = self.start(what)?;
                s.tasks.iter().for_each(|t| self.show_task(t));
            }
            Request::RunSeries(s) => {
                self.start(Start::Series(s))?;
            }
            Request::Show(file) => match Self::task(&self.tasks, &file) {
                // The plan was released when the tab was closed.
                Some(t) if !is_released(&t) => self.show_task(&t),
                _ => self.try_handle(Request::Compare {
                    file,
                    delete_first: false,
                })?,
            },
            Request::Edit(file) => {
                let open = |t: &Tab| matches!(t, Tab::Edit(e) if e.file() == Some(&file));
                if let Some(i) = self.tabs.iter().position(open) {
                    self.active = i + 1;
                } else {
                    let e = self
                        .entry(&file)
                        .ok_or("the job no longer exists or its file is broken")?;
                    let editor = Editor::edit(e, self.groups());
                    self.open_tab(Tab::Edit(Box::new(editor)));
                }
            }
            Request::New(group) => {
                let editor = Editor::create(&group, self.groups());
                self.open_tab(Tab::Edit(Box::new(editor)));
            }
            Request::Import => {
                if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Import(_))) {
                    self.active = i + 1;
                } else {
                    self.open_tab(Tab::Import(Box::default()));
                }
            }
            Request::Settings => {
                let is_settings = |t: &Tab| matches!(t, Tab::Settings(_));
                if let Some(i) = self.tabs.iter().position(is_settings) {
                    self.active = i + 1;
                } else {
                    let view = SettingsView::new(&self.paths);
                    self.open_tab(Tab::Settings(Box::new(view)));
                }
            }
            Request::History(job) => {
                self.tabs.retain(|t| !matches!(t, Tab::History(_)));
                let env = self.data.env.as_ref().ok_or_else(|| {
                    let why = self.data.error.clone().unwrap_or_default();
                    format!("the settings cannot be used: {why}")
                })?;
                let view = HistoryView::new(env, job);
                self.open_tab(Tab::History(Box::new(view)));
            }
            Request::Refresh => self.watcher.refresh(),
            Request::Error(e) => return Err(e),
            Request::CloseTab => self.close_tab(self.active),
        }
        Ok(())
    }

    fn close_tab(&mut self, i: usize) {
        if i == 0 || i > self.tabs.len() {
            return;
        }
        match self.tabs.remove(i - 1) {
            // Nobody is going to look at the plan. Files that are being copied go on in the
            // job list.
            Tab::Plan(v) => {
                let phase = v.task.phase();
                if v.task.dry_run || matches!(phase, Phase::Asking | Phase::Running | Phase::Done) {
                    v.task.discard();
                }
            }
            Tab::Settings(mut s) => {
                let mut requests = Vec::new();
                s.write(&self.paths, &mut requests);
                self.watcher.refresh();
            }
            _ => {}
        }
        if self.active >= i {
            self.active -= 1;
        }
    }

    /// The name of the program and the pages; below them the jobs that are open.
    fn header(&mut self, ui: &mut Ui) {
        const VERSION: &str = concat!("Version ", env!("CARGO_PKG_VERSION"));
        // Every line counts in a low window.
        let is_low = is_low(ui);
        let height = if is_low { 30.0 } else { 56.0 };
        let width = ui.available_width();
        let entry = ((width - 80.0) / Nav::ALL.len() as f32).clamp(58.0, 92.0);
        let navigation = entry * Nav::ALL.len() as f32;
        let s = skin(ui);
        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                if width > navigation + height {
                    layout::logo(ui, if is_low { 24.0 } else { 46.0 });
                }
                let left = ui.available_width() - navigation;
                if left > 150.0 {
                    let name =
                        RichText::new("artSync").font(serif(if is_low { 17.0 } else { 25.0 }));
                    let version = RichText::new(VERSION).size(12.5).color(s.weak);
                    if is_low {
                        ui.label(name);
                        ui.label(version);
                    } else {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.spacing_mut().interact_size.y = 0.0;
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(name);
                                ui.label(version);
                            });
                            if left > 330.0 {
                                let what = "Mirrors folders and shows every change first.";
                                ui.label(RichText::new(what).color(s.weak));
                            }
                        });
                    }
                }
                let right = egui::Layout::right_to_left(egui::Align::Center);
                ui.with_layout(right, |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for page in Nav::ALL.into_iter().rev() {
                        let size = egui::vec2(entry, height);
                        if layout::nav(ui, page, self.page() == Some(page), size).clicked() {
                            self.go_to(page);
                        }
                    }
                });
            },
        );
        if self.tabs.iter().any(|t| t.nav().is_none()) {
            self.job_tabs(ui);
        }
    }

    /// The page that is shown, unless it is an open job.
    fn page(&self) -> Option<Nav> {
        match self.active {
            0 => Some(Nav::Jobs),
            n => self.tabs[n - 1].nav(),
        }
    }

    fn go_to(&mut self, page: Nav) {
        let open = self.tabs.iter().position(|t| t.nav() == Some(page));
        match (page, open) {
            (Nav::Jobs, _) => self.active = 0,
            (_, Some(i)) => self.active = i + 1,
            (Nav::History, None) => self.handle(Request::History(None)),
            (Nav::Import, None) => self.handle(Request::Import),
            (Nav::Settings, None) => self.handle(Request::Settings),
        }
    }

    fn gpu_hint(&mut self, ui: &mut Ui) {
        layout::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(colored(ui, Tone::Warn, gpu_fallback::HINT));
                if layout::push(ui, "Schließen").clicked() {
                    self.shows_gpu_hint = false;
                }
            });
        });
    }

    /// The jobs that were compared, run or edited.
    fn job_tabs(&mut self, ui: &mut Ui) {
        let mut close = None;
        let shown = egui::Id::unique("shown job tab");
        let is_new = ui.data(|d| d.get_temp(shown)) != Some(self.active);
        ui.data_mut(|d| d.insert_temp(shown, self.active));
        in_line(ui, "job tabs", |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 2.0);
            for (i, t) in self.tabs.iter().enumerate() {
                let (icon, title) = match t {
                    Tab::Plan(v) => {
                        let name = visible(&v.task.job.job.name);
                        let title = match v.task.phase() {
                            Phase::Asking => colored(ui, Tone::Warn, format!("{name} ?")),
                            _ => RichText::new(name),
                        };
                        (icon::COMPARE, title)
                    }
                    Tab::Edit(e) => (icon::EDIT, RichText::new(e.title())),
                    Tab::History(_) | Tab::Import(_) | Tab::Settings(_) => continue,
                };
                let (r, x) = layout::job_tab(ui, icon, title, self.active == i + 1);
                if is_new && self.active == i + 1 {
                    r.scroll_to_me(None);
                }
                if r.clicked() {
                    self.active = i + 1;
                    // Scrolling could move the × under the pointer.
                    ui.data_mut(|d| d.insert_temp(shown, self.active));
                }
                if r.middle_clicked() || x.clicked() {
                    close = Some(i + 1);
                }
            }
        });
        if let Some(i) = close {
            let unsaved = match &mut self.tabs[i - 1] {
                Tab::Edit(e) => !e.may_close(),
                _ => false,
            };
            if unsaved {
                self.active = i;
            } else {
                self.close_tab(i);
            }
        }
    }

    /// The settings are saved when they are left, and read again when they are opened.
    fn leave_settings(&mut self) {
        let is_settings = |t: &Tab| matches!(t, Tab::Settings(_));
        if let Some(i) = self.tabs.iter().position(is_settings)
            && self.active != i + 1
        {
            self.close_tab(i + 1);
        }
    }

    fn status_bar(&self, ui: &mut Ui) {
        let s = skin(ui);
        let frame = egui::Frame::new()
            .fill(s.panel)
            .stroke(egui::Stroke::new(1.0, s.line))
            .corner_radius(4)
            .inner_margin(egui::Margin::symmetric(12, 6));
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().interact_size.y = 0.0;
            in_line(ui, "status", |ui| self.status(ui));
        });
    }

    fn status(&self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing = egui::vec2(16.0, 2.0);
        let label = |ui: &mut Ui, tone: Option<Tone>, text: String| {
            let text = match tone {
                Some(t) => colored(ui, t, text),
                None => RichText::new(text),
            };
            ui.label(text.size(13.0));
        };
        let running: Vec<_> = self.active_tasks().collect();
        if running.is_empty() {
            let n = crate::widgets::count(self.data.tree.jobs.len(), "job");
            label(ui, None, format!("{n}, none in progress"));
        } else {
            let progress = running.iter().filter_map(|t| t.progress());
            let rate: f64 = progress.map(|p| p.rate).sum();
            let mut text = format!("{} in progress", running.len());
            if rate >= 1.0 {
                text += &format!("  ·  {}/s", human_bytes(rate as u64));
            }
            label(ui, None, text);
            let asking = running.iter().filter(|t| t.phase() == Phase::Asking);
            let asking = asking.count();
            if asking > 0 {
                label(ui, Some(Tone::Warn), format!("{asking} waiting for you"));
            }
        }
        let (tone, text) = match self.service() {
            ServiceState::Connected => (Tone::Good, "service running".into()),
            ServiceState::Connecting => (Tone::Weak, String::new()),
            ServiceState::Unusable(why) => (Tone::Bad, why),
            ServiceState::Absent if self.data.needs_service() => (
                Tone::Warn,
                "service not running: jobs do not start by themselves".into(),
            ),
            ServiceState::Absent => (Tone::Weak, "service not running".into()),
        };
        if !text.is_empty() {
            label(ui, Some(tone), visible(&text));
        }
        if let Some(e) = &self.data.error {
            label(ui, Some(Tone::Bad), visible(e));
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(e) = &self.error {
            let mut close = false;
            let r = layout::dialog(ctx, "error", 420.0, |ui| {
                layout::title(ui, "That did not work");
                ui.label(visible(e));
                ui.add_space(6.0);
                close = layout::primary(ui, true, None, "OK").clicked();
            });
            if close || r.should_close() {
                self.error = None;
            }
        }
        if self.ask_quit {
            let n = self.active_tasks().filter(|t| blocks_closing(t)).count();
            let unsaved = self.has_unsaved();
            let (mut stop, mut back) = (false, false);
            let r = layout::dialog(ctx, "quit", 420.0, |ui| {
                layout::title(ui, "Quit artsync?");
                if n > 0 {
                    let runs = crate::widgets::count(n, "run");
                    ui.label(format!(
                        "{runs} in progress or waiting will be stopped. The next run does what is left."
                    ));
                }
                if unsaved {
                    ui.label("Changes to a job have not been saved and will be lost.");
                }
                let label = if n > 0 { "Stop and quit" } else { "Quit" };
                (stop, back) = layout::decision(ui, true, label, "Continue working");
            });
            if stop {
                self.quitting = true;
            }
            if stop || back || r.should_close() {
                self.ask_quit = false;
            }
        }
    }

    /// Ends all tasks before the window is closed.
    fn closing(&mut self, ctx: &egui::Context) {
        if self.quit.load(Ordering::Relaxed) {
            self.quitting = true;
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            if self.active_tasks().any(|t| blocks_closing(t)) || self.has_unsaved() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.ask_quit = true;
            } else {
                self.quitting = true;
            }
        }
        if !self.quitting {
            return;
        }
        for t in self.active_tasks().filter(|t| !t.is_stopping()) {
            // A run that only waits for the device ends as usual.
            if t.dry_run || blocks_closing(t) {
                t.stop();
            }
        }
        // A comparison changes nothing, there is no need to wait for it.
        if self.active_tasks().any(|t| blocks_closing(t)) {
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        } else {
            self.active = 0;
            self.leave_settings();
            self.save_state();
            let rest = self.active_tasks().filter(|t| ends_with_window(t));
            *self
                .finishing
                .lock()
                .expect("no panic while holding the lock") = rest.cloned().collect();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn has_unsaved(&self) -> bool {
        let is_unsaved = |t: &Tab| matches!(t, Tab::Edit(e) if e.is_changed());
        self.tabs.iter().any(is_unsaved)
    }

    pub fn save_state(&mut self) {
        if self.ui_state != self.saved_state {
            // Not worth a message.
            let _ = save_ui_state(&self.paths.ui_state_file(), &self.ui_state);
            self.saved_state = self.ui_state.clone();
        }
        self.state_changed = None;
    }

    fn keep_state(&mut self, ctx: &egui::Context) {
        let size = ctx.input(|i| i.viewport().inner_rect.map(|r| r.size()));
        if let Some(s) = size {
            self.ui_state.window = Some([s.x.round(), s.y.round()]);
        }
        if self.ui_state == self.saved_state {
            self.state_changed = None;
            return;
        }
        // Not with every pixel while something is dragged.
        let since = *self.state_changed.get_or_insert_with(Instant::now);
        if since.elapsed() > Duration::from_secs(2) {
            self.save_state();
        } else {
            ctx.request_repaint_after(Duration::from_secs(2));
        }
    }

    fn apply_look(&mut self, ctx: &egui::Context) {
        let look = &self.ui_state.look;
        if self.look.as_ref() == Some(look) {
            return;
        }
        ctx.set_theme(match look.theme {
            Theme::System => egui::ThemePreference::System,
            Theme::Light => egui::ThemePreference::Light,
            Theme::Dark => egui::ThemePreference::Dark,
        });
        appearance::apply(ctx, look.palette);
        ctx.set_zoom_factor(look.zoom);
        self.look = Some(look.clone());
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.apply_look(&ctx);
        self.collect_tasks();
        if let Some(d) = self.watcher.take() {
            let is_new_run = d.last_runs != self.data.last_runs;
            self.data = d;
            for t in self.tabs.iter_mut().filter(|_| is_new_run) {
                if let Tab::History(h) = t {
                    h.load();
                }
            }
        }
        if self.active_tasks().next().is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.leave_settings();
        let bar = egui::Frame::new().fill(skin(ui).background);
        let at = |top, bottom| egui::Margin {
            left: MARGIN,
            right: MARGIN,
            top,
            bottom,
        };
        egui::Panel::top("header")
            .frame(bar.inner_margin(at(10, 10)))
            .show_separator_line(false)
            .show(ui, |ui| self.header(ui));
        if self.shows_gpu_hint {
            egui::Panel::top("gpu_hint")
                .frame(bar.inner_margin(at(0, 8)))
                .show_separator_line(false)
                .show(ui, |ui| self.gpu_hint(ui));
        }
        egui::Panel::bottom("status")
            .frame(bar.inner_margin(at(8, 10)))
            .show_separator_line(false)
            .show(ui, |ui| self.status_bar(ui));
        let mut requests = Vec::new();
        let has_service = self.client.is_connected();
        let page = egui::CentralPanel::default().frame(bar.inner_margin(at(0, 0)));
        page.show(ui, |ui| {
            if self.quitting {
                layout::filling_card(ui, |ui| layout::empty(ui, "Stopping …"));
                return;
            }
            // Every tab has its own scroll position.
            ui.push_id(self.active, |ui| {
                if self.active == 0 {
                    let list = &mut self.jobs;
                    list.show(
                        ui,
                        &self.data,
                        &self.tasks,
                        &self.paths,
                        &mut self.ui_state,
                        &mut requests,
                    );
                    return;
                }
                match &mut self.tabs[self.active - 1] {
                    Tab::Plan(v) => v.show(ui, &mut self.ui_state, &self.data, &mut requests),
                    Tab::Edit(e) => e.show(ui, &self.paths, has_service, &mut requests),
                    Tab::History(h) => h.show(ui, &mut self.ui_state, &mut requests),
                    Tab::Import(i) => i.show(ui, &self.paths, &mut requests),
                    Tab::Settings(s) => {
                        s.show(ui, &self.paths, &mut self.ui_state, &mut requests);
                    }
                }
            });
        });
        for r in requests {
            self.handle(r);
        }
        self.dialogs(&ctx);
        self.keep_state(&ctx);
    }
}

/// Is there nothing to see any more, although the job was compared?
fn is_released(t: &Task) -> bool {
    let s = t.state();
    t.is_discarded()
        && s.plan.is_none()
        && matches!(s.done, Some(Done::Compared | Done::NotStarted(_)))
}

/// Runs of the service go on without the window, unless they wait for an answer.
fn ends_with_window(t: &Task) -> bool {
    !t.dry_run && (!t.is_mirror() || t.phase() == Phase::Asking)
}

/// Waiting for the device can take long and cannot be interrupted. It does not need a window.
fn blocks_closing(t: &Task) -> bool {
    ends_with_window(t) && !t.is_syncing()
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.collect_tasks();
        self.closing(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}

/// A low window needs its height for the page.
fn is_low(ui: &Ui) -> bool {
    ui.ctx().content_rect().height() < 520.0
}

/// Wraps, but scrolls sideways in a low window.
fn in_line(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    if is_low(ui) {
        egui::ScrollArea::horizontal()
            .id_salt(id)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| ui.horizontal(add));
    } else {
        ui.horizontal_wrapped(add);
    }
}
