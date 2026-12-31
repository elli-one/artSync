//! Takes over jobs from FreeFileSync, after showing what will become of them.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use artsync_config::Paths;
use artsync_core::names::{show, visible};
use artsync_import_ffs::{Import, Level, Outcome, read_dir, save_report, write_report};
use eframe::egui::{self, Ui};

use crate::app::Request;
use crate::appearance::bold;
use crate::layout::{
    Page, button, button_if, empty, field, heading, message, note, primary, row, section,
};
use crate::widgets::{self, FolderDialog, Tone, colored, icon};

type Read = (PathBuf, Result<Import, String>);

#[derive(Default)]
pub struct ImportView {
    folder: String,
    dialog: FolderDialog,
    /// Filled by another thread: the folder may be on a server.
    reading: Option<Arc<Mutex<Option<Read>>>>,
    import: Option<Read>,
    outcomes: Vec<Result<Outcome, String>>,
    overwrite: bool,
    /// The outcomes are what was done, not what would be done.
    done: bool,
    report: Option<Result<PathBuf, String>>,
}

impl ImportView {
    pub fn show(&mut self, ui: &mut Ui, paths: &Paths, requests: &mut Vec<Request>) {
        if let Some(p) = self.dialog.take() {
            self.folder = p.to_string_lossy().into_owned();
            self.read(ui.ctx());
        }
        self.receive(paths);
        section(ui, "Import from FreeFileSync", |ui| {
            note(
                ui,
                "Reads all .ffs_gui and .ffs_batch files in a folder; subfolders become groups. \
                 The files of FreeFileSync are only read.",
            );
            row(ui, "Folder", "", |ui, id| {
                let r = ui.add(field(&mut self.folder)).labelled_by(id);
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.horizontal_wrapped(|ui| {
                    if button(ui, icon::FOLDER, "Browse…").clicked() {
                        self.dialog.open(self.folder.as_ref(), ui.ctx());
                    }
                    let has_folder = !self.folder.trim().is_empty();
                    if button_if(ui, has_folder, icon::COMPARE, "Preview").clicked()
                        || (enter && has_folder)
                    {
                        self.read(ui.ctx());
                    }
                    if self.reading.is_some() {
                        ui.spinner();
                    }
                });
            });
        });
        let mut write = false;
        Page::show(ui, |ui, page| {
            page.rest(ui, 160.0, |ui| {
                heading(ui, "Found jobs");
                write = self.found(ui);
            });
        });
        if write {
            self.write(paths);
            requests.push(Request::Refresh);
        }
    }

    /// Returns whether to import them.
    fn found(&mut self, ui: &mut Ui) -> bool {
        let Some((root, result)) = &self.import else {
            empty(ui, "Choose a folder to see what would be imported.");
            return false;
        };
        let import = match result {
            Ok(i) => i,
            Err(e) => {
                let text = format!("{}: {}", show(root), visible(e));
                message(ui, Tone::Bad, text);
                return false;
            }
        };
        if import.jobs.is_empty() && import.failures.is_empty() {
            empty(ui, "No FreeFileSync jobs were found there.");
            return false;
        }
        let count = |o: Outcome| self.outcomes.iter().filter(|r| **r == Ok(o)).count();
        let (new, differ) = (
            count(Outcome::Created),
            count(Outcome::Kept) + count(Outcome::Overwritten),
        );
        let mut write = false;
        if self.done {
            let text = format!(
                "Done: {new} new, {} overwritten, {} kept.",
                count(Outcome::Overwritten),
                count(Outcome::Kept)
            );
            ui.label(egui::RichText::new(text).font(bold(14.0)));
            ui.horizontal(|ui| match &self.report {
                Some(Ok(p)) => {
                    if button(ui, icon::LOGS, "Open report")
                        .on_hover_text(show(p))
                        .clicked()
                    {
                        widgets::open(p);
                    }
                }
                Some(Err(e)) => {
                    let text = format!("The report could not be saved: {e}");
                    ui.label(colored(ui, Tone::Bad, text));
                }
                None => {}
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                let n = new + if self.overwrite { differ } else { 0 };
                let label = format!("Import {}", widgets::count(n, "job"));
                write = primary(ui, n > 0, Some(icon::IMPORT), &label).clicked();
                if differ > 0 {
                    let text = format!("Replace {differ} existing jobs that differ");
                    ui.checkbox(&mut self.overwrite, text);
                }
            });
        }
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for (file, why) in &import.failures {
                    let text = format!("✖ {}: {}", show(file), visible(&why.to_string()));
                    ui.label(colored(ui, Tone::Bad, text));
                }
                for (j, o) in import.jobs.iter().zip(&self.outcomes) {
                    let (label, tone) = match o {
                        Ok(Outcome::Created) => ("new", Tone::Good),
                        Ok(Outcome::Overwritten) => ("overwrite", Tone::Warn),
                        Ok(Outcome::Unchanged) => ("unchanged", Tone::Weak),
                        Ok(Outcome::Kept) => ("exists, differs", Tone::Warn),
                        Err(_) => ("failed", Tone::Bad),
                    };
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(visible(&j.id())).font(bold(13.5)));
                        ui.label(colored(ui, tone, label));
                        if !j.job.enabled {
                            ui.label(colored(ui, Tone::Warn, "disabled"));
                        }
                    });
                    ui.indent(j.id(), |ui| {
                        ui.label(format!("{} → {}", show(&j.job.source), show(&j.job.target)));
                        if let Err(e) = o {
                            ui.label(colored(ui, Tone::Bad, visible(e)));
                        }
                        for m in &j.messages {
                            let tone = match m.level {
                                Level::Warning => Tone::Warn,
                                Level::Note => Tone::Weak,
                            };
                            ui.label(colored(ui, tone, visible(&m.text)));
                        }
                    });
                }
            });
        write
    }

    fn read(&mut self, ctx: &egui::Context) {
        let slot = Arc::new(Mutex::new(None));
        self.reading = Some(Arc::clone(&slot));
        let (root, ctx) = (PathBuf::from(self.folder.trim()), ctx.clone());
        std::thread::spawn(move || {
            let r = read_dir(&root).map_err(|e| e.to_string());
            if let Ok(mut s) = slot.lock() {
                *s = Some((root, r));
            }
            ctx.request_repaint();
        });
    }

    fn receive(&mut self, paths: &Paths) {
        let Some(slot) = &self.reading else { return };
        let Some(read) = slot.lock().ok().and_then(|mut s| s.take()) else {
            return;
        };
        self.reading = None;
        self.done = false;
        self.overwrite = false;
        self.report = None;
        self.import = Some(read);
        self.outcomes = self.run(paths, true);
    }

    fn run(&self, paths: &Paths, dry_run: bool) -> Vec<Result<Outcome, String>> {
        let Some((_, Ok(import))) = &self.import else {
            return Vec::new();
        };
        let dir = paths.jobs_dir();
        let write = |j: &artsync_import_ffs::ImportedJob| {
            j.write(&dir, self.overwrite, dry_run)
                .map_err(|e| e.to_string())
        };
        import.jobs.iter().map(write).collect()
    }

    fn write(&mut self, paths: &Paths) {
        self.outcomes = self.run(paths, false);
        self.done = true;
        if let Some((root, Ok(import))) = &self.import {
            let mut text = Vec::new();
            let dir = paths.jobs_dir();
            let saved = write_report(&mut text, import, &self.outcomes, root, &dir, false, false)
                .and_then(|()| save_report(&paths.state_dir, &text));
            self.report = Some(saved.map_err(|e| e.to_string()));
        }
    }
}
