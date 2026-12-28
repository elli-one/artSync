//! Colors of the window, of groups, and the symbols of jobs.

use artsync_config::{Color, JobIcon, Palette};
use artsync_core::names::visible;
use eframe::egui::{
    self, Color32, CornerRadius, Response, Role, Sense, Stroke, StrokeKind, Ui, Vec2, Visuals,
    WidgetInfo,
};

use crate::widgets::{Tone, colored};

/// Symbols that can be chosen for a job. All of them are in the fonts of the program.
pub const SYMBOLS: [&str; 48] = [
    "🏠", "💻", "🖥", "📱", "💾", "💿", "📀", "🖴", //
    "🗀", "📁", "📂", "📦", "🗄", "📄", "📝", "📚", //
    "📷", "🎥", "🎬", "🎵", "🎧", "🎮", "🎨", "🎤", //
    "💼", "💰", "📈", "📅", "📧", "🌐", "☁", "🔒", //
    "🔑", "🔧", "⚙", "🔬", "💡", "⚡", "🔥", "⭐", //
    "❤", "🚗", "✈", "🌍", "🌲", "🐧", "🐱", "👪",
];

pub fn rgb(color: Color, dark: bool) -> Color32 {
    let (d, l) = match color {
        Color::Red => (0xF07A72, 0xB42828),
        Color::Orange => (0xF0A058, 0xA85000),
        Color::Yellow => (0xE6CC5C, 0x806400),
        Color::Green => (0x80CC84, 0x1E7432),
        Color::Teal => (0x68CCC4, 0x007070),
        Color::Blue => (0x78B4F5, 0x1C5CB4),
        Color::Purple => (0xBC9CF0, 0x7040B0),
        Color::Pink => (0xF090C0, 0xAC3074),
        Color::Gray => (0xA8A8A8, 0x646464),
    };
    hex(if dark { d } else { l })
}

fn hex(c: u32) -> Color32 {
    let [_, r, g, b] = c.to_be_bytes();
    Color32::from_rgb(r, g, b)
}

/// The background of a row. The text on it has to stay readable.
pub fn row_fill(color: Color, dark: bool) -> Color32 {
    rgb(color, dark).gamma_multiply(if dark { 0.20 } else { 0.16 })
}

fn name(color: Color) -> &'static str {
    match color {
        Color::Red => "red",
        Color::Orange => "orange",
        Color::Yellow => "yellow",
        Color::Green => "green",
        Color::Teal => "teal",
        Color::Blue => "blue",
        Color::Purple => "purple",
        Color::Pink => "pink",
        Color::Gray => "gray",
    }
}

/// One button per color, and one for none. `what` tells several pickers apart.
pub fn color_picker(ui: &mut Ui, what: &str, none: &str, color: &mut Option<Color>) {
    ui.horizontal(|ui| {
        ui.selectable_value(color, None, none);
        ui.spacing_mut().item_spacing.x = 5.0;
        for c in Color::ALL {
            let (rect, r) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
            let label = format!("{what}: {}", name(c));
            let is_chosen = *color == Some(c);
            r.widget_info(|| {
                WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), is_chosen, &label)
            });
            let radius = CornerRadius::same(5);
            let fill = rgb(c, ui.visuals().dark_mode);
            ui.painter().rect_filled(rect.shrink(3.0), radius, fill);
            if is_chosen || r.hovered() || r.has_focus() {
                let width = if is_chosen { 2.0 } else { 1.0 };
                let stroke = Stroke::new(width, ui.visuals().strong_text_color());
                ui.painter()
                    .rect_stroke(rect, radius, stroke, StrokeKind::Inside);
            }
            if r.on_hover_text(name(c)).clicked() {
                *color = Some(c);
            }
        }
    });
}

/// Symbol and color of a job.
pub fn icon_picker(ui: &mut Ui, icon: &mut Option<JobIcon>) {
    let current = icon.as_ref().map(|i| i.symbol.clone());
    let mut choice = None;
    if ui.selectable_label(icon.is_none(), "No symbol").clicked() {
        *icon = None;
    }
    let grid = egui::Grid::new("symbols").spacing([4.0, 4.0]);
    grid.show(ui, |ui| {
        for line in SYMBOLS.chunks(12) {
            for s in line {
                let text = egui::RichText::new(*s).size(19.0);
                let b = egui::Button::selectable(current.as_deref() == Some(*s), text);
                if ui.add(b.min_size(Vec2::splat(32.0))).clicked() {
                    choice = Some((*s).to_owned());
                }
            }
            ui.end_row();
        }
    });
    if let Some(symbol) = choice {
        let color = icon.as_ref().and_then(|i| i.color);
        *icon = Some(JobIcon { symbol, color });
    }
    if let Some(i) = icon {
        color_picker(ui, "Symbol", "color of the row", &mut i.color);
    }
}

/// The symbol in front of the name of a job.
pub fn icon_text(ui: &Ui, icon: &JobIcon, row: Option<Color>) -> egui::RichText {
    let symbol = visible(&icon.symbol);
    match icon.color.or(row) {
        Some(c) => egui::RichText::new(symbol).color(rgb(c, ui.visuals().dark_mode)),
        None => colored(ui, Tone::Info, symbol),
    }
}

pub const PALETTES: [(Palette, &str); 5] = [
    (Palette::Standard, "Standard"),
    (Palette::Slate, "Slate"),
    (Palette::Nord, "Nord"),
    (Palette::Solarized, "Solarized"),
    (Palette::Forest, "Forest"),
];

/// The colors that make up a palette.
struct Scheme {
    /// Behind everything.
    panel: u32,
    /// Behind text fields and bars.
    field: u32,
    button: u32,
    hovered: u32,
    line: u32,
    text: u32,
    accent: u32,
}

fn scheme(p: Palette, dark: bool) -> Option<Scheme> {
    let [panel, field, button, hovered, line, text, accent] = match (p, dark) {
        (Palette::Standard, _) => return None,
        (Palette::Slate, true) => [
            0x1E242E, 0x141820, 0x2C3544, 0x3A465A, 0x3A4454, 0xCED6E2, 0x3A6EC8,
        ],
        (Palette::Slate, false) => [
            0xF2F5F9, 0xFFFFFF, 0xDFE6F0, 0xCCD7E6, 0xC4CEDC, 0x2A3444, 0xA8CAF8,
        ],
        (Palette::Nord, true) => [
            0x2E3440, 0x242933, 0x3B4252, 0x4C566A, 0x4C566A, 0xD8DEE9, 0x4C72A4,
        ],
        (Palette::Nord, false) => [
            0xECEFF4, 0xFAFBFC, 0xDCE1EA, 0xCAD2DF, 0xC2CAD8, 0x2E3440, 0xA6CCDC,
        ],
        (Palette::Solarized, true) => [
            0x002B36, 0x002029, 0x0A3C49, 0x144E5D, 0x1C4C5A, 0xB4C0C0, 0x1E6EA8,
        ],
        (Palette::Solarized, false) => [
            0xFDF6E3, 0xFFFDF5, 0xEEE8D5, 0xE0D8C0, 0xD6CEB6, 0x3C5058, 0xA4D0EE,
        ],
        (Palette::Forest, true) => [
            0x1E2620, 0x151B17, 0x2C382F, 0x3A4A3E, 0x3A483D, 0xD0DAD0, 0x35784A,
        ],
        (Palette::Forest, false) => [
            0xF3F7F2, 0xFFFFFF, 0xDFEADE, 0xCCDECC, 0xC2D2C2, 0x26382A, 0xA6DCB2,
        ],
    };
    Some(Scheme {
        panel,
        field,
        button,
        hovered,
        line,
        text,
        accent,
    })
}

pub fn visuals(p: Palette, dark: bool) -> Visuals {
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    let Some(s) = scheme(p, dark) else { return v };
    let (panel, line, text) = (hex(s.panel), hex(s.line), hex(s.text));
    v.panel_fill = panel;
    v.window_fill = panel;
    v.window_stroke.color = line;
    v.extreme_bg_color = hex(s.field);
    v.text_edit_bg_color = Some(hex(s.field));
    v.faint_bg_color = hex(s.button).gamma_multiply(0.4);
    v.selection.bg_fill = hex(s.accent);
    v.selection.stroke.color = if dark { Color32::WHITE } else { text };
    let w = &mut v.widgets;
    for (state, fill) in [
        (&mut w.noninteractive, s.panel),
        (&mut w.inactive, s.button),
        (&mut w.hovered, s.hovered),
        (&mut w.active, s.hovered),
        (&mut w.open, s.button),
    ] {
        state.bg_fill = hex(fill);
        state.weak_bg_fill = hex(fill);
        state.fg_stroke.color = text;
    }
    w.noninteractive.bg_stroke.color = line;
    for state in [&mut w.hovered, &mut w.active] {
        state.bg_stroke.color = hex(s.accent);
        state.fg_stroke.color = if dark { Color32::WHITE } else { Color32::BLACK };
    }
    v
}

/// A small picture of a palette that can be clicked.
pub fn palette_tile(ui: &mut Ui, p: Palette, name: &str, is_chosen: bool) -> Response {
    let v = visuals(p, ui.visuals().dark_mode);
    let (rect, r) = ui.allocate_exact_size(Vec2::new(88.0, 62.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), is_chosen, name));
    let painter = ui.painter();
    let radius = CornerRadius::same(6);
    painter.rect_filled(rect, radius, v.panel_fill);
    let bar = |y: f32, w: f32, fill: Color32| {
        let at = rect.min + Vec2::new(9.0, y);
        let bar = egui::Rect::from_min_size(at, Vec2::new(w, 6.0));
        painter.rect_filled(bar, CornerRadius::same(3), fill);
    };
    bar(9.0, 70.0, v.widgets.hovered.bg_fill);
    bar(19.0, 44.0, v.selection.bg_fill);
    bar(29.0, 58.0, v.widgets.inactive.bg_fill);
    let font = egui::TextStyle::Small.resolve(ui.style());
    let at = rect.center_bottom() - Vec2::new(0.0, 5.0);
    let color = v.widgets.noninteractive.fg_stroke.color;
    painter.text(at, egui::Align2::CENTER_BOTTOM, name, font, color);
    let stroke = if is_chosen {
        Stroke::new(2.0, ui.visuals().strong_text_color())
    } else if r.hovered() || r.has_focus() {
        Stroke::new(1.0, ui.visuals().strong_text_color())
    } else {
        ui.visuals().widgets.noninteractive.bg_stroke
    };
    painter.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    r
}
