//! The tab of a job: comparison, confirmation, progress and result.

use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use artsync_config::{DeleteMode, UiState};
use artsync_core::compare::SkipReason;
use artsync_core::exec::PauseReason;
use artsync_core::format::human_bytes;
use artsync_core::names::{show, visible};
use artsync_core::plan::{Count, PlanSummary, SafetyWarning};
use artsync_core::safety::{self, CANNOT_DELETE_FIRST, Need, blockers};
use artsync_core::target::available_space;
use artsync_core::{
    Action, Allow, DiffKind, DiffReasons, Kind, Plan, PlanItem, RunStatus, Timestamp,
};
use eframe::egui::{self, RichText, Ui};

use crate::app::Request;
use crate::appearance::{bold, skin};
use crate::data::Data;
use crate::layout::{
    self, Page, button, card, empty, field, filter, heading, primary, push, toggle_value,
};
use crate::rule_dialog::{Decision, RuleDialog, changed_hint, common_folders};
use crate::widgets::{
    self, Tone, cell, colored, column_name, duration, icon, keep_widths, menu_item, status_icon,
    status_tone,
};
use artsync_core::task::{Answer, Choice, Done, Level, Phase, Question, Task};

const COLUMNS: [&str; 7] = [
    "Action",
    "Path",
    "Reason",
    "Size source",
    "Size target",
    "Time source",
    "Time target",
];
const WIDTHS: [f32; 7] = [95.0, 470.0, 170.0, 90.0, 90.0, 130.0, 130.0];

/// Kinds of actions that can be shown or hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Category {
    New,
    Overwrite,
    Metadata,
    Delete,
    Conflict,
    Skipped,
}

impl Category {
    const ALL: [Self; 6] = [
        Self::New,
        Self::Overwrite,
        Self::Metadata,
        Self::Delete,
        Self::Conflict,
        Self::Skipped,
    ];

    fn of(item: &PlanItem) -> Self {
        match item.action {
            Action::CreateDir | Action::CopyNew => Self::New,
            Action::HardLink if item.diff == DiffKind::OnlySource => Self::New,
            Action::Overwrite | Action::HardLink => Self::Overwrite,
            Action::UpdateMeta | Action::SetDirTimes | Action::RenameCase => Self::Metadata,
            Action::DeleteFile | Action::DeleteDir => Self::Delete,
            Action::Conflict(_) => Self::Conflict,
            Action::Skip(_) => Self::Skipped,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Overwrite => "Overwrite",
            Self::Metadata => "Metadata",
            Self::Delete => "Delete",
            Self::Conflict => "Conflicts",
            Self::Skipped => "Skipped",
        }
    }

    fn tone(self) -> Tone {
        match self {
            Self::New => Tone::Good,
            Self::Overwrite => Tone::Change,
            Self::Metadata => Tone::Info,
            Self::Delete => Tone::Bad,
            Self::Conflict => Tone::Warn,
            Self::Skipped => Tone::Weak,
        }
    }

    fn count(self, s: &PlanSummary) -> Count {
        let parts: &[Count] = match self {
            Self::New => &[s.create_dir, s.copy_new, s.hard_link],
            Self::Overwrite => &[s.overwrite],
            Self::Metadata => &[s.update_meta, s.rename_case],
            Self::Delete => &[s.delete_file, s.delete_dir],
            Self::Conflict => &[s.conflict],
            Self::Skipped => &[s.skip],
        };
        Count {
            count: parts.iter().map(|c| c.count).sum(),
            bytes: parts.iter().map(|c| c.bytes).sum(),
        }
    }
}

/// The time of the directory changes only because of other items.
fn is_consequence(item: &PlanItem) -> bool {
    item.action == Action::SetDirTimes
        && !matches!(&item.diff, DiffKind::Differs(r) if r.contains(DiffReasons::MTIME))
}

/// A line of the list.
#[derive(Clone, Copy)]
struct Row {
    /// Index in the plan. For a folder without an item of its own, that of the first item
    /// in it.
    item: usize,
    /// Number of path components.
    depth: usize,
    is_item: bool,
    /// Items below it, in the tree.
    below: usize,
}

pub struct PlanView {
    pub task: Arc<Task>,
    /// What the other fields refer to.
    plan: Option<Arc<Plan>>,
    chosen: Vec<bool>,
    left_out: Vec<bool>,
    /// The plan without what is left out: numbers, space and warnings.
    rest: Option<Arc<Plan>>,
    /// Surplus entries are to be deleted before anything is copied.
    delete_first: bool,
    free: FreeSpace,
    search: String,
    rows: Vec<Row>,
    /// Closed folders of the tree.
    closed: HashSet<PathBuf>,
    /// `rows` has to be created again if this differs: search, tree, hidden categories.
    rows_for: Option<(String, bool, BTreeSet<String>)>,
    selected: BTreeSet<usize>,
    anchor: Option<usize>,
    confirm: Option<Confirm>,
    rule: Option<RuleDialog>,
    /// Rules were added since this comparison.
    filter_changed: bool,
}

/// Follows the available space in the target. In a thread, because a server may not answer.
#[derive(Default)]
struct FreeSpace {
    /// `Some(None)` if there was no answer, e.g. because the target is gone.
    result: Arc<Mutex<Option<Option<u64>>>>,
    /// When it was last asked for, and whether that is done.
    asked: Option<(Instant, bool)>,
    /// The latest answer for the current plan.
    now: Option<u64>,
}

impl FreeSpace {
    const EVERY: Duration = Duration::from_secs(2);

    /// Returns the available space if there is a new answer.
    fn follow(&mut self, target: &Path, ctx: &egui::Context) -> Option<u64> {
        let new = self.result.lock().ok().and_then(|mut r| r.take());
        if new.is_some() {
            self.asked = self.asked.map(|(t, _)| (t, true));
        }
        let new = new.flatten();
        self.now = new.or(self.now);
        if self
            .asked
            .is_none_or(|(t, done)| done && t.elapsed() >= Self::EVERY)
        {
            self.asked = Some((Instant::now(), false));
            let (result, ctx) = (Arc::clone(&self.result), ctx.clone());
            let target = target.to_owned();
            std::thread::spawn(move || {
                let bytes = available_space(&target).ok();
                if let Ok(mut r) = result.lock() {
                    *r = Some(bytes);
                }
                ctx.request_repaint();
            });
        }
        ctx.request_repaint_after(Self::EVERY);
        new
    }
}

/// The dialog before a plan is executed.
struct Confirm {
    /// Without what is left out.
    plan: Arc<Plan>,
    allow: Allow,
    typed: String,
}

impl PlanView {
    pub fn new(task: Arc<Task>) -> Self {
        Self {
            task,
            plan: None,
            chosen: Vec::new(),
            left_out: Vec::new(),
            rest: None,
            delete_first: false,
            free: FreeSpace::default(),
            search: String::new(),
            rows: Vec::new(),
            closed: HashSet::new(),
            rows_for: None,
            selected: BTreeSet::new(),
            anchor: None,
            confirm: None,
            rule: None,
            filter_changed: false,
        }
    }

    pub fn replace_task(&mut self, task: Arc<Task>) {
        self.task = task;
        self.confirm = None;
        self.rule = None;
        self.filter_changed = false;
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        state: &mut UiState,
        data: &Data,
        requests: &mut Vec<Request>,
    ) {
        self.follow_plan();
        let task = Arc::clone(&self.task);
        Page::show(ui, |ui, page| {
            card(ui, |ui| {
                self.header(ui, data, state.confirm_run, requests);
                self.progress(ui, &task);
                self.result(ui, &task);
                if self.filter_changed {
                    changed_hint(ui, task.phase() == Phase::Asking);
                }
                messages(ui, &task);
                if self.is_open() {
                    self.follow_space(ui.ctx());
                    self.space(ui);
                }
                self.warnings(ui);
            });
            page.rest(ui, 200.0, |ui| {
                heading(ui, "Changes");
                if self.plan.is_some() {
                    self.filters(ui, state);
                    self.list(ui, state, requests);
                } else {
                    empty(ui, "They appear here after the comparison.");
                }
            });
        });
        self.questions(ui.ctx(), requests);
    }

    /// The task creates the plan, and once more if it had to compare again.
    fn follow_plan(&mut self) {
        let now = self.task.state().plan.clone();
        let same = match (&self.plan, &now) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (_, None) => true,
            (None, Some(_)) => false,
        };
        // Until there is a new plan, the old one stays visible.
        if same {
            return;
        }
        let Some(p) = now else { return };
        self.chosen = vec![false; p.items.len()];
        self.left_out = self.chosen.clone();
        self.rest = Some(Arc::clone(&p));
        self.delete_first = p.delete_first;
        self.free = FreeSpace::default();
        self.selected.clear();
        self.anchor = None;
        self.rows_for = None;
        self.confirm = None;
        self.rule = None;
        self.filter_changed = false;
        self.plan = Some(p);
    }

    /// Something else may delete or write files in the target.
    fn follow_space(&mut self, ctx: &egui::Context) {
        let Some(rest) = &mut self.rest else { return };
        if let Some(bytes) = self.free.follow(&rest.target, ctx)
            && bytes != rest.space.available
        {
            Arc::make_mut(rest).set_available(bytes);
        }
    }

    /// May entries be left out, and the plan be executed?
    fn is_open(&self) -> bool {
        let s = self.task.state();
        let current = match (&self.plan, &s.plan) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        current
            && match s.phase {
                Phase::Asking => matches!(s.question, Some(Question::Plan)),
                Phase::Done => matches!(s.done, Some(Done::Compared | Done::NotStarted(_))),
                _ => false,
            }
    }

    fn header(&mut self, ui: &mut Ui, data: &Data, confirm: bool, requests: &mut Vec<Request>) {
        let task = Arc::clone(&self.task);
        let job = &task.job;
        let file = data
            .tree
            .jobs
            .iter()
            .map(|e| &e.path)
            .find(|p| **p == job.file || std::fs::canonicalize(p).is_ok_and(|c| c == job.file));
        let file = file.cloned();
        self.job_box(ui, |v, ui| v.actions(ui, file.as_ref(), confirm, requests));
    }

    /// Shown from right to left if they are next to the name.
    fn actions(
        &mut self,
        ui: &mut Ui,
        file: Option<&PathBuf>,
        confirm: bool,
        requests: &mut Vec<Request>,
    ) {
        let phase = self.task.phase();
        let idle = phase == Phase::Done;
        if let Some(file) = file.filter(|_| idle) {
            if button(ui, icon::COMPARE, "Compare again").clicked() {
                requests.push(Request::Compare {
                    file: file.clone(),
                    delete_first: false,
                });
            }
            if button(ui, icon::EDIT, "Edit job").clicked() {
                requests.push(Request::Edit(file.clone()));
            }
        }
        if self.is_open() {
            let enabled = self.task.job.job.enabled;
            let run = primary(ui, enabled, Some(icon::RUN), "Run");
            if run
                .on_disabled_hover_text("The job is disabled; enable it in the editor")
                .clicked()
                && let Some(p) = &self.rest
            {
                if confirm || has_questions(p) {
                    self.confirm = Some(Confirm {
                        plan: Arc::clone(p),
                        allow: Allow::default(),
                        typed: String::new(),
                    });
                } else {
                    self.start(Allow::default(), requests);
                }
            }
        }
        if phase != Phase::Done {
            let label = if self.task.is_stopping() {
                "Stopping …"
            } else if phase == Phase::Asking {
                "Cancel"
            } else {
                "Stop"
            };
            if button(ui, icon::STOP, label).clicked() {
                self.task.stop();
            }
        }
        if phase == Phase::Running {
            let paused = self.task.state().paused.is_some();
            let (icon, label) = if paused {
                (icon::RUN, "Continue")
            } else {
                (icon::PAUSE, "Pause")
            };
            if button(ui, icon, label).clicked() {
                self.task.pause(!paused);
            }
        }
    }

    /// What it is about. The colored frame means that the job is in progress.
    fn job_box(&mut self, ui: &mut Ui, actions: impl FnOnce(&mut Self, &mut Ui)) {
        let s = skin(ui);
        let line = if self.task.is_active() {
            s.accent
        } else {
            s.line
        };
        let frame = egui::Frame::new()
            .stroke(egui::Stroke::new(1.5, line))
            .corner_radius(8)
            .inner_margin(egui::Margin::symmetric(12, 7));
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let size = egui::vec2(ui.available_width(), 36.0);
            if size.x < 720.0 {
                ui.horizontal(|ui| self.names(ui));
                ui.horizontal_wrapped(|ui| actions(self, ui));
                return;
            }
            let right = egui::Layout::right_to_left(egui::Align::Center);
            ui.allocate_ui_with_layout(size, right, |ui| {
                actions(self, ui);
                let left = egui::Layout::left_to_right(egui::Align::Center);
                ui.with_layout(left, |ui| self.names(ui));
            });
        });
    }

    fn names(&self, ui: &mut Ui) {
        let (s, job) = (skin(ui), &self.task.job.job);
        let size = egui::Vec2::splat(34.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let (fill, tint) = if self.task.is_active() {
            (s.accent, s.on_accent())
        } else {
            (s.button, s.text)
        };
        let symbol = match &job.icon {
            Some(i) => visible(&i.symbol),
            None => icon::TARGET.0.to_owned(),
        };
        let paint = ui.painter();
        paint.circle_filled(rect.center(), 17.0, fill);
        let font = egui::FontId::proportional(17.0);
        let center = egui::Align2::CENTER_CENTER;
        paint.text(rect.center(), center, symbol, font, tint);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.spacing_mut().interact_size.y = 0.0;
            cell(ui, RichText::new(visible(&job.name)).font(bold(15.0)));
            let way = format!("{}  →  {}", show(&job.source), show(&job.target));
            cell(ui, colored(ui, Tone::Weak, &way)).on_hover_text(way);
        });
    }

    fn progress(&self, ui: &mut Ui, task: &Task) {
        let progress = task.progress();
        let s = task.state();
        match s.phase {
            Phase::Queued => {
                ui.label("Waiting for the jobs before this one.");
            }
            Phase::Commands => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Running the commands of the job …");
                });
            }
            Phase::Scanning => {
                let n = s.scan.as_ref().map_or(String::new(), |c| c.describe());
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Comparing source and target, {n} …"));
                });
            }
            Phase::Asking | Phase::Done => {}
            Phase::Running => {
                let Some(p) = progress else { return };
                if let Some(PauseReason::TargetFull { needed, available }) = &s.paused {
                    let warn = ui.visuals().warn_fg_color;
                    egui::Frame::group(ui.style())
                        .fill(warn.gamma_multiply(0.12))
                        .stroke(egui::Stroke::new(1.0, warn))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let text = "Paused: the target is full";
                            ui.label(RichText::new(text).font(bold(14.0)));
                            ui.label(format!(
                                "{} available, the next file has {}. Make space and continue, or stop the run.",
                                human_bytes(*available),
                                human_bytes(*needed)
                            ));
                        });
                }
                let label = if p.is_finishing {
                    "finishing …".to_owned()
                } else {
                    format!("{} %", p.percent())
                };
                ui.horizontal(|ui| {
                    let right = egui::Layout::right_to_left(egui::Align::Center);
                    ui.with_layout(right, |ui| {
                        ui.label(RichText::new(label).font(bold(14.0)));
                        layout::progress(ui, p.fraction());
                    });
                });
                let mut text = format!(
                    "{} of {} entries  ·  {} of {}",
                    p.items,
                    p.items_total,
                    human_bytes(p.bytes),
                    human_bytes(p.bytes_total)
                );
                let busy = s
                    .run
                    .as_ref()
                    .is_some_and(|r| r.target_busy.load(Ordering::Relaxed));
                if s.paused.is_some() {
                    text += "  ·  paused";
                } else if busy {
                    text += "  ·  the target is busy, waiting";
                } else if s
                    .run
                    .as_ref()
                    .is_some_and(|r| r.verifying.load(Ordering::Relaxed))
                {
                    text += "  ·  comparing the copy with the source";
                } else if p.is_finishing {
                    text += "  ·  waiting until everything is written to the device";
                } else {
                    text += &format!("  ·  {}/s", human_bytes(p.rate as u64));
                    if let Some(left) = p.left() {
                        text += &format!("  ·  {} left", duration(left));
                    }
                }
                ui.label(text);
                cell(ui, colored(ui, Tone::Weak, show(&p.current)));
            }
        }
    }

    fn result(&self, ui: &mut Ui, task: &Task) {
        let s = task.state();
        match &s.done {
            None => {}
            Some(Done::Compared) => {
                let n = self.plan.as_ref().is_some_and(|p| p.summary.has_changes());
                let text = if n {
                    "Compared. Nothing has been changed yet.".to_owned()
                } else {
                    "Source and target are the same; there is nothing to do.".to_owned()
                };
                ui.label(text);
            }
            Some(Done::NotStarted(why)) => {
                ui.label(colored(ui, Tone::Warn, "Not started, nothing was changed."));
                for w in why {
                    ui.label(format!("• {}", visible(w)));
                }
            }
            Some(Done::Failed(e)) => {
                ui.label(colored(ui, Tone::Bad, format!("✖ {}", visible(e))));
            }
            Some(Done::Finished { report: r, log }) => {
                let status = r.status().to_string();
                let mut text = format!("{} {status}", status_icon(&status));
                if let Some(why) = &r.aborted {
                    text += &format!(": {why}");
                }
                ui.label(colored(ui, status_tone(&status), text).font(bold(14.0)));
                let d = &r.done;
                ui.label(format!(
                    "{} copied, {} overwritten ({}), {} deleted, {} errors, {} warnings, {}",
                    d.copy_new.count,
                    d.overwrite.count,
                    human_bytes(d.copy_new.bytes + d.overwrite.bytes),
                    d.deletions(),
                    r.failures.len(),
                    r.warnings.len(),
                    duration(r.duration),
                ));
                if r.verified > 0 {
                    ui.label(format!("{} copies verified.", r.verified));
                }
                if r.conflicts > 0 {
                    ui.label(format!("{} conflicts were not processed.", r.conflicts));
                }
                if r.deletions_postponed > 0 {
                    ui.label(format!(
                        "{} entries were NOT deleted, because not everything could be copied.",
                        r.deletions_postponed
                    ));
                }
                if r.owner_skipped {
                    ui.label("The owner of some entries could not be kept (needs root).");
                }
                if r.aborted.is_some() {
                    ui.label("The target is consistent; the next run does what is left.");
                }
                match log {
                    Some(p) => {
                        if button(ui, icon::LOGS, "Open log")
                            .on_hover_text(show(p))
                            .clicked()
                        {
                            widgets::open(p);
                        }
                    }
                    None if r.status() == RunStatus::Success => {
                        ui.label(colored(ui, Tone::Weak, "Log discarded (no errors)"));
                    }
                    None => {}
                }
            }
        }
    }

    /// Follows what is left out, so that it is visible when the rest fits.
    fn space(&mut self, ui: &mut Ui) {
        let (Some(rest), Some(plan)) = (&self.rest, self.plan.clone()) else {
            return;
        };
        let p = Arc::clone(rest);
        if !plan.summary.has_changes() {
            return;
        }
        let s = &p.space;
        let mut text = format!(
            "Space: {} needed, {} available",
            human_bytes(s.needed),
            human_bytes(s.available)
        );
        let tone = if s.sufficient {
            text += "  ·  ✔ enough";
            Tone::Good
        } else {
            let missing = (s.needed + s.reserve).saturating_sub(s.available);
            text += &format!("  ·  ✖ {} too little", human_bytes(missing));
            if s.reserve > 0 {
                text += &format!(" ({} should stay free)", human_bytes(s.reserve));
            }
            Tone::Bad
        };
        let is_left_out = |i: &&PlanItem| i.action == Action::Skip(SkipReason::LeftOut);
        let out = p.items.iter().filter(is_left_out).count();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(colored(ui, tone, text));
            if s.change < 0 {
                let freed = human_bytes(s.change.unsigned_abs());
                ui.label(colored(ui, Tone::Weak, format!("{freed} more afterwards")));
            }
            if out > 0 {
                let n = widgets::count_of(out, "entry", "entries");
                ui.label(colored(ui, Tone::Weak, format!("{n} left out")));
                if button(ui, icon::INCLUDE, "Include everything").clicked() {
                    self.chosen.fill(false);
                    changed = true;
                }
            }
        });
        // What cannot be copied may exist only in the target.
        let deletes = p.items.iter().any(PlanItem::is_surplus_deletion);
        if deletes && !p.deletions_postponed() {
            ui.horizontal_wrapped(|ui| {
                // The order of a comparison for deleting first cannot be restored.
                let first =
                    egui::Checkbox::new(&mut self.delete_first, "Delete surplus files first");
                changed |= ui
                    .add_enabled(!plan.delete_first, first)
                    .on_hover_text(
                        "Makes space before copying. If copying fails afterwards, the deleted \
                         files are gone nevertheless.",
                    )
                    .changed();
                let is_other = |i: &PlanItem| Plan::can_leave_out(i) && !i.is_surplus_deletion();
                if p.items.iter().any(is_other)
                    && button(ui, icon::DELETE, "Only delete")
                        .on_hover_text("Leaves out everything else, to make space with this run")
                        .clicked()
                {
                    for (item, chosen) in plan.items.iter().zip(&mut self.chosen) {
                        *chosen |= !item.is_surplus_deletion();
                    }
                    changed = true;
                }
                let fits = |w: &SafetyWarning| {
                    matches!(w, SafetyWarning::NotEnoughSpace { fits_if_deleted_first, .. }
                        if *fits_if_deleted_first)
                };
                if p.warnings.iter().any(fits) {
                    let text = "There is enough space if surplus files are deleted first.";
                    ui.label(colored(ui, Tone::Warn, text));
                }
            });
        }
        if changed {
            self.update_rest(&plan);
        }
    }

    fn warnings(&self, ui: &mut Ui) {
        let Some(p) = &self.rest else { return };
        let n = p.warnings.len() + p.errors.len();
        if n == 0 {
            return;
        }
        let serious = !p.errors.is_empty() || p.warnings.iter().any(SafetyWarning::is_serious);
        let tone = if serious { Tone::Bad } else { Tone::Warn };
        egui::CollapsingHeader::new(colored(
            ui,
            tone,
            format!("⚠ {} about this plan", widgets::count(n, "warning")),
        ))
        .id_salt("warnings")
        .default_open(serious)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(130.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for w in &p.warnings {
                        let tone = if w.is_serious() {
                            Tone::Bad
                        } else {
                            Tone::Warn
                        };
                        ui.label(colored(ui, tone, visible(&w.to_string())));
                    }
                    for e in p.errors.iter().take(200) {
                        ui.label(colored(ui, Tone::Bad, visible(e)));
                    }
                    if p.errors.len() > 200 {
                        ui.label(format!("… {} more errors", p.errors.len() - 200));
                    }
                });
        });
    }

    fn filters(&mut self, ui: &mut Ui, state: &mut UiState) {
        let id = self.task.job.id.clone();
        let summary = self
            .rest
            .as_ref()
            .map_or_else(PlanSummary::default, |p| p.summary.clone());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            for c in Category::ALL {
                let n = c.count(&summary);
                let hidden = state.hidden.get(&id).is_some_and(|h| h.contains(c.name()));
                let mut text = format!("{} {}", c.name(), n.count);
                if n.bytes > 0 {
                    text += &format!(" ({})", human_bytes(n.bytes));
                }
                let text = if n.count == 0 {
                    colored(ui, Tone::Weak, text)
                } else {
                    colored(ui, c.tone(), text)
                };
                let r = filter(ui, !hidden, text);
                if r.on_hover_text("Show or hide these entries").clicked() {
                    let set = state.hidden.entry(id.clone()).or_default();
                    if !set.remove(c.name()) {
                        set.insert(c.name().to_owned());
                    }
                    if set.is_empty() {
                        state.hidden.remove(&id);
                    }
                }
            }
            ui.label(colored(
                ui,
                Tone::Weak,
                format!("Unchanged {}", summary.equal),
            ));
            ui.separator();
            toggle_value(ui, &mut state.tree, false, "List");
            toggle_value(ui, &mut state.tree, true, "Tree");
            // The name stays next to its field.
            if ui.available_size_before_wrap().x < 260.0 {
                ui.end_row();
            } else {
                ui.separator();
            }
            let l = ui.label(colored(ui, Tone::Weak, "Search"));
            ui.add(field(&mut self.search).desired_width(180.0))
                .labelled_by(l.id);
        });
    }

    fn update_rows(&mut self, state: &UiState) {
        let hidden = state
            .hidden
            .get(&self.task.job.id)
            .cloned()
            .unwrap_or_default();
        let wanted = (self.search.clone(), state.tree, hidden);
        if self.rows_for.as_ref() == Some(&wanted) {
            return;
        }
        let Some(p) = &self.plan else { return };
        let (search, tree, hidden) = &wanted;
        let search = search.trim().to_lowercase();
        let is_shown = |(_, i): &(usize, &PlanItem)| {
            !is_consequence(i)
                && !hidden.contains(Category::of(i).name())
                && (search.is_empty()
                    || i.rel_path
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&search))
        };
        let shown: Vec<usize> = p
            .items
            .iter()
            .enumerate()
            .filter(is_shown)
            .map(|(n, _)| n)
            .collect();
        self.rows = if *tree {
            tree_rows(p, shown, &self.closed)
        } else {
            shown
                .into_iter()
                .map(|item| Row {
                    item,
                    depth: 1,
                    is_item: true,
                    below: 0,
                })
                .collect()
        };
        self.rows_for = Some(wanted);
    }

    fn list(&mut self, ui: &mut Ui, state: &mut UiState, requests: &mut Vec<Request>) {
        self.update_rows(state);
        let Some(p) = self.plan.clone() else { return };
        let is_open = self.is_open();
        let look = state.look.clone();
        let height = widgets::table_style(ui, &look);
        let modifiers = ui.input(|i| i.modifiers);
        let is_tree = state.tree;
        let mut widths = Vec::new();
        let mut toggle = None;
        let mut leave_out = None;
        let mut folder = None;
        let mut exclude = None;
        let mut click = None;
        widgets::table(ui, state, "plan", &WIDTHS)
            .header(height + 2.0, |mut h| {
                for name in COLUMNS {
                    h.col(|ui| {
                        column_name(ui, &look, name);
                    });
                }
            })
            .body(|body| {
                widths = body.widths().to_vec();
                body.rows(height, self.rows.len(), |mut r| {
                    let row = self.rows[r.index()];
                    let item = &p.items[row.item];
                    let path = row_path(item, row, is_tree);
                    r.set_selected(row.is_item && self.selected.contains(&row.item));
                    let out = row.is_item && self.left_out.get(row.item) == Some(&true);
                    item_row(&mut r, &p, row, &path, out, is_tree, &self.closed);
                    let index = r.index();
                    let resp = r.response();
                    let is_selected = row.is_item && self.selected.contains(&row.item);
                    widgets::row_frame(&resp, &look, is_selected);
                    if resp.clicked() {
                        if row.below > 0 && !(modifiers.command || modifiers.shift) {
                            toggle = Some(path.clone());
                        }
                        click = Some((index, modifiers));
                    }
                    if resp.secondary_clicked()
                        && !(row.is_item && self.selected.contains(&row.item))
                    {
                        click = Some((index, egui::Modifiers::NONE));
                    }
                    resp.context_menu(|ui| {
                        if is_open {
                            if menu_item(ui, icon::LEAVE_OUT, "Leave out of this run").clicked() {
                                leave_out = Some((path.clone(), row, true));
                            }
                            if menu_item(ui, icon::INCLUDE, "Include again").clicked() {
                                leave_out = Some((path.clone(), row, false));
                            }
                            // Of all selected entries, if this is one of them.
                            let folders = if row.is_item {
                                let selected = self.selected.iter();
                                common_folders(selected.map(|i| p.items[*i].rel_path.as_path()))
                            } else {
                                common_folders([path.as_path()].into_iter())
                            };
                            if !folders.is_empty() {
                                for (label, out) in
                                    [("Leave out folder", true), ("Include folder again", false)]
                                {
                                    ui.menu_button(label, |ui| {
                                        for f in &folders {
                                            if ui.button(show(f)).clicked() {
                                                folder = Some((f.clone(), out));
                                            }
                                        }
                                    });
                                }
                            }
                        }
                        if menu_item(ui, icon::EXCLUDE, "Exclude permanently…").clicked() {
                            exclude = Some((path.clone(), row));
                        }
                        ui.separator();
                        if menu_item(ui, icon::SOURCE, "Open the folder in the source").clicked() {
                            widgets::open(&existing_folder(&p.source, &path));
                        }
                        if menu_item(ui, icon::TARGET, "Open the folder in the target").clicked() {
                            widgets::open(&existing_folder(&p.target, &path));
                        }
                        if menu_item(ui, icon::COPY, "Copy path").clicked() {
                            ui.ctx().copy_text(path.to_string_lossy().into_owned());
                        }
                    });
                });
            });
        keep_widths(ui, state, "plan", &widths);
        if let Some((index, m)) = click {
            self.select(index, m);
        }
        if let Some(path) = toggle {
            if !self.closed.remove(&path) {
                self.closed.insert(path);
            }
            self.rows_for = None;
        }
        if let Some((path, row, out)) = leave_out {
            self.choose(&p, &path, row, out);
        }
        if let Some((f, out)) = folder {
            self.choose_folder(&p, &f, out);
        }
        if let Some((path, row)) = exclude {
            let items: Vec<&PlanItem> = self.selected.iter().map(|i| &p.items[*i]).collect();
            let folder = (!row.is_item).then_some(path.as_path());
            match RuleDialog::new(&self.task.job.file, &items, folder) {
                Ok(d) => self.rule = Some(d),
                Err(e) => requests.push(Request::Error(e)),
            }
        }
    }

    fn select(&mut self, index: usize, m: egui::Modifiers) {
        if m.shift
            && let Some(a) = self.anchor
        {
            let range = a.min(index)..=a.max(index).min(self.rows.len() - 1);
            self.selected = self.rows[range]
                .iter()
                .filter(|r| r.is_item)
                .map(|r| r.item)
                .collect();
            return;
        }
        self.anchor = Some(index);
        let row = self.rows[index];
        if !m.command {
            self.selected.clear();
        }
        if row.is_item && !self.selected.remove(&row.item) {
            self.selected.insert(row.item);
        }
    }

    /// Leaves out the selected items, or includes them again. A folder of the tree stands
    /// for everything in it.
    fn choose(&mut self, p: &Plan, path: &Path, row: Row, out: bool) {
        for i in &self.selected {
            self.chosen[*i] = out;
        }
        if row.below > 0 || !row.is_item {
            for (item, chosen) in p.items.iter().zip(&mut self.chosen) {
                if item.rel_path.starts_with(path) {
                    *chosen = out;
                }
            }
        }
        if !out {
            self.include_needed(p, path);
        }
        self.update_rest(p);
    }

    /// Leaves out everything in a folder, or includes it again.
    fn choose_folder(&mut self, p: &Plan, folder: &Path, out: bool) {
        for (item, chosen) in p.items.iter().zip(&mut self.chosen) {
            if item.rel_path.starts_with(folder) {
                *chosen = out;
            }
        }
        if !out {
            self.include_needed(p, folder);
        }
        self.update_rest(p);
    }

    fn update_rest(&mut self, p: &Plan) {
        self.left_out = p.dependents(&self.chosen);
        let mut rest = p.clone();
        rest.leave_out(&self.chosen);
        if self.delete_first {
            rest.put_deletions_first();
        }
        if let Some(bytes) = self.free.now {
            rest.set_available(bytes);
        }
        self.rest = Some(Arc::new(rest));
    }

    /// What was included again is only processed if what it depends on is: the folders above
    /// it, and for the deletion of a folder everything in it.
    fn include_needed(&mut self, p: &Plan, path: &Path) {
        let selected = self.selected.iter().map(|i| p.items[*i].rel_path.as_path());
        let needed = self.selected.iter().flat_map(|i| {
            let i = &p.items[*i];
            [i.link_to.as_deref(), i.makes_way_for.as_deref()]
        });
        let above: HashSet<&Path> = selected
            .chain([path])
            .chain(needed.flatten())
            .flat_map(Path::ancestors)
            .collect();
        let is_deleted = |i: &&usize| p.items[**i].action == Action::DeleteDir;
        let folders: HashSet<&Path> = self
            .selected
            .iter()
            .filter(is_deleted)
            .map(|i| p.items[*i].rel_path.as_path())
            .collect();
        for (item, chosen) in p.items.iter().zip(&mut self.chosen) {
            let path = item.rel_path.as_path();
            if *chosen && (above.contains(path) || path.ancestors().any(|a| folders.contains(a))) {
                *chosen = false;
            }
        }
    }

    fn questions(&mut self, ctx: &egui::Context, requests: &mut Vec<Request>) {
        let question = self.task.state().question.clone();
        if let Some(Question::Hooks(hooks)) = question {
            let mut answer = None;
            layout::dialog(ctx, "hooks", 560.0, |ui| {
                layout::title(ui, "This job contains commands");
                ui.label("Only execute them if you know what they do.");
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for (when, commands) in hooks.all() {
                            for c in commands {
                                ui.label(format!("{when}:"));
                                ui.monospace(visible(c));
                            }
                        }
                    });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if push(ui, "Execute them").clicked() {
                        answer = Some(Answer::Hooks(true));
                    }
                    if push(ui, "Run without them").clicked() {
                        answer = Some(Answer::Hooks(false));
                    }
                    if push(ui, "Cancel").clicked() {
                        answer = Some(Answer::Cancel);
                    }
                });
            });
            if let Some(a) = answer {
                self.task.answer(a);
            }
            return;
        }
        self.rule_dialog(ctx, requests);
        let Some(mut c) = self.confirm.take() else {
            return;
        };
        if !self.is_open() {
            return;
        }
        // The available space may have changed.
        if let Some(p) = &self.rest {
            c.plan = Arc::clone(p);
        }
        let mut decision = None;
        let r = layout::dialog(ctx, "confirm", 560.0, |ui| {
            decision = c.show(ui);
        });
        match decision {
            Some(true) => self.start(c.allow, requests),
            Some(false) => {}
            None if r.should_close() => {}
            None => self.confirm = Some(c),
        }
    }

    fn rule_dialog(&mut self, ctx: &egui::Context, requests: &mut Vec<Request>) {
        let (Some(d), Some(p)) = (&mut self.rule, self.plan.clone()) else {
            return;
        };
        let Some(decision) = d.show(ctx, &p) else {
            return;
        };
        self.rule = None;
        let Decision::Saved(matches) = decision else {
            return;
        };
        self.filter_changed = true;
        requests.push(Request::Refresh);
        // A plan that is waiting for its confirmation was made with the old filter.
        if self.is_open() {
            for i in matches {
                self.chosen[i] = true;
            }
            self.update_rest(&p);
        }
    }

    fn start(&mut self, allow: Allow, requests: &mut Vec<Request>) {
        let choice = Choice {
            left_out: self.chosen.clone(),
            allow,
            delete_first: self.delete_first,
        };
        if self.task.phase() == Phase::Asking {
            self.task.answer(Answer::Plan(choice));
            return;
        }
        requests.push(Request::Run {
            file: self.task.job.file.clone(),
            compared: Some((self.task.id, choice)),
            delete_first: self.delete_first,
        });
    }
}

/// Is there anything the user has to see or allow before the plan is executed?
fn has_questions(p: &Plan) -> bool {
    let is_unusual = |w: &SafetyWarning| matches!(w, SafetyWarning::SameTimeOtherContents { .. });
    p.delete_first
        || !blockers(p, &Allow::default()).is_empty()
        || p.warnings.iter().any(is_unusual)
}

impl Confirm {
    /// Returns whether to start, as soon as that is decided.
    fn show(&mut self, ui: &mut Ui) -> Option<bool> {
        let p = &self.plan;
        let deletions = p.summary.deletions();
        layout::title(ui, format!("Run {}?", visible(&p.job_name)));
        ui.label(format!("Target: {}", show(&p.target)));
        let overwritten = p.items.iter().filter(|i| i.overwrites()).count();
        let new = p.summary.copy_new.count;
        let bytes = p.summary.copy_new.bytes + p.summary.overwrite.bytes;
        let deleted = if p.deletions_postponed() {
            "deletes nothing".to_owned()
        } else {
            format!("deletes {deletions}")
        };
        ui.label(format!(
            "This run copies {new} new files, overwrites {overwritten} and {deleted} entries ({}).",
            human_bytes(bytes)
        ));
        let is_left_out = |i: &&PlanItem| i.action == Action::Skip(SkipReason::LeftOut);
        let left_out = p.items.iter().filter(is_left_out).count();
        if left_out > 0 {
            ui.label(format!("{left_out} entries are left out."));
        }
        ui.add_space(4.0);
        for w in &p.warnings {
            let need = safety::need(w, p);
            let overwrites_unusually = matches!(w, SafetyWarning::SameTimeOtherContents { .. });
            if need == Need::Nothing && !w.is_serious() && !overwrites_unusually {
                continue;
            }
            let tone = if need == Need::Never {
                Tone::Bad
            } else {
                Tone::Warn
            };
            ui.label(colored(ui, tone, format!("⚠ {}", visible(&w.to_string()))));
            match need {
                Need::Nothing => {}
                Need::Never => {
                    ui.label("The run cannot be started like this.");
                }
                Need::CreateTarget => {
                    ui.checkbox(&mut self.allow.create_target, "Create the target directory");
                }
                Need::ChangedDevice => {
                    ui.checkbox(
                        &mut self.allow.changed_device,
                        "The other device is intended",
                    );
                }
                Need::UnmountedSource => {
                    ui.checkbox(
                        &mut self.allow.unmounted_source,
                        "The source really is on the system disk",
                    );
                }
                Need::Deletions(n) => {
                    ui.horizontal(|ui| {
                        let l = ui.label(format!("Type {n} to confirm the deletions:"));
                        ui.add(field(&mut self.typed).desired_width(90.0))
                            .labelled_by(l.id);
                    });
                    self.allow.deletions = (self.typed.trim() == n.to_string()).then_some(n);
                }
            }
        }
        if p.delete_first {
            let text = if p.deletions_postponed() {
                CANNOT_DELETE_FIRST
            } else {
                "Surplus files are deleted BEFORE copying. If copying fails afterwards, they are gone."
            };
            ui.label(colored(ui, Tone::Warn, text));
        }
        ui.add_space(8.0);
        let allowed = blockers(p, &self.allow).is_empty();
        ui.horizontal(|ui| {
            if primary(ui, allowed, Some(icon::RUN), "Start").clicked() {
                return Some(true);
            }
            push(ui, "Back").clicked().then_some(false)
        })
        .inner
    }
}

fn messages(ui: &mut Ui, task: &Task) {
    let s = task.state();
    if s.messages.is_empty() {
        return;
    }
    let bad = s
        .messages
        .iter()
        .filter(|m| m.level == Level::Error)
        .count();
    let mut title = widgets::count(s.messages.len() + s.more_messages, "message");
    if bad > 0 {
        title += &format!(", {}", widgets::count(bad, "error"));
    }
    let title = colored(ui, if bad > 0 { Tone::Bad } else { Tone::Weak }, title);
    egui::CollapsingHeader::new(title)
        .id_salt("messages")
        .default_open(true)
        .show(ui, |ui| {
            let height = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::vertical()
                .id_salt("messages")
                .max_height(140.0)
                .auto_shrink([false, true])
                .stick_to_bottom(true)
                .show_rows(ui, height, s.messages.len(), |ui, range| {
                    for m in &s.messages[range] {
                        let text = match m.level {
                            Level::Info => RichText::new(&m.text),
                            Level::Warning => colored(ui, Tone::Warn, &m.text),
                            Level::Error => colored(ui, Tone::Bad, &m.text),
                        };
                        cell(ui, text);
                    }
                });
            if s.more_messages > 0 {
                ui.label(format!("{} more, see the log", s.more_messages));
            }
        });
}

/// The first `n` components of a path.
fn ancestor(path: &Path, n: usize) -> &Path {
    let total = path.components().count();
    path.ancestors()
        .nth(total.saturating_sub(n))
        .unwrap_or(path)
}

fn row_path(item: &PlanItem, row: Row, tree: bool) -> PathBuf {
    if tree {
        ancestor(&item.rel_path, row.depth).to_owned()
    } else {
        item.rel_path.clone()
    }
}

/// Sorts the items by path and adds the folders they are in.
fn tree_rows(p: &Plan, mut shown: Vec<usize>, closed: &HashSet<PathBuf>) -> Vec<Row> {
    let path = |i: usize| p.items[i].rel_path.as_path();
    shown.sort_by(|a, b| path(*a).cmp(path(*b)).then(a.cmp(b)));
    let mut out: Vec<Row> = Vec::new();
    // Rows of the folders above the current item, one per level.
    let mut above: Vec<usize> = Vec::new();
    for item in shown {
        let parts: Vec<Component> = path(item).components().collect();
        let same = match above.last() {
            Some(last) => {
                let r: Row = out[*last];
                let before = path(r.item).components().take(r.depth);
                before.zip(&parts).take_while(|(a, b)| a == *b).count()
            }
            None => 0,
        };
        // An entry replaced by one of another type has two items with the same path.
        above.truncate(same.min(parts.len() - 1));
        for depth in above.len() + 1..parts.len() {
            above.push(out.len());
            out.push(Row {
                item,
                depth,
                is_item: false,
                below: 0,
            });
        }
        for a in &above {
            out[*a].below += 1;
        }
        above.push(out.len());
        out.push(Row {
            item,
            depth: parts.len(),
            is_item: true,
            below: 0,
        });
    }
    // Without what is in closed folders.
    let mut hidden_below: Option<usize> = None;
    out.retain(|r| {
        if hidden_below.is_some_and(|d| r.depth > d) {
            return false;
        }
        let is_closed = r.below > 0 && closed.contains(ancestor(path(r.item), r.depth));
        hidden_below = is_closed.then_some(r.depth);
        true
    });
    out
}

fn existing_folder(root: &Path, rel: &Path) -> PathBuf {
    let path = root.join(rel);
    path.ancestors()
        .find(|p| p.is_dir())
        .unwrap_or(root)
        .to_owned()
}

fn action_name(item: &PlanItem, mode: DeleteMode) -> &'static str {
    match &item.action {
        Action::CreateDir => "create folder",
        Action::CopyNew if item.kind.is_symlink() => "create link",
        Action::CopyNew => "copy",
        Action::Overwrite => "overwrite",
        Action::HardLink => "hard link",
        Action::UpdateMeta => "metadata",
        Action::SetDirTimes => "folder time",
        Action::RenameCase => "rename",
        Action::DeleteFile | Action::DeleteDir if mode == DeleteMode::Versioned => "to versions",
        Action::DeleteFile => "delete",
        Action::DeleteDir => "delete folder",
        Action::Skip(SkipReason::LeftOut) => "left out",
        Action::Skip(_) => "skip",
        Action::Conflict(_) => "conflict",
    }
}

fn reason(item: &PlanItem) -> String {
    match &item.action {
        Action::Skip(r) => return r.to_string(),
        Action::Conflict(why) => return visible(why),
        Action::RenameCase => {
            let from = item.rename_from.as_deref().map(show);
            return format!("from {}", from.unwrap_or_default());
        }
        _ => {}
    }
    if let Some(way) = &item.makes_way_for {
        return format!("makes way for {}", show(way));
    }
    match &item.diff {
        DiffKind::OnlySource => "only in the source".into(),
        DiffKind::OnlyTarget => "only in the target".into(),
        DiffKind::TypeMismatch { .. } => "other type".into(),
        DiffKind::Differs(r) => r
            .difference(DiffReasons::NAME_CASE)
            .names()
            .join(", ")
            .replace('_', " "),
        DiffKind::Equal => String::new(),
    }
}

fn time(t: Timestamp) -> String {
    let nanos = i32::try_from(t.nanos).unwrap_or(0);
    jiff::Timestamp::new(t.secs, nanos).map_or_else(|_| "?".into(), widgets::when)
}

#[allow(clippy::too_many_arguments)]
fn item_row(
    r: &mut egui_extras::TableRow<'_, '_>,
    p: &Plan,
    row: Row,
    path: &Path,
    left_out: bool,
    tree: bool,
    closed: &HashSet<PathBuf>,
) {
    let item = &p.items[row.item];
    let tone = Category::of(item).tone();
    let style = |ui: &Ui, text: String| {
        if left_out {
            colored(ui, Tone::Weak, text).strikethrough()
        } else {
            RichText::new(text)
        }
    };
    r.col(|ui| {
        if row.is_item {
            let text = if left_out {
                colored(ui, Tone::Weak, "left out")
            } else {
                colored(ui, tone, action_name(item, p.delete_mode))
            };
            cell(ui, text);
        }
    });
    r.col(|ui| {
        let mut text = if tree {
            ui.add_space((row.depth as f32 - 1.0) * 16.0);
            path.file_name()
                .map_or(String::new(), |n| show(Path::new(n)))
        } else {
            show(path)
        };
        if !row.is_item || item.kind == Kind::Dir {
            text.push('/');
        }
        if row.is_item
            && let Kind::Symlink { target } = &item.kind
        {
            text += &format!(" → {}", show(target));
        }
        if row.below > 0 {
            let arrow = if closed.contains(path) { "⏵" } else { "⏷" };
            text = format!("{arrow} {text}  ({})", row.below);
        } else if tree {
            ui.add_space(16.0);
        }
        cell(ui, style(ui, text)).on_hover_text(show(path));
    });
    if !row.is_item {
        for _ in 2..COLUMNS.len() {
            r.col(|_| {});
        }
        return;
    }
    r.col(|ui| {
        let text = reason(item);
        cell(ui, style(ui, text));
    });
    let [src, dst] = item.before_after;
    let is_dir = item.kind == Kind::Dir;
    for side in [src, dst] {
        r.col(|ui| {
            if let Some((size, _)) = side.filter(|_| !is_dir) {
                cell(ui, style(ui, human_bytes(size)));
            }
        });
    }
    for side in [src, dst] {
        r.col(|ui| {
            if let Some((_, t)) = side {
                cell(ui, style(ui, time(t)));
            }
        });
    }
}
