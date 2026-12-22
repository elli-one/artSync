//! Adds exclude patterns for entries of a plan to the filter of the job.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use artsync_config::{FilterOptions, FilterSyntax, load_job, save_job};
use artsync_core::names::{show, visible};
use artsync_core::{Action, DiffKind, Filter, Kind, Plan, PlanItem, Rule, exclude_pattern};
use eframe::egui::{self, Ui};

use crate::widgets::{self, Tone, colored, count};

/// More patterns than this make the filter slow and hard to understand.
const MOST: usize = 50;

pub struct RuleDialog {
    file: PathBuf,
    /// Paths, and whether they are directories.
    entries: Vec<(PathBuf, bool)>,
    options: FilterOptions,
    /// The last choice; the text can be changed afterwards.
    rule: Rule,
    text: String,
    /// The text for which `matches` was determined.
    checked: Option<String>,
    matches: Result<Vec<usize>, String>,
    error: Option<String>,
}

pub enum Decision {
    Cancelled,
    /// The rules were saved; they match these items of the plan.
    Saved(Vec<usize>),
}

/// Is this a directory on both sides, as far as it exists there?
fn is_dir(i: &PlanItem) -> bool {
    i.kind == Kind::Dir
        && i.makes_way_for.is_none()
        && !matches!(i.diff, DiffKind::TypeMismatch { .. })
}

impl RuleDialog {
    /// For some items, or for a folder that has no item of its own.
    pub fn new(file: &Path, items: &[&PlanItem], folder: Option<&Path>) -> Result<Self, String> {
        // An entry that is replaced has two items.
        let mut entries: BTreeMap<PathBuf, bool> = BTreeMap::new();
        for i in items {
            let dir = entries.entry(i.rel_path.clone()).or_insert(true);
            *dir &= is_dir(i);
        }
        entries.extend(folder.map(|f| (f.to_owned(), true)));
        let job = load_job(file).map_err(|e| e.to_string())?;
        let mut d = Self {
            file: file.to_owned(),
            entries: entries.into_iter().collect(),
            options: job.filter,
            rule: Rule::Entry,
            text: String::new(),
            checked: None,
            matches: Ok(Vec::new()),
            error: None,
        };
        d.text = d.patterns(Rule::Entry).unwrap_or_default();
        Ok(d)
    }

    /// One pattern per line, or `None` if there is none of this kind for all entries.
    fn patterns(&self, rule: Rule) -> Option<String> {
        let mut out: Vec<String> = Vec::new();
        for (path, is_dir) in &self.entries {
            if *is_dir && rule == Rule::Extension {
                return None;
            }
            let path = path.to_string_lossy();
            let p = exclude_pattern(self.options.syntax, &path, *is_dir, rule)?;
            if !out.contains(&p) {
                out.push(p);
            }
            if out.len() > MOST {
                return None;
            }
        }
        Some(out.join("\n"))
    }

    fn lines(&self) -> Vec<String> {
        let lines = self.text.lines().map(str::trim_end);
        let lines = lines.filter(|l| !l.trim().is_empty());
        lines.map(str::to_owned).collect()
    }

    /// Which items the new rules match.
    fn check(&mut self, plan: &Plan) {
        if self.checked.as_ref() == Some(&self.text) {
            return;
        }
        self.checked = Some(self.text.clone());
        let only_new = FilterOptions {
            exclude: self.lines(),
            ..self.options.clone()
        };
        self.matches = Filter::new(&only_new).map_err(|e| e.to_string()).map(|f| {
            let is_match =
                |i: &PlanItem| f.is_excluded(&i.rel_path.to_string_lossy(), i.kind == Kind::Dir);
            let items = plan.items.iter().enumerate();
            items.filter(|(_, i)| is_match(i)).map(|(n, _)| n).collect()
        });
    }

    pub fn show(&mut self, ctx: &egui::Context, plan: &Plan) -> Option<Decision> {
        self.check(plan);
        let mut decision = None;
        let r = egui::Modal::new(egui::Id::unique("rule")).show(ctx, |ui| {
            ui.set_width(560.0);
            decision = self.contents(ui, plan);
        });
        if decision.is_none() && r.should_close() {
            decision = Some(Decision::Cancelled);
        }
        decision
    }

    fn contents(&mut self, ui: &mut Ui, plan: &Plan) -> Option<Decision> {
        ui.heading("Exclude permanently");
        ui.label("Adds rules to the filter of the job. They apply to all runs from now on.");
        ui.add_space(4.0);
        let (only, name) = match self.entries.as_slice() {
            [(p, dir)] => {
                let what = if *dir { "folder" } else { "file" };
                let every = if *dir { "Every folder" } else { "Everything" };
                let name = p.file_name().map_or(String::new(), |n| show(Path::new(n)));
                (
                    format!("Only this {what}: {}", show(p)),
                    format!("{every} named {name}, in any folder"),
                )
            }
            e => (
                format!("Only these {} entries", e.len()),
                "Everything with these names, in any folder".to_owned(),
            ),
        };
        for (rule, label) in [
            (Rule::Entry, only),
            (Rule::Name, name),
            (Rule::Extension, "Everything with this extension".to_owned()),
        ] {
            let patterns = self.patterns(rule);
            if rule == Rule::Extension && patterns.is_none() {
                continue;
            }
            let label = match (&patterns, rule) {
                (Some(p), Rule::Extension) => {
                    format!("{label}: {}", visible(&p.replace('\n', ", ")))
                }
                _ => label,
            };
            let button = egui::RadioButton::new(self.rule == rule, label);
            let r = ui.add_enabled(patterns.is_some(), button);
            if r.on_disabled_hover_text(format!("These are more than {MOST} rules"))
                .clicked()
            {
                self.rule = rule;
                self.text = patterns.unwrap_or_default();
            }
        }
        ui.add_space(4.0);
        let syntax = match self.options.syntax {
            FilterSyntax::Glob => "globs",
            FilterSyntax::Ffs => "FreeFileSync syntax",
        };
        let l = ui.label(format!("Rules ({syntax}, one per line)"));
        egui::ScrollArea::vertical()
            .max_height(140.0)
            .show(ui, |ui| {
                let edit = egui::TextEdit::multiline(&mut self.text).code_editor();
                ui.add(edit.desired_rows(2).desired_width(f32::INFINITY))
                    .labelled_by(l.id);
            });
        // The text may just have been changed.
        self.check(plan);
        match &self.matches {
            Ok(m) => {
                let changes = m.iter().map(|i| &plan.items[*i]);
                let changes =
                    changes.filter(|i| !matches!(i.action, Action::SetDirTimes | Action::Skip(_)));
                let n = count(changes.count(), "change");
                ui.label(format!(
                    "Matches {n} of this plan. Unchanged entries are not counted."
                ));
            }
            Err(e) => {
                ui.label(colored(ui, Tone::Bad, visible(e)));
            }
        }
        if self.options.delete_excluded_in_target {
            ui.label(colored(
                ui,
                Tone::Bad,
                "⚠ This job deletes excluded entries in the target. The next run would delete \
                 the copies of everything that matches.",
            ));
        } else {
            ui.label("What is already in the target stays there and is not updated any more.");
        }
        if let Some(e) = &self.error {
            ui.label(colored(ui, Tone::Bad, visible(e)));
        }
        ui.add_space(6.0);
        let can_save = self.matches.is_ok() && !self.lines().is_empty();
        let clicked = ui.horizontal(|ui| {
            let label = if self.lines().len() == 1 {
                "Add rule"
            } else {
                "Add rules"
            };
            let save = ui.add_enabled(can_save, egui::Button::new(label)).clicked();
            (save, ui.button("Cancel").clicked())
        });
        match clicked.inner {
            (true, _) => match self.save() {
                Ok(()) => {
                    let matches = std::mem::replace(&mut self.matches, Ok(Vec::new()));
                    Some(Decision::Saved(matches.unwrap_or_default()))
                }
                Err(e) => {
                    self.error = Some(e);
                    None
                }
            },
            (_, true) => Some(Decision::Cancelled),
            _ => None,
        }
    }

    /// Only adds to the file as it is now; it may have been changed since the comparison.
    fn save(&mut self) -> Result<(), String> {
        let mut job = load_job(&self.file).map_err(|e| e.to_string())?;
        let is_same = (job.filter.syntax, job.filter.delete_excluded_in_target)
            == (self.options.syntax, self.options.delete_excluded_in_target);
        if !is_same {
            self.options = job.filter;
            self.checked = None;
            self.text = self.patterns(self.rule).unwrap_or_default();
            return Err("The filter of the job was changed meanwhile, please check again.".into());
        }
        for rule in self.lines() {
            if !job.filter.exclude.contains(&rule) {
                job.filter.exclude.push(rule);
            }
        }
        save_job(&self.file, &job).map_err(|e| e.to_string())
    }
}

/// Shown until the job is compared again.
pub fn changed_hint(ui: &mut Ui, is_waiting: bool) {
    let text = if is_waiting {
        "The filter was changed. What the new rules match is left out of this run."
    } else {
        "The filter was changed after this comparison. Compare again to see the result."
    };
    ui.label(widgets::colored(ui, Tone::Warn, text));
}
