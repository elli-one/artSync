//! Small things that several views need.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use artsync_config::UiState;
use eframe::egui::{self, Color32, RichText, Ui};
use egui_extras::{Column, TableBuilder};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Change,
    Warn,
    Bad,
    Info,
    Weak,
}

pub fn color(ui: &Ui, tone: Tone) -> Color32 {
    let dark = ui.visuals().dark_mode;
    let (d, l) = match tone {
        Tone::Good => ((115, 200, 120), (20, 115, 45)),
        Tone::Change => ((110, 175, 245), (20, 90, 180)),
        Tone::Warn => ((235, 180, 70), (150, 90, 0)),
        Tone::Bad => ((245, 115, 105), (185, 30, 30)),
        Tone::Info => ((120, 200, 205), (0, 110, 120)),
        Tone::Weak => ((150, 150, 150), (105, 105, 105)),
    };
    let (r, g, b) = if dark { d } else { l };
    Color32::from_rgb(r, g, b)
}

pub fn colored(ui: &Ui, tone: Tone, text: impl Into<String>) -> RichText {
    RichText::new(text).color(color(ui, tone))
}

pub fn status_tone(status: &str) -> Tone {
    match status {
        "success" => Tone::Good,
        "warnings" | "running" => Tone::Warn,
        _ => Tone::Bad,
    }
}

pub fn status_icon(status: &str) -> &'static str {
    match status {
        "success" => "✔",
        "warnings" => "⚠",
        "running" => "▶",
        _ => "✖",
    }
}

pub fn when(t: jiff::Timestamp) -> String {
    t.to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

pub fn duration(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{}:{:02} min", s / 60, s % 60),
        _ => format!("{}:{:02} h", s / 3600, s / 60 % 60),
    }
}

/// A table whose column widths are kept.
pub fn table<'a>(
    ui: &'a mut Ui,
    state: &UiState,
    view: &str,
    defaults: &[f32],
) -> TableBuilder<'a> {
    let saved = state
        .columns
        .get(view)
        .filter(|w| w.len() == defaults.len());
    let widths = saved.map_or(defaults, Vec::as_slice);
    let mut t = TableBuilder::new(ui)
        .id_salt(view)
        .striped(true)
        .auto_shrink(false)
        .sense(egui::Sense::click())
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
    for w in widths {
        t = t.column(
            Column::initial(*w)
                .at_least(30.0)
                .clip(true)
                .resizable(true),
        );
    }
    t
}

pub fn keep_widths(state: &mut UiState, view: &str, widths: &[f32]) {
    // Whole numbers: the file is only written if something changed.
    let widths: Vec<f32> = widths.iter().map(|w| w.round()).collect();
    if state.columns.get(view) != Some(&widths) {
        state.columns.insert(view.to_owned(), widths);
    }
}

/// Text in one line that shows everything when the pointer is on it.
pub fn cell(ui: &mut Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    ui.add(egui::Label::new(text).truncate().selectable(false))
}

/// Opens a file or directory with the program that the desktop provides for it.
pub fn open(path: &Path) {
    let child = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut c) = child {
        // Otherwise, it would remain as a zombie.
        std::thread::spawn(move || c.wait());
    }
}

/// A folder dialog in another thread, so that the window stays responsive.
#[derive(Default)]
pub struct FolderDialog {
    result: Arc<Mutex<Option<std::path::PathBuf>>>,
}

impl FolderDialog {
    pub fn open(&self, start: &Path, ctx: &egui::Context) {
        let (result, ctx, start) = (Arc::clone(&self.result), ctx.clone(), start.to_owned());
        std::thread::spawn(move || {
            let mut d = rfd::FileDialog::new();
            if start.is_dir() {
                d = d.set_directory(start);
            }
            if let (Some(p), Ok(mut r)) = (d.pick_folder(), result.lock()) {
                *r = Some(p);
            }
            ctx.request_repaint();
        });
    }

    pub fn take(&self) -> Option<std::path::PathBuf> {
        self.result.lock().ok()?.take()
    }
}

/// "1 job", "2 jobs".
pub fn count(n: usize, what: &str) -> String {
    count_of(n, what, &format!("{what}s"))
}

pub fn count_of(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}
