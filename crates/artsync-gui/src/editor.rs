//! The form for the settings of a job. The JSON file remains the source of truth.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use artsync_config::{
    CompareMethod, DeleteMode, FilterSyntax, FsyncMode, Job, JobEntry, OnConnect, OnTargetFull,
    OwnerMode, Paths, SlowTarget, SymlinkMode, TargetDevice, create_job, load_job, save_job,
};
use artsync_core::Filter;
use artsync_core::mounts::Mounts;
use artsync_core::names::{show, visible};
use artsync_core::scan::{ExcludeReason, ScanControl, ScanOptions, scan_with_control};
use artsync_core::storage::ScanThreads;
use eframe::egui::{self, Ui};

use crate::app::Request;
use crate::appearance::{icon_picker, icon_text};
use crate::job_list::{name_and_group, target_file};
use crate::schedule_form::ScheduleForm;
use crate::widgets::{FolderDialog, Tone, colored};

pub struct Editor {
    /// Job file and its contents when it was opened. `None` for a new job.
    original: Option<(PathBuf, Job)>,
    job: Job,
    group: String,
    key: String,
    groups: BTreeSet<String>,
    text: Texts,
    /// Everything as it was opened, to recognize changes.
    opened: (Job, Texts),
    browse_source: FolderDialog,
    browse_target: FolderDialog,
    volumes: Vec<(PathBuf, String, String)>,
    preview: Option<Preview>,
    error: Option<String>,
    /// The file was changed by something else.
    conflict: Option<Box<Job>>,
    ask_close: bool,
}

/// Fields that are edited as text.
#[derive(Clone, PartialEq, Default)]
struct Texts {
    source: String,
    target: String,
    uuid: String,
    include: String,
    exclude: String,
    size_min: String,
    size_max: String,
    time_shifts: String,
    version_dir: String,
    pre: String,
    post_success: String,
    post_error: String,
    post: String,
    schedule: ScheduleForm,
}

impl Texts {
    fn of(j: &Job) -> Self {
        let size = |s: Option<u64>| s.map_or(String::new(), |s| s.to_string());
        let shifts = j.compare.ignore_time_shift_hours.iter();
        Self {
            source: j.source.to_string_lossy().into_owned(),
            target: j.target.to_string_lossy().into_owned(),
            uuid: j
                .target_device
                .as_ref()
                .map_or(String::new(), |d| d.fs_uuid.clone()),
            include: j.filter.include.join("\n"),
            exclude: j.filter.exclude.join("\n"),
            size_min: size(j.filter.size_min),
            size_max: size(j.filter.size_max),
            time_shifts: shifts.map(u32::to_string).collect::<Vec<_>>().join(", "),
            version_dir: j.delete.version_dir.to_string_lossy().into_owned(),
            pre: j.hooks.pre.join("\n"),
            post_success: j.hooks.post_success.join("\n"),
            post_error: j.hooks.post_error.join("\n"),
            post: j.hooks.post.join("\n"),
            schedule: ScheduleForm::of(j.automation.schedule.as_ref()),
        }
    }

    /// Writes the fields into the job. Those that were not changed keep their value: it may
    /// contain something that a line of text cannot show.
    fn apply(&self, before: &Self, j: &mut Job, problems: &mut Vec<String>) {
        let lines = |s: &str| -> Vec<String> {
            let l = s.lines().map(|l| l.trim_end_matches('\r'));
            l.filter(|l| !l.trim().is_empty())
                .map(str::to_owned)
                .collect()
        };
        if self.source != before.source {
            j.source = self.source.trim_end_matches('\n').into();
        }
        if self.target != before.target {
            j.target = self.target.trim_end_matches('\n').into();
        }
        if self.uuid != before.uuid {
            let u = self.uuid.trim();
            j.target_device = (!u.is_empty()).then(|| TargetDevice { fs_uuid: u.into() });
        }
        if self.version_dir != before.version_dir {
            j.delete.version_dir = self.version_dir.trim().into();
        }
        for (now, old, list) in [
            (&self.include, &before.include, &mut j.filter.include),
            (&self.exclude, &before.exclude, &mut j.filter.exclude),
            (&self.pre, &before.pre, &mut j.hooks.pre),
            (
                &self.post_success,
                &before.post_success,
                &mut j.hooks.post_success,
            ),
            (
                &self.post_error,
                &before.post_error,
                &mut j.hooks.post_error,
            ),
            (&self.post, &before.post, &mut j.hooks.post),
        ] {
            if now != old {
                *list = lines(now);
            }
        }
        for (name, now, value) in [
            ("smallest", &self.size_min, &mut j.filter.size_min),
            ("largest", &self.size_max, &mut j.filter.size_max),
        ] {
            match now.trim() {
                "" => *value = None,
                t => match t.parse() {
                    Ok(n) => *value = Some(n),
                    Err(_) => problems.push(format!("the {name} size must be a number of bytes")),
                },
            }
        }
        if self.schedule != before.schedule {
            match self.schedule.result() {
                Ok(s) => j.automation.schedule = s,
                Err(e) => problems.push(e),
            }
        }
        // It was only given for the commands at that time.
        if !j.automation.approves(&j.hooks) {
            j.automation.approved_commands = None;
        }
        let parts = self.time_shifts.split([',', ' ']).filter(|p| !p.is_empty());
        match parts.map(str::parse).collect::<Result<Vec<u32>, _>>() {
            Ok(v) => j.compare.ignore_time_shift_hours = v,
            Err(_) => problems.push("ignored time shifts must be hours, e.g. 1, 2".into()),
        }
    }
}

/// What the filter excludes from the source.
struct Preview {
    control: Arc<ScanControl>,
    result: Arc<Mutex<Option<Result<Excluded, String>>>>,
}

struct Excluded {
    included: u64,
    paths: Vec<PathBuf>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.control.cancel.store(true, Ordering::Relaxed);
    }
}

impl Editor {
    pub fn edit(e: &JobEntry, groups: BTreeSet<String>) -> Self {
        Self {
            original: Some((e.path.clone(), e.job.clone())),
            ..Self::with(e.job.clone(), &e.group, &e.key, groups)
        }
    }

    pub fn create(group: &[String], mut groups: BTreeSet<String>) -> Self {
        // It may have been created just now.
        groups.insert(group.join("/"));
        Self::with(Job::new("", "", ""), group, "", groups)
    }

    fn with(job: Job, group: &[String], key: &str, groups: BTreeSet<String>) -> Self {
        let text = Texts::of(&job);
        Self {
            original: None,
            group: group.join("/"),
            key: key.to_owned(),
            groups,
            opened: (job.clone(), text.clone()),
            job,
            text,
            browse_source: FolderDialog::default(),
            browse_target: FolderDialog::default(),
            volumes: Mounts::read().volumes(),
            preview: None,
            error: None,
            conflict: None,
            ask_close: false,
        }
    }

    pub fn file(&self) -> Option<&PathBuf> {
        self.original.as_ref().map(|(f, _)| f)
    }

    pub fn title(&self) -> String {
        let changed = if self.is_changed() { " •" } else { "" };
        match &self.original {
            Some((_, j)) => format!("Edit {}{changed}", visible(&j.name)),
            None => format!("New job{changed}"),
        }
    }

    pub fn is_changed(&self) -> bool {
        (&self.job, &self.text) != (&self.opened.0, &self.opened.1)
    }

    /// Asks before changes are lost.
    pub fn may_close(&mut self) -> bool {
        self.ask_close = self.is_changed();
        !self.ask_close
    }

    /// The job as entered, with everything that is wrong with it.
    fn result(&self) -> (Job, Vec<String>) {
        let mut job = self.job.clone();
        let mut problems = Vec::new();
        self.text.apply(&self.opened.1, &mut job, &mut problems);
        problems.extend(job.validate());
        if let Err(e) = Filter::new(&job.filter) {
            problems.push(e.to_string());
        }
        (job, problems)
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        paths: &Paths,
        has_service: bool,
        requests: &mut Vec<Request>,
    ) {
        if let Some(p) = self.browse_source.take() {
            self.text.source = p.to_string_lossy().into_owned();
        }
        if let Some(p) = self.browse_target.take() {
            self.text.target = p.to_string_lossy().into_owned();
        }
        let (job, problems) = self.result();
        let is_new = self.original.is_none();
        egui::Panel::bottom("editor-buttons").show(ui, |ui| {
            for p in &problems {
                ui.label(colored(ui, Tone::Bad, visible(p)));
            }
            if let Some(e) = &self.error {
                ui.label(colored(ui, Tone::Bad, visible(e)));
            }
            ui.horizontal(|ui| {
                let label = if is_new { "Create" } else { "Save" };
                let can_save = problems.is_empty() && (is_new || self.is_changed());
                if ui.add_enabled(can_save, egui::Button::new(label)).clicked() {
                    self.save(&job, paths, false, requests);
                }
                if ui.button("Close").clicked() && self.may_close() {
                    requests.push(Request::CloseTab);
                }
                if let Some((f, _)) = &self.original {
                    ui.label(colored(ui, Tone::Weak, show(f)));
                }
            });
        });
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                self.form(ui, &job, has_service);
            });
        self.dialogs(ui.ctx(), &job, paths, requests);
    }

    fn save(&mut self, job: &Job, paths: &Paths, force: bool, requests: &mut Vec<Request>) {
        let result = match &self.original {
            Some((file, before)) => {
                match load_job(file) {
                    Ok(now) if now != *before && !force => {
                        self.conflict = Some(Box::new(now));
                        return;
                    }
                    // Moved or deleted meanwhile, or broken.
                    Err(e) if !force => Err(e.to_string()),
                    _ => save_job(file, job).map_err(|e| e.to_string()),
                }
                .map(|()| file.clone())
            }
            None => target_file(paths, &self.group, &self.key)
                .and_then(|f| create_job(&f, job).map(|()| f).map_err(|e| e.to_string())),
        };
        match result {
            Ok(file) => {
                self.original = Some((file, job.clone()));
                self.reset(job.clone());
                requests.push(Request::Refresh);
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn reset(&mut self, job: Job) {
        self.text = Texts::of(&job);
        self.opened = (job.clone(), self.text.clone());
        self.job = job;
        self.error = None;
    }

    fn dialogs(
        &mut self,
        ctx: &egui::Context,
        job: &Job,
        paths: &Paths,
        requests: &mut Vec<Request>,
    ) {
        if let Some(now) = self.conflict.take() {
            let (mut keep, mut load, mut back) = (false, false, false);
            egui::Modal::new(egui::Id::unique("conflict")).show(ctx, |ui| {
                ui.set_width(440.0);
                ui.heading("The job file was changed");
                ui.label("Another program changed the file since you opened it here.");
                ui.horizontal(|ui| {
                    load = ui.button("Load the file, discard my changes").clicked();
                    keep = ui.button("Overwrite the file").clicked();
                    back = ui.button("Back").clicked();
                });
            });
            if keep {
                self.save(job, paths, true, requests);
            } else if load {
                if let Some((_, before)) = &mut self.original {
                    before.clone_from(&now);
                }
                self.reset(*now);
            } else if !back {
                self.conflict = Some(now);
            }
        }
        if self.ask_close {
            let (mut discard, mut back) = (false, false);
            let r = egui::Modal::new(egui::Id::unique("unsaved")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.heading("Discard your changes?");
                ui.label("They have not been saved.");
                ui.horizontal(|ui| {
                    discard = ui.button("Discard").clicked();
                    back = ui.button("Back").clicked();
                });
            });
            if discard {
                requests.push(Request::CloseTab);
            }
            self.ask_close = !(discard || back || r.should_close());
        }
    }

    fn form(&mut self, ui: &mut Ui, result: &Job, has_service: bool) {
        let is_new = self.original.is_none();
        section(ui, "Job", true, |ui| {
            if is_new {
                name_and_group(ui, &mut self.group, &mut self.key, &self.groups);
            }
            grid(ui, "job", |ui| {
                text(ui, "Name", &mut self.job.name, "");
                path(ui, "Source", &mut self.text.source, &self.browse_source);
                path(ui, "Target", &mut self.text.target, &self.browse_target);
                self.device(ui);
                ui.label("");
                ui.checkbox(&mut self.job.enabled, "Enabled");
                ui.end_row();
                lines(ui, "Notes", &mut self.job.notes, 2);
                ui.label("Symbol");
                ui.horizontal(|ui| {
                    let current = match &self.job.icon {
                        Some(i) => icon_text(ui, i, None).size(18.0),
                        None => colored(ui, Tone::Weak, "none"),
                    };
                    ui.menu_button(current, |ui| icon_picker(ui, &mut self.job.icon))
                        .response
                        .on_hover_text("Shown in front of the name in the job list");
                });
                ui.end_row();
            });
            if let Some(f) = &self.job.imported_from {
                ui.label(colored(
                    ui,
                    Tone::Weak,
                    format!("Imported from {}", show(f)),
                ));
            }
        });
        let is_open = !self.opened.0.automation.is_default();
        section(ui, "Automatic start", is_open, |ui| {
            self.automation(ui, result, has_service);
        });
        section(ui, "Filter", true, |ui| self.filter(ui, result));
        self.comparison(ui);
        self.behaviour(ui);
        section(ui, "Commands", !self.job.hooks.is_empty(), |ui| {
            ui.label(
                "One shell command per line. artsync asks before it executes them. \
                 The result is in $ARTSYNC_STATUS.",
            );
            grid(ui, "hooks", |ui| {
                lines(ui, "Before the scan", &mut self.text.pre, 2);
                lines(ui, "After success", &mut self.text.post_success, 2);
                lines(ui, "After an error", &mut self.text.post_error, 2);
                lines(ui, "After every run", &mut self.text.post, 2);
                number(
                    ui,
                    "Time limit",
                    &mut self.job.hooks.timeout_s,
                    " s",
                    "0 = no limit",
                );
            });
        });
    }

    fn automation(&mut self, ui: &mut Ui, result: &Job, has_service: bool) {
        ui.label(
            "The job then runs without asking. If it violates a safety rule, e.g. too many \
             deletions or a missing disk, it is not executed, and you are notified.",
        );
        if !has_service {
            ui.label(colored(
                ui,
                Tone::Warn,
                "This needs the background service, which is not running. \
                 \"artsync-daemon install\" sets it up.",
            ));
        }
        grid(ui, "automation", |ui| {
            self.text.schedule.show(ui);
            choice(
                ui,
                "When the target device is connected",
                &mut self.job.automation.on_connect,
                &[
                    (OnConnect::Nothing, "do nothing"),
                    (OnConnect::Ask, "ask whether to run"),
                    (OnConnect::Run, "run without asking"),
                ],
            );
            if !result.hooks.is_empty() {
                let mut approved = self.job.automation.approves(&result.hooks);
                ui.label("");
                let r = ui.checkbox(
                    &mut approved,
                    "Execute the commands of this job without asking",
                );
                if r.changed() {
                    self.job.automation.approved_commands =
                        approved.then(|| result.hooks.fingerprint());
                }
                r.on_hover_text(
                    "Applies to the commands as they are now. If they are changed, they have \
                     to be approved again.",
                );
                ui.end_row();
                let is_automatic = result.automation.schedule.is_some()
                    || result.automation.on_connect != OnConnect::Nothing;
                if is_automatic && !approved {
                    ui.label("");
                    ui.label(colored(
                        ui,
                        Tone::Warn,
                        "Without this, the job does not start by itself.",
                    ));
                    ui.end_row();
                }
            }
        });
    }

    /// The device that the target must be on.
    fn device(&mut self, ui: &mut Ui) {
        let l = ui.label("Target device");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.text.uuid)
                    .desired_width(300.0)
                    .hint_text("any (UUID of the filesystem)"),
            )
            .labelled_by(l.id)
            .on_hover_text("If given, the job only runs if the target is on this device");
            egui::ComboBox::from_id_salt("volumes")
                .selected_text("connected drives")
                .width(180.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(self.text.uuid.is_empty(), "any device")
                        .clicked()
                    {
                        self.text.uuid.clear();
                    }
                    for (point, fs, id) in &self.volumes {
                        let uuid = id.trim_start_matches("uuid:");
                        let r = ui.selectable_label(
                            self.text.uuid == uuid,
                            format!("{} ({fs})", show(point)),
                        );
                        if r.on_hover_text(uuid).clicked() {
                            self.text.uuid = uuid.to_owned();
                        }
                    }
                });
        });
        ui.end_row();
    }

    fn filter(&mut self, ui: &mut Ui, result: &Job) {
        let f = &mut self.job.filter;
        grid(ui, "filter", |ui| {
            choice(
                ui,
                "Syntax",
                &mut f.syntax,
                &[
                    (FilterSyntax::Glob, "Globs (only ** matches across folders)"),
                    (FilterSyntax::Ffs, "FreeFileSync (* matches across folders)"),
                ],
            );
            lines(ui, "Include", &mut self.text.include, 2);
            lines(ui, "Exclude", &mut self.text.exclude, 6);
            text(
                ui,
                "Smallest size",
                &mut self.text.size_min,
                "bytes, empty = no limit",
            );
            text(
                ui,
                "Largest size",
                &mut self.text.size_max,
                "bytes, empty = no limit",
            );
            check(
                ui,
                "Distinguish upper and lower case",
                &mut f.case_sensitive,
            );
            check(
                ui,
                "Delete excluded entries in the target (otherwise they stay)",
                &mut f.delete_excluded_in_target,
            );
        });
        ui.horizontal(|ui| {
            if ui
                .button("Show what is excluded")
                .on_hover_text("Scans the source with this filter; nothing is changed")
                .clicked()
            {
                self.preview = Some(Preview::start(result, ui.ctx()));
            }
            if self.preview.is_some() && ui.button("Close the list").clicked() {
                self.preview = None;
            }
        });
        if let Some(p) = &self.preview {
            p.show(ui);
        }
    }

    fn comparison(&mut self, ui: &mut Ui) {
        section(ui, "Comparison and deletion", false, |ui| {
            let j = &mut self.job;
            grid(ui, "compare", |ui| {
                choice(
                    ui,
                    "Compare by",
                    &mut j.compare.method,
                    &[
                        (CompareMethod::SizeMtime, "size and time"),
                        (CompareMethod::SizeOnly, "size only"),
                        (CompareMethod::Hash, "contents (reads everything)"),
                    ],
                );
                ui.label("Tolerance for times");
                ui.add(egui::DragValue::new(&mut j.compare.mtime_tolerance_ms).suffix(" ms"));
                ui.end_row();
                text(
                    ui,
                    "Ignored time shifts",
                    &mut self.text.time_shifts,
                    "hours, e.g. 1",
                );
                choice(
                    ui,
                    "Surplus entries in the target",
                    &mut j.delete.mode,
                    &[
                        (DeleteMode::Delete, "delete"),
                        (DeleteMode::Versioned, "move to a version directory"),
                        (DeleteMode::Never, "keep"),
                    ],
                );
                if j.delete.mode == DeleteMode::Versioned {
                    text(
                        ui,
                        "Version directory",
                        &mut self.text.version_dir,
                        "name in the target, or a path",
                    );
                    check(
                        ui,
                        "Also keep versions of overwritten files",
                        &mut j.delete.version_overwritten,
                    );
                    number(
                        ui,
                        "Keep versions for",
                        &mut j.delete.keep_days,
                        " days",
                        "0 = forever",
                    );
                }
                ui.label("Ask if more is deleted than");
                ui.add(
                    egui::DragValue::new(&mut j.safety.max_delete_percent)
                        .range(0..=100)
                        .suffix(" %"),
                );
                ui.end_row();
                check(
                    ui,
                    "Do not run if the source is empty",
                    &mut j.safety.abort_if_source_empty,
                );
            });
        });
    }

    fn behaviour(&mut self, ui: &mut Ui) {
        section(ui, "Metadata", false, |ui| {
            let m = &mut self.job.metadata;
            grid(ui, "metadata", |ui| {
                check(ui, "Times", &mut m.times);
                check(ui, "Permissions", &mut m.mode);
                choice(
                    ui,
                    "Owner",
                    &mut m.owner,
                    &[
                        (OwnerMode::Never, "do not keep"),
                        (OwnerMode::IfPossible, "keep if possible"),
                        (OwnerMode::Always, "always keep (needs root)"),
                    ],
                );
                check(ui, "Extended attributes", &mut m.xattr);
                check(ui, "Access control lists", &mut m.acl);
            });
        });
        section(ui, "Behaviour", false, |ui| {
            let b = &mut self.job.behaviour;
            grid(ui, "behaviour", |ui| {
                choice(
                    ui,
                    "Symbolic links",
                    &mut b.symlinks,
                    &[
                        (SymlinkMode::CopyLink, "copy as links"),
                        (SymlinkMode::Follow, "copy what they point to"),
                        (SymlinkMode::Skip, "skip"),
                    ],
                );
                check(ui, "Keep hard links", &mut b.hardlinks);
                check(ui, "Stay on one filesystem", &mut b.one_filesystem);
                number(
                    ui,
                    "Parallel copies",
                    &mut b.parallel_copies,
                    "",
                    "1 or 2 for hard disks",
                );
                choice(
                    ui,
                    "Write to the device",
                    &mut b.fsync,
                    &[
                        (FsyncMode::EndOfRun, "at the end of the run"),
                        (FsyncMode::PerFile, "after every file"),
                        (FsyncMode::Off, "do not wait"),
                    ],
                );
                choice(
                    ui,
                    "If the target is full",
                    &mut b.on_target_full,
                    &[
                        (OnTargetFull::Pause, "pause"),
                        (OnTargetFull::Abort, "end the run"),
                    ],
                );
                choice(
                    ui,
                    "Slow target",
                    &mut b.slow_target,
                    &[
                        (SlowTarget::Off, "write normally"),
                        (SlowTarget::Auto, "recognize automatically"),
                        (SlowTarget::Bounded, "write in blocks"),
                        (SlowTarget::Smr, "disk with SMR: also wait"),
                    ],
                );
                if b.slow_target != SlowTarget::Off {
                    number(ui, "Block size", &mut b.slow_block_mib, " MiB", "");
                    number(ui, "Wait", &mut b.slow_pause_s, " s", "");
                }
                check(
                    ui,
                    "Verify: read every copy again and compare it",
                    &mut b.verify,
                );
                check(
                    ui,
                    "Fast mode: do not scan the target in every run",
                    &mut b.fast_mode,
                );
                if b.fast_mode {
                    number(
                        ui,
                        "Scan it in every n-th run",
                        &mut b.full_scan_every,
                        "",
                        "",
                    );
                }
                number(ui, "Repeat after errors", &mut b.retry, " times", "");
                number(ui, "Wait before repeating", &mut b.retry_delay_s, " s", "");
                choice(
                    ui,
                    "Logs of successful runs",
                    &mut self.job.logs.keep_successful,
                    &[
                        (None, "as in the global settings"),
                        (Some(true), "keep"),
                        (Some(false), "discard"),
                    ],
                );
            });
        });
    }
}

impl Preview {
    fn start(job: &Job, ctx: &egui::Context) -> Self {
        let control = Arc::new(ScanControl::default());
        let result = Arc::new(Mutex::new(None));
        let (c, r, ctx, job) = (
            Arc::clone(&control),
            Arc::clone(&result),
            ctx.clone(),
            job.clone(),
        );
        std::thread::spawn(move || {
            let excluded = excluded(&job, &c);
            if let Ok(mut r) = r.lock() {
                *r = Some(excluded);
            }
            ctx.request_repaint();
        });
        Self { control, result }
    }

    fn show(&self, ui: &mut Ui) {
        let result = self.result.lock().unwrap_or_else(|e| e.into_inner());
        match &*result {
            None => {
                let n = self.control.entries_seen.load(Ordering::Relaxed);
                ui.label(format!("Scanning the source, {n} entries …"));
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(250));
            }
            Some(Err(e)) => {
                ui.label(colored(ui, Tone::Bad, visible(e)));
            }
            Some(Ok(x)) => {
                ui.label(format!(
                    "{} entries are included, {} files and folders are excluded (with everything in them):",
                    x.included,
                    x.paths.len()
                ));
                let height = ui.text_style_height(&egui::TextStyle::Body);
                egui::ScrollArea::vertical()
                    .id_salt("excluded")
                    .max_height(200.0)
                    .auto_shrink([false, true])
                    .show_rows(ui, height, x.paths.len(), |ui, range| {
                        for p in &x.paths[range] {
                            ui.label(show(p));
                        }
                    });
            }
        }
    }
}

fn excluded(job: &Job, control: &ScanControl) -> Result<Excluded, String> {
    let filter = Filter::new(&job.filter).map_err(|e| e.to_string())?;
    let real = std::fs::canonicalize(&job.source).map_err(|e| format!("source: {e}"))?;
    let opts = ScanOptions {
        one_filesystem: job.behaviour.one_filesystem,
        symlinks: job.behaviour.symlinks,
        threads: ScanThreads::choose(&real, &Mounts::read(), None).option(),
        ..ScanOptions::default()
    };
    let r = scan_with_control(&job.source, &filter, &opts, control).map_err(|e| e.to_string())?;
    let mut paths: Vec<PathBuf> = r
        .excluded
        .into_iter()
        .filter(|e| e.reason != ExcludeReason::Reserved)
        .map(|e| e.rel_path)
        .collect();
    paths.sort();
    Ok(Excluded {
        included: r.stats.entries(),
        paths,
    })
}

fn section(ui: &mut Ui, title: &str, open: bool, add: impl FnOnce(&mut Ui)) {
    egui::CollapsingHeader::new(egui::RichText::new(title).strong())
        .default_open(open)
        .show(ui, add);
}

fn grid(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .min_col_width(190.0)
        .spacing([12.0, 6.0])
        .show(ui, add);
}

fn text(ui: &mut Ui, label: &str, value: &mut String, hint: &str) {
    let l = ui.label(label);
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(hint)
            .desired_width(420.0),
    )
    .labelled_by(l.id);
    ui.end_row();
}

fn lines(ui: &mut Ui, label: &str, value: &mut String, rows: usize) {
    let l = ui.label(label);
    ui.add(
        egui::TextEdit::multiline(value)
            .desired_rows(rows)
            .desired_width(420.0)
            .code_editor(),
    )
    .labelled_by(l.id);
    ui.end_row();
}

fn path(ui: &mut Ui, label: &str, value: &mut String, dialog: &FolderDialog) {
    let l = ui.label(label);
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(value).desired_width(420.0))
            .labelled_by(l.id);
        if ui.button("Browse…").clicked() {
            dialog.open(value.as_ref(), ui.ctx());
        }
    });
    ui.end_row();
}

fn check(ui: &mut Ui, label: &str, value: &mut bool) {
    ui.label("");
    ui.checkbox(value, label);
    ui.end_row();
}

fn number(ui: &mut Ui, label: &str, value: &mut u32, suffix: &str, hint: &str) {
    let l = ui.label(label);
    let r = ui
        .add(egui::DragValue::new(value).suffix(suffix))
        .labelled_by(l.id);
    if !hint.is_empty() {
        r.on_hover_text(hint);
    }
    ui.end_row();
}

fn choice<T: PartialEq + Copy>(ui: &mut Ui, label: &str, value: &mut T, options: &[(T, &str)]) {
    let l = ui.label(label);
    let current = options
        .iter()
        .find(|(v, _)| v == value)
        .map_or("?", |o| o.1);
    egui::ComboBox::from_id_salt(label)
        .selected_text(current)
        .width(260.0)
        .show_ui(ui, |ui| {
            for (v, name) in options {
                ui.selectable_value(value, *v, *name);
            }
        })
        .response
        .labelled_by(l.id);
    ui.end_row();
}
