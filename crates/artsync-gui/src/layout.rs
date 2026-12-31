//! What all pages are made of: cards with headings, buttons, rows of a form, dialogs. The layout
//! is the one of artRecorder and artQSurround.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Label, Layout, Margin, Painter,
    Pos2, Rect, Response, RichText, Role, ScrollArea, Sense, Shape, Stroke, StrokeKind, TextEdit,
    Ui, Vec2, Widget, WidgetInfo, WidgetText, pos2, vec2,
};

use crate::appearance::{bold, skin};
use crate::widgets::{self, FolderDialog, Icon, Tone, color, icon};

/// Between the edge of the window and the cards.
pub const MARGIN: i8 = 16;
/// What the frame of a card costs in each direction.
const EDGE: Vec2 = vec2(37.0, 33.0);

/// An area with a double frame. Takes the whole width.
pub fn card<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> R {
    let s = skin(ui);
    let outer = Frame::new()
        .fill(s.background)
        .stroke(Stroke::new(1.5, s.frame))
        .corner_radius(9)
        .inner_margin(Margin::same(3));
    let inner = Frame::new()
        .fill(s.panel)
        .stroke(Stroke::new(1.0, s.line))
        .corner_radius(6)
        .inner_margin(Margin::symmetric(13, 11));
    let inside = |ui: &mut Ui| {
        ui.set_width(ui.available_width());
        contents(ui)
    };
    outer.show(ui, |ui| inner.show(ui, inside).inner).inner
}

/// A card that is as high as the space that is left.
pub fn filling_card<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> R {
    let height = ui.available_height() - EDGE.y;
    card(ui, |ui| {
        ui.set_min_height(height);
        contents(ui)
    })
}

/// A small heading with a line up to the right edge.
pub fn heading(ui: &mut Ui, text: &str) {
    let s = skin(ui);
    let size = vec2(ui.available_width(), 18.0);
    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
        let text = RichText::new(text.to_uppercase()).size(13.0).color(s.weak);
        ui.add(Label::new(text).truncate());
        let size = vec2(ui.available_width(), 1.0);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let line = Stroke::new(1.0, s.line);
        ui.painter().hline(rect.x_range(), rect.center().y, line);
    });
}

/// A card for one subject.
pub fn section(ui: &mut Ui, title: &str, contents: impl FnOnce(&mut Ui)) {
    card(ui, |ui| {
        heading(ui, title);
        contents(ui);
    });
}

/// Cards next to each other if there is enough space, otherwise below each other in the middle:
/// long lines are hard to read. `contents` is called once for the left and once for the right.
pub fn two_columns(ui: &mut Ui, mut contents: impl FnMut(&mut Ui, usize)) {
    const TWO: f32 = 1000.0;
    const ONE: f32 = 800.0;
    let mut rect = ui.available_rect_before_wrap();
    if rect.width() >= TWO {
        // The columns are justified, which would stretch the lines of the texts.
        let mut column = |ui: &mut Ui, side| {
            let layout = egui::Layout::top_down(egui::Align::Min);
            ui.with_layout(layout, |ui| contents(ui, side));
        };
        ui.columns_const(|[left, right]| {
            column(left, 0);
            column(right, 1);
        });
        return;
    }
    let width = rect.width().min(ONE);
    rect.min.x += ((rect.width() - width) / 2.0).round();
    rect.max.x = rect.min.x + width;
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        contents(ui, 0);
        contents(ui, 1);
    });
}

/// A page that can be scrolled. The bar is next to the cards, not on them.
pub fn scroll(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    let mut rect = ui.available_rect_before_wrap();
    let width = rect.width();
    rect.max.x += f32::from(MARGIN) - 3.0;
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.set_max_width(width);
            contents(ui);
        });
    });
}

/// A page whose last card takes what is left. It can be scrolled if the window is too low.
pub struct Page {
    height: f32,
    top: f32,
}

impl Page {
    pub fn show(ui: &mut Ui, contents: impl FnOnce(&mut Ui, &Self)) {
        let height = ui.available_height();
        scroll(ui, |ui| {
            let top = ui.cursor().top();
            contents(ui, &Self { height, top });
        });
    }

    /// The last card; `least` is the height of its contents that it keeps in any case.
    pub fn rest(&self, ui: &mut Ui, least: f32, contents: impl FnOnce(&mut Ui)) {
        let left = self.height - (ui.cursor().top() - self.top) - 1.0;
        let size = vec2(ui.available_width(), left.max(least + EDGE.y).floor());
        ui.allocate_ui_with_layout(size, Layout::top_down(Align::LEFT), |ui| {
            filling_card(ui, contents);
        });
    }
}

/// Weak text in the middle of a card without contents.
pub fn empty(ui: &mut Ui, text: &str) {
    let size = ui.available_size().max(vec2(0.0, 40.0));
    ui.allocate_ui_with_layout(
        size,
        Layout::centered_and_justified(egui::Direction::TopDown),
        |ui| ui.label(RichText::new(text).color(skin(ui).weak)),
    );
}

pub fn note(ui: &mut Ui, text: &str) {
    let text = RichText::new(text).size(13.0).color(skin(ui).weak);
    ui.add(Label::new(text).wrap());
}

/// A message in a color that shows what it means.
pub fn message(ui: &mut Ui, tone: Tone, text: impl Into<String>) {
    ui.add(Label::new(widgets::colored(ui, tone, text)).wrap());
}

/// The painted button of the program.
struct Push<'a> {
    icon: Option<Icon>,
    text: &'a str,
    /// The most important one of a page or dialog.
    primary: bool,
}

const ICON_SIZE: f32 = 15.0;

impl Push<'_> {
    fn width(&self, ui: &Ui) -> f32 {
        let font = egui::TextStyle::Button.resolve(ui.style());
        let galley = ui
            .painter()
            .layout_no_wrap(self.text.into(), font, Color32::WHITE);
        galley.size().x.ceil() + if self.icon.is_some() { 48.0 } else { 28.0 }
    }
}

impl Widget for Push<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let s = skin(ui);
        let size = vec2(self.width(ui), ui.spacing().interact_size.y + 2.0);
        let (rect, r) = ui.allocate_exact_size(size, Sense::click());
        let on = ui.is_enabled();
        r.widget_info(|| WidgetInfo::labeled(Role::Button, on, self.text));
        let is_lit = r.hovered() || r.has_focus();
        let (mut fill, text_color) = match (self.primary && on, is_lit) {
            (true, false) => (s.accent, s.on_accent()),
            (true, true) => (s.accent.lerp_to_gamma(s.glow, 0.25), s.on_accent()),
            (false, true) => (s.button_hover, s.text),
            (false, false) => (s.button, s.text),
        };
        if r.is_pointer_button_down_on() {
            fill = fill.lerp_to_gamma(Color32::BLACK, 0.15);
        }
        let is_dark = ui.visuals().dark_mode;
        let paint = ui.painter();
        let radius = CornerRadius::same(4);
        let shadow = Color32::from_black_alpha(if is_dark { 90 } else { 36 });
        paint.rect_filled(rect.translate(vec2(0.0, 1.5)), radius, shadow);
        paint.rect_filled(rect, radius, fill);
        // Lighter above than below, as if lit from the top.
        let lower = Rect::from_min_max(pos2(rect.left(), rect.center().y), rect.max);
        let bottom = CornerRadius {
            nw: 0,
            ne: 0,
            ..radius
        };
        paint.rect_filled(lower, bottom, Color32::from_black_alpha(12));
        let edge = match (r.has_focus(), is_dark) {
            (true, _) => s.glow,
            (false, true) => Color32::from_white_alpha(18),
            (false, false) => s.line,
        };
        paint.rect_stroke(rect, radius, Stroke::new(1.0, edge), StrokeKind::Inside);
        let mut left = rect.left() + 14.0;
        if let Some(icon) = self.icon {
            let tint = if self.primary && on {
                text_color
            } else {
                color(ui, icon.1)
            };
            let at = pos2(rect.left() + 20.0, rect.center().y);
            let font = FontId::proportional(ICON_SIZE);
            paint.text(at, Align2::CENTER_CENTER, icon.0, font, tint);
            left += 20.0;
        }
        let font = egui::TextStyle::Button.resolve(ui.style());
        let at = pos2(left, rect.center().y);
        paint.text(at, Align2::LEFT_CENTER, self.text, font, text_color);
        r.on_hover_cursor(egui::CursorIcon::PointingHand)
    }
}

/// A button with a symbol. Its name, e.g. for screen readers, is only the text.
pub fn button(ui: &mut Ui, icon: Icon, text: &str) -> Response {
    button_if(ui, true, icon, text)
}

pub fn button_if(ui: &mut Ui, on: bool, icon: Icon, text: &str) -> Response {
    let push = Push {
        icon: Some(icon),
        text,
        primary: false,
    };
    ui.add_enabled(on, push)
}

/// A button with only text.
pub fn push(ui: &mut Ui, text: &str) -> Response {
    push_if(ui, true, text)
}

pub fn push_if(ui: &mut Ui, on: bool, text: &str) -> Response {
    let push = Push {
        icon: None,
        text,
        primary: false,
    };
    ui.add_enabled(on, push)
}

/// What the page or dialog is there for. Only one of them is shown at a time.
pub fn primary(ui: &mut Ui, on: bool, icon: Option<Icon>, text: &str) -> Response {
    let push = Push {
        icon,
        text,
        primary: true,
    };
    ui.add_enabled(on, push)
}

/// A button that stays pressed; the frame shows whether it is.
pub fn toggle(ui: &mut Ui, is_on: bool, text: impl Into<WidgetText>) -> Response {
    let line = Stroke::new(1.5, skin(ui).accent);
    pressed(ui, is_on, line, text)
}

/// The same for several that are usually all on.
pub fn filter(ui: &mut Ui, is_on: bool, text: impl Into<WidgetText>) -> Response {
    let line = Stroke::new(1.0, skin(ui).frame);
    pressed(ui, is_on, line, text)
}

fn pressed(ui: &mut Ui, is_on: bool, line: Stroke, text: impl Into<WidgetText>) -> Response {
    let s = skin(ui);
    let text: WidgetText = text.into();
    let name = text.text().to_owned();
    let (fill, line) = if is_on {
        (s.button, line)
    } else {
        (s.trough, Stroke::new(1.0, s.line))
    };
    let r = ui.add(egui::Button::new(text).fill(fill).stroke(line));
    r.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), is_on, &name));
    r
}

pub fn toggle_value<T: PartialEq>(ui: &mut Ui, value: &mut T, to: T, text: &str) -> Response {
    let r = toggle(ui, *value == to, text);
    if r.clicked() {
        *value = to;
    }
    r
}

/// The pages that are always there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Jobs,
    History,
    Import,
    Settings,
}

impl Nav {
    pub const ALL: [Self; 4] = [Self::Jobs, Self::History, Self::Import, Self::Settings];

    pub fn name(self) -> &'static str {
        match self {
            Self::Jobs => "Jobs",
            Self::History => "History",
            Self::Import => "Import",
            Self::Settings => "Settings",
        }
    }

    fn paint(self, paint: &Painter, center: Pos2, size: f32, color: Color32) {
        let at = |x: f32, y: f32| center + vec2(x, y) * size;
        let stroke = Stroke::new(size * 0.1, color);
        match self {
            Self::Jobs => {
                for y in [-0.34, 0.0, 0.34] {
                    paint.circle_filled(at(-0.4, y), size * 0.08, color);
                    paint.line_segment([at(-0.18, y), at(0.46, y)], stroke);
                }
            }
            Self::History => {
                paint.circle_stroke(center, size * 0.44, stroke);
                let hands = [at(0.0, -0.26), at(0.0, 0.02), at(0.2, 0.14)];
                paint.add(Shape::line(hands.to_vec(), stroke));
            }
            Self::Import => {
                let tray = [(-0.46, 0.1), (-0.46, 0.44), (0.46, 0.44), (0.46, 0.1)];
                paint.add(Shape::line(tray.map(|(x, y)| at(x, y)).to_vec(), stroke));
                paint.line_segment([at(0.0, -0.48), at(0.0, 0.14)], stroke);
                let head = [at(-0.2, -0.04), at(0.0, 0.18), at(0.2, -0.04)];
                paint.add(Shape::line(head.to_vec(), stroke));
            }
            Self::Settings => {
                paint.circle_stroke(center, size * 0.3, stroke);
                paint.circle_stroke(center, size * 0.11, stroke);
                for i in 0..8 {
                    let direction = Vec2::angled(std::f32::consts::TAU * i as f32 / 8.0);
                    let tooth = [
                        center + direction * size * 0.32,
                        center + direction * size * 0.46,
                    ];
                    paint.line_segment(tooth, Stroke::new(size * 0.14, color));
                }
            }
        }
    }
}

/// An entry of the navigation, underlined if it is selected. In a low window, the symbol is
/// next to the text.
pub fn nav(ui: &mut Ui, page: Nav, is_selected: bool, size: Vec2) -> Response {
    let s = skin(ui);
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Tab, ui.is_enabled(), is_selected, page.name()));
    let color = if is_selected {
        s.glow
    } else if r.hovered() || r.has_focus() {
        s.text
    } else {
        s.weak
    };
    let paint = ui.painter();
    let font = FontId::proportional(13.5);
    if size.y >= 50.0 {
        page.paint(paint, rect.center_top() + vec2(0.0, 14.0), 17.0, color);
        let at = rect.center_top() + vec2(0.0, 38.0);
        paint.text(at, Align2::CENTER_CENTER, page.name(), font, color);
    } else {
        let at = pos2(rect.center().x, rect.center().y - 1.0);
        paint.text(at, Align2::CENTER_CENTER, page.name(), font, color);
    }
    underline(paint, rect, is_selected, &s);
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn underline(paint: &Painter, rect: Rect, is_selected: bool, s: &crate::appearance::Skin) {
    let line = if is_selected {
        Stroke::new(3.0, s.glow)
    } else {
        Stroke::new(1.0, s.frame)
    };
    paint.hline(rect.x_range(), rect.bottom() - 1.0, line);
}

/// An open job. Returns the entry and the button that closes it.
pub fn job_tab(
    ui: &mut Ui,
    icon: Icon,
    title: RichText,
    is_selected: bool,
) -> (Response, Response) {
    let s = skin(ui);
    let name = title.text().to_owned();
    let font = FontId::proportional(13.5);
    let tint = if is_selected { s.glow } else { s.weak };
    let text = WidgetText::from(title.font(font.clone()));
    // Long names must not push the others out of the window.
    let most = (ui.max_rect().width() - 60.0).clamp(60.0, 260.0);
    let text = text.into_galley(ui, Some(egui::TextWrapMode::Truncate), most, font);
    let size = vec2(text.size().x + 60.0, 30.0);
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Tab, ui.is_enabled(), is_selected, &name));
    let color = if !is_selected && (r.hovered() || r.has_focus()) {
        s.text
    } else {
        tint
    };
    let at = pos2(rect.left() + 14.0, rect.center().y - 1.0);
    let symbol = FontId::proportional(13.0);
    let symbol_color = widgets::color(ui, icon.1);
    let paint = ui.painter();
    paint.text(at, Align2::CENTER_CENTER, icon.0, symbol, symbol_color);
    let at = pos2(
        rect.left() + 28.0,
        rect.center().y - 1.0 - text.size().y / 2.0,
    );
    paint.galley(at, text, color);
    underline(paint, rect, is_selected, &s);
    let place = Rect::from_center_size(
        pos2(rect.right() - 14.0, rect.center().y - 1.0),
        Vec2::splat(20.0),
    );
    let close = ui.interact(place, r.id.with("close"), Sense::click());
    close.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Close {name}")));
    if close.hovered() || close.has_focus() {
        ui.painter().rect_filled(place, 4.0, s.button_hover);
    }
    let cross = Stroke::new(1.3, if close.hovered() { s.text } else { s.weak });
    let c = place.center();
    for d in [vec2(3.5, 3.5), vec2(3.5, -3.5)] {
        ui.painter().line_segment([c - d, c + d], cross);
    }
    let close = close.on_hover_text(format!("Close {name}"));
    (r.on_hover_cursor(egui::CursorIcon::PointingHand), close)
}

/// Two disks and an arrow from one to the other, as in the symbol of the program.
pub fn logo(ui: &mut Ui, size: f32) {
    let s = skin(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let paint = ui.painter();
    let at = |x: f32, y: f32| rect.min + vec2(x, y) * size;
    for y in [0.24, 0.8] {
        let disk = Rect::from_center_size(at(0.5, y), vec2(0.92, 0.28) * size);
        paint.rect_filled(disk, size * 0.07, s.text);
        paint.circle_filled(at(0.84, y), size * 0.05, s.glow);
    }
    let outline = Stroke::new(size * 0.2, s.background);
    let arrow = Stroke::new(size * 0.1, s.accent);
    let (from, to) = (at(0.36, 0.28), at(0.36, 0.72));
    let head = vec![at(0.2, 0.56), at(0.36, 0.74), at(0.52, 0.56)];
    paint.line_segment([from, to], outline);
    paint.add(Shape::line(head.clone(), outline));
    paint.line_segment([from, to], arrow);
    paint.add(Shape::line(head, arrow));
}

/// A thin bar; what it means is in the text next to it.
pub fn progress(ui: &mut Ui, part: f32) {
    let s = skin(ui);
    let size = vec2(ui.available_width(), 6.0);
    let (rect, r) = ui.allocate_exact_size(size, Sense::hover());
    r.widget_info(|| WidgetInfo {
        value: Some(f64::from(part)),
        ..WidgetInfo::labeled(Role::ProgressIndicator, true, "Progress")
    });
    ui.painter().rect_filled(rect, 3.0, s.trough);
    let done = vec2(rect.width() * part.clamp(0.0, 1.0), rect.height());
    let done = Rect::from_min_size(rect.min, done);
    ui.painter().rect_filled(done, 3.0, s.glow);
}

/// Width of the names of a form.
const NAMES: f32 = 190.0;

/// A row of a form: the name on the left with an explanation below it, and what belongs to it on
/// the right. In a narrow window, both are below each other. The ID is the one of the name.
pub fn row<R>(
    ui: &mut Ui,
    name: &str,
    hint: &str,
    contents: impl FnOnce(&mut Ui, egui::Id) -> R,
) -> R {
    let width = ui.available_width();
    if width < 420.0 {
        return ui
            .vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                let id = caption(ui, name, hint);
                let r = contents(ui, id);
                ui.add_space(4.0);
                r
            })
            .inner;
    }
    let names = NAMES.min(width * 0.36);
    ui.horizontal_top(|ui| {
        let id = ui.vertical(|ui| {
            ui.set_width(names);
            // In line with the first line on the right.
            let line = ui.text_style_height(&egui::TextStyle::Body);
            ui.add_space(((ui.spacing().interact_size.y - line) / 2.0).max(0.0));
            caption(ui, name, hint)
        });
        let right = ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            contents(ui, id.inner)
        });
        right.inner
    })
    .inner
}

fn caption(ui: &mut Ui, name: &str, hint: &str) -> egui::Id {
    ui.spacing_mut().item_spacing.y = 1.0;
    let s = skin(ui);
    // The names are read, the explanations only when needed.
    let color = if hint.is_empty() {
        s.weak
    } else {
        s.weak.lerp_to_gamma(s.text, 0.5)
    };
    let r = ui.add(Label::new(RichText::new(name).color(color)).wrap());
    if !hint.is_empty() {
        let hint = RichText::new(hint).size(12.0).color(s.weak);
        ui.add(Label::new(hint).wrap());
    }
    r.id
}

/// A row without a name.
pub fn unnamed<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> R {
    if ui.available_width() < 420.0 {
        return contents(ui);
    }
    row(ui, "", "", |ui, _| contents(ui))
}

/// A text field in one line, as wide as the space.
pub fn field(text: &mut String) -> TextEdit<'_> {
    TextEdit::singleline(text)
        .margin(Margin::symmetric(10, 5))
        .desired_width(f32::INFINITY)
}

pub fn text(ui: &mut Ui, name: &str, value: &mut String, hint: &str) -> Response {
    row(ui, name, "", |ui, id| {
        ui.add(field(value).hint_text(hint)).labelled_by(id)
    })
}

pub fn lines(ui: &mut Ui, name: &str, value: &mut String, rows: usize) {
    row(ui, name, "", |ui, id| {
        let edit = TextEdit::multiline(value).code_editor().desired_rows(rows);
        let edit = edit.margin(Margin::symmetric(10, 5));
        ui.add(edit.desired_width(f32::INFINITY)).labelled_by(id);
    });
}

/// A text field with a button that opens a dialog for folders.
pub fn path(ui: &mut Ui, name: &str, value: &mut String, dialog: &FolderDialog) {
    row(ui, name, "", |ui, id| {
        ui.horizontal(|ui| {
            let browse = Push {
                icon: Some(icon::FOLDER),
                text: "Browse…",
                primary: false,
            };
            let width = field_width(ui, browse.width(ui));
            let edit = field(value).desired_width(width);
            ui.add(edit).labelled_by(id);
            if ui.add(browse).clicked() {
                dialog.open(value.as_ref(), ui.ctx());
            }
        });
    });
}

/// What is left for a text field if something of this width follows.
pub fn field_width(ui: &Ui, next: f32) -> f32 {
    // The width of a text field is the one without its margins.
    (ui.available_width() - next - ui.spacing().item_spacing.x - 22.0).max(40.0)
}

pub fn check(ui: &mut Ui, label: &str, value: &mut bool) -> Response {
    unnamed(ui, |ui| ui.checkbox(value, label))
}

pub fn number(ui: &mut Ui, name: &str, value: &mut u32, suffix: &str, hint: &str) {
    row(ui, name, "", |ui, id| {
        let drag = egui::DragValue::new(value).suffix(suffix);
        let r = ui.add(drag).labelled_by(id);
        if !hint.is_empty() {
            r.on_hover_text(hint);
        }
    });
}

pub fn choice<T: PartialEq + Copy>(
    ui: &mut Ui,
    name: &str,
    hint: &str,
    value: &mut T,
    options: &[(T, &str)],
) {
    let current = options.iter().find(|(v, _)| v == value);
    row(ui, name, hint, |ui, id| {
        let list = list(ui, name, current.map_or("?", |o| o.1), 300.0);
        list.show_ui(ui, |ui| {
            for (v, text) in options {
                ui.selectable_value(value, *v, *text);
            }
        })
        .response
        .labelled_by(id);
    });
}

/// A list to choose from that is not wider than the space.
pub fn list(
    ui: &Ui,
    id: &str,
    current: impl Into<WidgetText>,
    width: f32,
) -> egui::ComboBox<'static> {
    egui::ComboBox::from_id_salt(id)
        .selected_text(current)
        .width(width.min(ui.available_width()))
        .truncate()
}

/// A dialog in front of the page. It can be scrolled if the window is too low.
pub fn dialog<R>(
    ctx: &egui::Context,
    id: &str,
    width: f32,
    contents: impl FnOnce(&mut Ui) -> R,
) -> egui::ModalResponse<R> {
    let window = ctx.content_rect().size();
    let frame = Frame::popup(&ctx.global_style()).inner_margin(Margin::symmetric(18, 16));
    let modal = egui::Modal::new(egui::Id::unique(id.to_owned())).frame(frame);
    modal.show(ctx, |ui| {
        ui.set_width(width.min(window.x - 60.0));
        let most = (window.y - 60.0).max(80.0);
        ScrollArea::vertical()
            .max_height(most)
            // Otherwise it would stay as low as it was before something was added.
            .min_scrolled_height(most)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                contents(ui)
            })
            .inner
    })
}

/// The first line of a dialog.
pub fn title(ui: &mut Ui, text: impl Into<String>) {
    let text = RichText::new(text).font(bold(16.0));
    ui.add(Label::new(text.color(skin(ui).text)).wrap());
}

/// The last line of a dialog, with a button for what it does and one that closes it.
pub fn decision(ui: &mut Ui, on: bool, text: &str, back: &str) -> (bool, bool) {
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        let done = primary(ui, on, None, text).clicked();
        (done, push(ui, back).clicked())
    })
    .inner
}
