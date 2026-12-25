//! Small things that several views need.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use artsync_config::{Look, UiState};
use eframe::egui::{
    self, AtomExt, Color32, CornerRadius, FontId, Response, RichText, Role, Sense, Stroke,
    StrokeKind, Ui, Vec2, WidgetInfo,
};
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

/// Symbols for buttons and menus, with their colors.
#[derive(Debug, Clone, Copy)]
pub struct Icon(pub &'static str, pub Tone);

impl Icon {
    pub fn text(self, ui: &Ui) -> RichText {
        colored(ui, self.1, self.0)
    }
}

pub mod icon {
    use super::{Icon, Tone};

    pub const COMPARE: Icon = Icon("🔍", Tone::Change);
    pub const RUN: Icon = Icon("▶", Tone::Good);
    pub const STOP: Icon = Icon("⏹", Tone::Bad);
    pub const PAUSE: Icon = Icon("⏸", Tone::Warn);
    pub const EDIT: Icon = Icon("✏", Tone::Warn);
    pub const NEW: Icon = Icon("➕", Tone::Good);
    pub const IMPORT: Icon = Icon("📥", Tone::Info);
    pub const HISTORY: Icon = Icon("🕓", Tone::Change);
    pub const SETTINGS: Icon = Icon("⚙", Tone::Weak);
    pub const COPY: Icon = Icon("🗐", Tone::Info);
    pub const MOVE: Icon = Icon("➡", Tone::Change);
    pub const DELETE: Icon = Icon("🗑", Tone::Bad);
    pub const SOURCE: Icon = Icon("🗁", Tone::Warn);
    pub const TARGET: Icon = Icon("💾", Tone::Info);
    pub const SCHEDULE: Icon = Icon("📅", Tone::Change);
    pub const SELECT: Icon = Icon("☑", Tone::Info);
    pub const LEAVE_OUT: Icon = Icon("➖", Tone::Warn);
    pub const INCLUDE: Icon = Icon("➕", Tone::Good);
    pub const EXCLUDE: Icon = Icon("🚫", Tone::Bad);
    pub const FOLDER: Icon = Icon("🗀", Tone::Warn);
    pub const NEW_GROUP: Icon = Icon("📁", Tone::Warn);

    #[cfg(test)]
    pub const ALL: [Icon; 21] = [
        COMPARE, RUN, STOP, PAUSE, EDIT, NEW, IMPORT, HISTORY, SETTINGS, COPY, MOVE, DELETE,
        SOURCE, TARGET, SCHEDULE, SELECT, LEAVE_OUT, INCLUDE, EXCLUDE, FOLDER, NEW_GROUP,
    ];
}

/// A button with a symbol. Its name, e.g. for screen readers, is only the text.
pub fn button(ui: &mut Ui, icon: Icon, text: &str) -> Response {
    button_if(ui, true, icon, text)
}

pub fn button_if(ui: &mut Ui, on: bool, icon: Icon, text: &str) -> Response {
    let size = ui.text_style_height(&egui::TextStyle::Button) + 3.0;
    let symbol = colored(ui, icon.1, icon.0).atom_size(Vec2::splat(size));
    let r = ui.add_enabled(on, egui::Button::new((symbol, text)));
    r.widget_info(|| WidgetInfo::labeled(Role::Button, on, text));
    r
}

/// A button of the toolbar: a large symbol above the text.
pub fn tool(ui: &mut Ui, on: bool, icon: Icon, text: &str) -> Response {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let tint = if on {
        color(ui, icon.1)
    } else {
        Color32::PLACEHOLDER
    };
    let symbol = ui
        .painter()
        .layout_no_wrap(icon.0.into(), FontId::proportional(21.0), tint);
    let label = ui
        .painter()
        .layout_no_wrap(text.into(), font, Color32::PLACEHOLDER);
    let size = Vec2::new((label.size().x + 18.0).max(66.0), label.size().y + 36.0);
    ui.add_enabled_ui(on, |ui| {
        let (rect, r) = ui.allocate_exact_size(size, Sense::click());
        r.widget_info(|| WidgetInfo::labeled(Role::Button, on, text));
        let v = ui.style().interact(&r);
        let radius = CornerRadius::same(6);
        ui.painter().rect(
            rect,
            radius,
            v.weak_bg_fill,
            v.bg_stroke,
            StrokeKind::Inside,
        );
        let weak = ui.visuals().weak_text_color();
        let at = |y: f32, w: f32| egui::pos2(rect.center().x - w / 2.0, y);
        let y = rect.top() + 17.0 - symbol.size().y / 2.0;
        let pos = at(y, symbol.size().x);
        ui.painter().galley(pos, symbol, weak);
        let pos = at(rect.bottom() - 5.0 - label.size().y, label.size().x);
        let text_color = if on { v.text_color() } else { weak };
        ui.painter().galley(pos, label, text_color);
        r
    })
    .inner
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

/// Uses the font size for tables from now on. Returns the height of a row.
pub fn table_style(ui: &mut Ui, look: &Look) -> f32 {
    let style = ui.style_mut();
    if let Some(f) = style.text_styles.get_mut(&egui::TextStyle::Body) {
        f.size = look.table_font;
    }
    ui.text_style_height(&egui::TextStyle::Body) + look.row_space
}

/// Draws a frame around a row whose cells are complete.
pub fn row_frame(row: &Response, look: &Look, is_selected: bool) {
    if !look.row_frames {
        return;
    }
    let ctx = &row.ctx;
    let v = &ctx.global_style().visuals;
    let stroke = if is_selected {
        Stroke::new(1.0, v.selection.stroke.color)
    } else if row.hovered() {
        v.widgets.hovered.bg_stroke
    } else {
        v.widgets.noninteractive.bg_stroke
    };
    ctx.layer_painter(row.layer_id)
        .with_clip_rect(row.interact_rect)
        .rect_stroke(
            row.rect.shrink2(Vec2::new(1.0, 1.5)),
            CornerRadius::same(5),
            stroke,
            StrokeKind::Inside,
        );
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
        .striped(!state.look.row_frames)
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
