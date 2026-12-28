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
    pub const ENABLE: Icon = Icon("✔", Tone::Good);
    pub const DISABLE: Icon = Icon("✖", Tone::Weak);
    pub const COLORS: Icon = Icon("🎨", Tone::Change);
    pub const SYMBOL: Icon = Icon("⭐", Tone::Warn);
    pub const OPEN_ALL: Icon = Icon("⏷", Tone::Weak);
    pub const CLOSE_ALL: Icon = Icon("⏵", Tone::Weak);
    pub const LOGS: Icon = Icon("📄", Tone::Info);

    #[cfg(test)]
    pub const ALL: [Icon; 28] = [
        COMPARE, RUN, STOP, PAUSE, EDIT, NEW, IMPORT, HISTORY, SETTINGS, COPY, MOVE, DELETE,
        SOURCE, TARGET, SCHEDULE, SELECT, LEAVE_OUT, INCLUDE, EXCLUDE, FOLDER, NEW_GROUP, ENABLE,
        DISABLE, COLORS, SYMBOL, OPEN_ALL, CLOSE_ALL, LOGS,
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

/// The narrowest a column becomes so that the others fit.
const MIN_COLUMN: f32 = 40.0;

/// Stretches or shrinks columns so that they fill `total`. If the width of `changed` was set by
/// the user, only those to the right of it make way, as long as that is possible.
fn fit(widths: &[f32], total: f32, changed: Option<usize>) -> Vec<f32> {
    let keep = changed.map_or(0, |i| i + 1);
    let (left, right) = widths.split_at(keep);
    let rest = total - left.iter().sum::<f32>();
    if keep > 0 {
        if right.is_empty() || rest < MIN_COLUMN * right.len() as f32 {
            return fit(widths, total, None);
        }
        return [left, &fit(right, rest, None)].concat();
    }
    // Those that would become too narrow get the minimum, the others share what is left.
    let mut narrow = vec![false; widths.len()];
    loop {
        let sum = |narrow: &[bool]| -> f32 {
            let wide = widths.iter().zip(narrow).filter(|(_, n)| !**n);
            wide.map(|(w, _)| w.max(1.0)).sum()
        };
        let fixed = narrow.iter().filter(|n| **n).count() as f32 * MIN_COLUMN;
        let factor = (total - fixed).max(0.0) / sum(&narrow).max(1.0);
        let new = |i: usize| widths[i].max(1.0) * factor;
        let Some(i) = (0..widths.len()).find(|&i| !narrow[i] && new(i) < MIN_COLUMN) else {
            let width = |i: usize| if narrow[i] { MIN_COLUMN } else { new(i) };
            return (0..widths.len()).map(width).collect();
        };
        narrow[i] = true;
    }
}

/// What is left for the contents of the columns of a table.
fn width_for_columns(ui: &Ui, columns: usize) -> f32 {
    let table = &ui.visuals().table;
    let lines = ui.visuals().table_resize_stroke().width * (columns - 1) as f32;
    ui.available_rect_before_wrap().width()
        - 2.0 * table.outer_stroke.width
        - ui.spacing().scroll.allocated_width()
        - table.cell_margin.sum().x * columns as f32
        - lines
}

fn fitted_id(view: &str) -> egui::Id {
    egui::Id::unique(("fitted columns", view.to_owned()))
}

/// A table that is as wide as the window. The proportions of the columns are kept.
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
    let widths = fit(widths, width_for_columns(ui, widths.len()), None);
    let before: Option<Vec<f32>> = ui.data_mut(|d| {
        let before = d.get_temp(fitted_id(view));
        d.insert_temp(fitted_id(view), widths.clone());
        before
    });
    let mut t = TableBuilder::new(ui)
        .id_salt(view)
        .striped(!state.look.row_frames)
        .auto_shrink(false)
        .sense(egui::Sense::click())
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
    if before.is_some_and(|b| b != widths) {
        // Otherwise, it would keep the widths it had before.
        t.reset();
    }
    for (i, w) in widths.iter().enumerate() {
        t = t.column(
            Column::initial(*w)
                .at_least(30.0)
                .clip(true)
                // There is nothing to the right of the last one that could make way.
                .resizable(i + 1 < widths.len()),
        );
    }
    t
}

/// Takes over the widths of the columns if the user has changed them.
pub fn keep_widths(ui: &Ui, state: &mut UiState, view: &str, widths: &[f32]) {
    let Some(fitted) = ui.data(|d| d.get_temp::<Vec<f32>>(fitted_id(view))) else {
        return;
    };
    let differs = |(a, b): (&f32, &f32)| (a - b).abs() > 0.5;
    if let Some(i) = widths.iter().zip(&fitted).position(differs) {
        let widths = fit(widths, fitted.iter().sum(), Some(i));
        state.columns.insert(view.to_owned(), widths);
        ui.ctx().request_repaint();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_fill_the_table() {
        let fills = |w: &[f32], total: f32| (w.iter().sum::<f32>() - total).abs() < 2.0;
        let fit = |w: &[f32], total, changed| -> Vec<f32> {
            let w = super::fit(w, total, changed);
            w.iter().map(|w| w.round()).collect()
        };
        let w = [100.0, 200.0, 300.0];
        assert_eq!(fit(&w, 1200.0, None), [200.0, 400.0, 600.0]);
        // The first one is not made too narrow.
        assert_eq!(fit(&w, 190.0, None), [40.0, 60.0, 90.0]);
        assert_eq!(fit(&w, 50.0, None), [MIN_COLUMN; 3]);
        // The user has dragged the second one: the first one stays as it is.
        let new = fit(&[100.0, 400.0, 300.0], 600.0, Some(1));
        assert_eq!(new, [100.0, 400.0, 100.0]);
        // Too far.
        let new = fit(&[100.0, 900.0, 300.0], 600.0, Some(1));
        assert!(fills(&new, 600.0));
        assert!(new.iter().all(|w| *w >= MIN_COLUMN));
        let new = fit(&[100.0, 200.0, 500.0], 600.0, Some(2));
        assert!(fills(&new, 600.0));
    }
}
