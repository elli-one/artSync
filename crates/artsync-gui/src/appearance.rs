//! Colors of the window, of groups, and the symbols of jobs.

use artsync_config::{Color, JobIcon, Palette};
use artsync_core::names::visible;
use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Response, Role,
    Sense, Stroke, StrokeKind, Ui, Vec2, Visuals, WidgetInfo,
};

use crate::layout::toggle;
use crate::widgets::{Tone, colored, tone};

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
    ui.horizontal_wrapped(|ui| {
        if toggle(ui, color.is_none(), none).clicked() {
            *color = None;
        }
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
    if toggle(ui, icon.is_none(), "No symbol").clicked() {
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

/// The colors that make up a palette. The pages only use these, so that every theme fits them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Skin {
    /// Behind the cards.
    pub background: Color32,
    /// The cards themselves, menus and dialogs.
    pub panel: Color32,
    /// Text fields, lists and bars, which look lowered.
    pub trough: Color32,
    pub button: Color32,
    pub button_hover: Color32,
    /// Between things on a card.
    pub line: Color32,
    /// Around the cards.
    pub frame: Color32,
    pub text: Color32,
    pub weak: Color32,
    /// Fills what is active or most important.
    pub accent: Color32,
    /// The same for lines and text.
    pub glow: Color32,
}

impl Skin {
    pub fn of(p: Palette, dark: bool) -> Self {
        let c = match (p, dark) {
            // The colors of artRecorder and artQSurround.
            (Palette::Standard, true) => [
                0x1B1A18, 0x302C28, 0x1E1C18, 0x4C4842, 0x5B5650, 0x46413B, 0x5C5B57, 0xF0EEEA,
                0xA8A39B, 0xC98810, 0xFFB840,
            ],
            (Palette::Standard, false) => [
                0xE9E4DB, 0xF8F5EF, 0xFFFFFC, 0xE4DDD0, 0xD8CFBF, 0xD9D1C3, 0xB3A998, 0x2A2621,
                0x645C51, 0xD0901C, 0x875400,
            ],
            (Palette::Slate, true) => [
                0x161A22, 0x222935, 0x12161D, 0x343F51, 0x435168, 0x333D4D, 0x4A576B, 0xDCE3ED,
                0x9CA8BA, 0x4C84E0, 0x84B4FF,
            ],
            (Palette::Slate, false) => [
                0xE4E9F0, 0xF5F7FB, 0xFFFFFF, 0xDDE4EE, 0xCCD7E6, 0xCBD4E0, 0xA3B0C2, 0x222C3B,
                0x566375, 0x5A8CE0, 0x2557A8,
            ],
            (Palette::Nord, true) => [
                0x272C36, 0x343B49, 0x222730, 0x4C566A, 0x5A657C, 0x485164, 0x616E88, 0xECEFF4,
                0xB0BACA, 0x5E81AC, 0x88C0D0,
            ],
            (Palette::Nord, false) => [
                0xDFE4EC, 0xF1F4F8, 0xFFFFFF, 0xD8DEE9, 0xC8D0DE, 0xC6CEDB, 0x9AA6B8, 0x2E3440,
                0x525C70, 0x81A1C1, 0x2F5A88,
            ],
            (Palette::Solarized, true) => [
                0x00212B, 0x073642, 0x001B24, 0x17505F, 0x216273, 0x17495A, 0x3B6975, 0xDCE4DE,
                0x9DB0B0, 0x268BD2, 0x6CC0F2,
            ],
            (Palette::Solarized, false) => [
                0xEEE8D5, 0xFDF6E3, 0xFFFDF6, 0xE9E1CB, 0xDCD3B8, 0xDDD4BC, 0xB5AE98, 0x2F4850,
                0x55676D, 0x4AA3E0, 0x155F96,
            ],
            (Palette::Forest, true) => [
                0x141B16, 0x222C25, 0x111712, 0x35453A, 0x43574A, 0x344338, 0x4E6254, 0xDCE6DC,
                0x9AAD9D, 0x4A9A60, 0x84D89A,
            ],
            (Palette::Forest, false) => [
                0xE3EBE2, 0xF4F8F3, 0xFFFFFF, 0xDAE5D9, 0xC8D8C7, 0xC6D4C5, 0x9BB09B, 0x213024,
                0x506152, 0x58B070, 0x1F6536,
            ],
        };
        let [
            background,
            panel,
            trough,
            button,
            button_hover,
            line,
            frame,
            text,
            weak,
            accent,
            glow,
        ] = c.map(hex);
        Self {
            background,
            panel,
            trough,
            button,
            button_hover,
            line,
            frame,
            text,
            weak,
            accent,
            glow,
        }
    }

    /// Behind selected rows and in progress bars. Text of every tone is readable on it.
    pub fn selection(&self) -> Color32 {
        self.panel.lerp_to_gamma(self.accent, 0.25)
    }

    /// Text on `accent`.
    pub fn on_accent(&self) -> Color32 {
        let dark = Color32::from_rgb(0x14, 0x12, 0x10);
        if contrast(dark, self.accent) >= contrast(Color32::WHITE, self.accent) {
            dark
        } else {
            Color32::WHITE
        }
    }
}

/// How well two colors can be told apart, from 1 to 21, as defined by the WCAG.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let light = |c: Color32| egui::Rgba::from(c).intensity() + 0.05;
    let (a, b) = (light(a), light(b));
    a.max(b) / a.min(b)
}

fn skin_id(dark: bool) -> egui::Id {
    egui::Id::unique(("skin", dark))
}

/// The colors of the page that is being drawn.
pub fn skin(ui: &Ui) -> Skin {
    let dark = ui.visuals().dark_mode;
    ui.data(|d| d.get_temp(skin_id(dark)))
        .unwrap_or_else(|| Skin::of(Palette::Standard, dark))
}

/// Uses a palette for the whole window.
pub fn apply(ctx: &egui::Context, p: Palette) {
    for (theme, dark) in [(egui::Theme::Dark, true), (egui::Theme::Light, false)] {
        let skin = Skin::of(p, dark);
        ctx.data_mut(|d| d.insert_temp(skin_id(dark), skin));
        ctx.set_visuals_of(theme, visuals(&skin, dark));
    }
}

fn visuals(s: &Skin, dark: bool) -> Visuals {
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.panel_fill = s.background;
    v.window_fill = s.panel;
    v.window_stroke = Stroke::new(1.0, s.frame);
    v.extreme_bg_color = s.trough;
    v.text_edit_bg_color = Some(s.trough);
    v.faint_bg_color = s.panel.lerp_to_gamma(s.button, 0.35);
    v.weak_text_color = Some(s.weak);
    v.hyperlink_color = s.glow;
    v.warn_fg_color = tone(Tone::Warn, dark);
    v.error_fg_color = tone(Tone::Bad, dark);
    v.selection.bg_fill = s.selection();
    v.selection.stroke = Stroke::new(1.0, s.text);
    let w = &mut v.widgets;
    for (state, fill, line) in [
        (&mut w.noninteractive, s.panel, s.line),
        (&mut w.inactive, s.trough, s.frame),
        (&mut w.hovered, s.button, s.frame),
        (&mut w.active, s.button, s.accent),
        (&mut w.open, s.trough, s.accent),
    ] {
        state.corner_radius = CornerRadius::same(4);
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0, line);
        state.fg_stroke.color = s.text;
        state.expansion = 0.0;
    }
    v
}

fn family(name: &'static str) -> FontFamily {
    FontFamily::Name(name.into())
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, family("bold"))
}

/// Only for the name of the program.
pub fn serif(size: f32) -> FontId {
    FontId::new(size, family("serif"))
}

/// Fonts and distances, which are the same in all themes.
pub fn prepare(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let proportional = fonts.families.get(&FontFamily::Proportional);
    let mut others = proportional.cloned().unwrap_or_default();
    // The proportional fonts do not have all arrows.
    others.push("Hack".into());
    for (family, name, data) in [
        (
            FontFamily::Proportional,
            "sans",
            &include_bytes!("../assets/NotoSans-Regular.ttf")[..],
        ),
        (
            family("bold"),
            "sans-bold",
            include_bytes!("../assets/NotoSans-Bold.ttf"),
        ),
        (
            family("serif"),
            "serif-bold",
            include_bytes!("../assets/NotoSerif-Bold.ttf"),
        ),
    ] {
        let font = FontData::from_static(data);
        fonts.font_data.insert(name.into(), font.into());
        let all = std::iter::once(name.to_owned()).chain(others.iter().cloned());
        fonts.families.insert(family, all.collect());
    }
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(10.0, 8.0);
        s.spacing.button_padding = egui::vec2(10.0, 4.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.scroll.bar_width = 6.0;
        s.interaction.selectable_labels = false;
        for font in s.text_styles.values_mut() {
            font.size = font.size.max(12.0);
        }
        for style in [egui::TextStyle::Body, egui::TextStyle::Button] {
            s.text_styles.insert(style, FontId::proportional(13.5));
        }
    });
}

/// A small picture of a palette that can be clicked.
pub fn palette_tile(ui: &mut Ui, p: Palette, name: &str, is_chosen: bool) -> Response {
    let (own, s) = (skin(ui), Skin::of(p, ui.visuals().dark_mode));
    let (rect, r) = ui.allocate_exact_size(Vec2::new(68.0, 62.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), is_chosen, name));
    let painter = ui.painter();
    // A tiny window: a card with a heading, a button and an active one.
    painter.rect_filled(rect, 6.0, s.background);
    let card = egui::Rect::from_min_size(rect.min, Vec2::new(rect.width(), 42.0)).shrink(6.0);
    let frame = Stroke::new(1.0, s.frame);
    painter.rect(card, 4.0, s.panel, frame, StrokeKind::Inside);
    let bar = |x: f32, y: f32, w: f32, h: f32, fill: Color32| {
        let bar = egui::Rect::from_min_size(card.min + Vec2::new(x, y), Vec2::new(w, h));
        painter.rect_filled(bar, 2.0, fill);
    };
    bar(7.0, 7.0, 28.0, 3.0, s.text);
    bar(7.0, 15.0, 19.0, 9.0, s.accent);
    bar(30.0, 15.0, 19.0, 9.0, s.button);
    let font = FontId::proportional(12.0);
    let at = rect.center_bottom() - Vec2::new(0.0, 4.0);
    painter.text(at, egui::Align2::CENTER_BOTTOM, name, font, s.text);
    let stroke = if is_chosen {
        Stroke::new(2.0, own.glow)
    } else if r.hovered() || r.has_focus() {
        Stroke::new(1.0, own.text)
    } else {
        Stroke::new(1.0, own.line)
    };
    painter.rect_stroke(rect, 6.0, stroke, StrokeKind::Inside);
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On cards, in selected rows, in lowered fields and on the background of a group.
    #[test]
    fn text_is_readable_in_every_theme() {
        let mut bad = Vec::new();
        for (p, name) in PALETTES {
            for dark in [true, false] {
                let s = Skin::of(p, dark);
                let mut check = |what: String, text: Color32, fill: Color32, least: f32| {
                    let c = contrast(text, fill);
                    if c < least {
                        bad.push(format!("{name}, dark {dark}: {what}: {c:.2}"));
                    }
                };
                let places = [
                    ("card", s.panel, 4.5),
                    ("field", s.trough, 4.5),
                    ("page", s.background, 4.5),
                    ("selected", s.selection(), 3.0),
                ];
                for (place, fill, least) in places {
                    for t in Tone::ALL {
                        check(
                            format!("{t:?} on {place}"),
                            tone_on(&s, t, dark),
                            fill,
                            least,
                        );
                    }
                    check(format!("glow on {place}"), s.glow, fill, least);
                    check(format!("text on {place}"), s.text, fill, 4.5);
                }
                for fill in [s.button, s.button_hover] {
                    check("text on a button".into(), s.text, fill, 4.5);
                }
                check("text on accent".into(), s.on_accent(), s.accent, 4.5);
                for c in Color::ALL {
                    check(format!("group {c:?}"), rgb(c, dark), s.panel, 4.0);
                    let row = s.panel.blend(row_fill(c, dark));
                    check(format!("on a row {c:?}"), s.text, row, 4.5);
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    fn tone_on(s: &Skin, t: Tone, dark: bool) -> Color32 {
        if t == Tone::Weak {
            s.weak
        } else {
            tone(t, dark)
        }
    }
}
