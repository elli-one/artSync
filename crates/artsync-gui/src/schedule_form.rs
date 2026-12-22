//! The fields for a schedule, of a job or of a group.

use std::collections::BTreeSet;

use artsync_config::{Schedule, TimeOfDay, Weekday, When};
use eframe::egui::{self, Ui};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Every {
    #[default]
    Never,
    Day,
    Month,
    Hours,
}

#[derive(Clone, PartialEq)]
pub struct ScheduleForm {
    every: Every,
    times: String,
    /// All of them mean every day.
    weekdays: BTreeSet<Weekday>,
    day: u8,
    time: String,
    hours: u32,
    catch_up: bool,
}

impl Default for ScheduleForm {
    fn default() -> Self {
        Self::of(None)
    }
}

impl ScheduleForm {
    pub fn of(s: Option<&Schedule>) -> Self {
        let mut f = Self {
            every: Every::Never,
            times: "18:00".into(),
            weekdays: Weekday::ALL.into(),
            day: 1,
            time: "18:00".into(),
            hours: 6,
            catch_up: s.is_none_or(|s| s.catch_up),
        };
        match s.map(|s| &s.when) {
            None => {}
            Some(When::Day { at, weekdays }) => {
                f.every = Every::Day;
                let times: Vec<_> = at.iter().map(TimeOfDay::to_string).collect();
                f.times = times.join(", ");
                if !weekdays.is_empty() {
                    f.weekdays = weekdays.iter().copied().collect();
                }
            }
            Some(When::Month { day, at }) => {
                f.every = Every::Month;
                f.day = *day;
                f.time = at.to_string();
            }
            Some(When::Hours { hours }) => {
                f.every = Every::Hours;
                f.hours = *hours;
            }
        }
        f
    }

    pub fn result(&self) -> Result<Option<Schedule>, String> {
        let when = match self.every {
            Every::Never => return Ok(None),
            Every::Day => {
                let times = self.times.split([',', ' ']).filter(|t| !t.is_empty());
                let mut at = times.map(str::parse).collect::<Result<Vec<_>, _>>()?;
                at.sort();
                at.dedup();
                if self.weekdays.is_empty() {
                    return Err("the schedule needs at least one day".into());
                }
                let all = self.weekdays.len() == Weekday::ALL.len();
                let weekdays = self.weekdays.iter().copied().filter(|_| !all).collect();
                When::Day { at, weekdays }
            }
            Every::Month => When::Month {
                day: self.day,
                at: self.time.parse()?,
            },
            Every::Hours => When::Hours { hours: self.hours },
        };
        let s = Schedule {
            when,
            catch_up: self.catch_up,
        };
        match s.validate().into_iter().next() {
            Some(p) => Err(p),
            None => Ok(Some(s)),
        }
    }

    /// Rows for a grid with two columns.
    pub fn show(&mut self, ui: &mut Ui) {
        const NAMES: [(Every, &str); 4] = [
            (Every::Never, "no schedule"),
            (Every::Day, "daily or on certain days"),
            (Every::Month, "every month"),
            (Every::Hours, "every few hours"),
        ];
        let l = ui.label("Schedule");
        let current = NAMES.iter().find(|n| n.0 == self.every);
        egui::ComboBox::from_id_salt("schedule")
            .selected_text(current.map_or("", |n| n.1))
            .width(260.0)
            .show_ui(ui, |ui| {
                for (v, name) in NAMES {
                    ui.selectable_value(&mut self.every, v, name);
                }
            })
            .response
            .labelled_by(l.id);
        ui.end_row();
        let time = |ui: &mut Ui, label: &str, value: &mut String, hint: &str| {
            let l = ui.label(label);
            ui.add(egui::TextEdit::singleline(value).desired_width(200.0))
                .labelled_by(l.id)
                .on_hover_text(hint);
            ui.end_row();
        };
        match self.every {
            Every::Never => return,
            Every::Day => {
                time(
                    ui,
                    "At",
                    &mut self.times,
                    "One or more times, e.g. 02:30, 18:00",
                );
                ui.label("On");
                ui.horizontal(|ui| {
                    for d in Weekday::ALL {
                        let mut on = self.weekdays.contains(&d);
                        if ui.checkbox(&mut on, d.name()).changed() {
                            if on {
                                self.weekdays.insert(d);
                            } else {
                                self.weekdays.remove(&d);
                            }
                        }
                    }
                });
                ui.end_row();
            }
            Every::Month => {
                let l = ui.label("On day");
                ui.add(egui::DragValue::new(&mut self.day).range(1..=31))
                    .labelled_by(l.id)
                    .on_hover_text("In shorter months the last day");
                ui.end_row();
                time(ui, "At", &mut self.time, "e.g. 02:30");
            }
            Every::Hours => {
                let l = ui.label("Every");
                ui.add(
                    egui::DragValue::new(&mut self.hours)
                        .range(1..=8760)
                        .suffix(" h"),
                )
                .labelled_by(l.id);
                ui.end_row();
            }
        }
        ui.label("");
        ui.checkbox(&mut self.catch_up, "Catch up on missed runs")
            .on_hover_text(
                "If the computer was off or asleep at that time, the job runs once, some \
                 minutes after it is on again",
            );
        ui.end_row();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_stay_the_same() {
        let at = |t: &str| t.parse().unwrap();
        for when in [
            When::Day {
                at: vec![at("02:30"), at("18:00")],
                weekdays: vec![Weekday::Mon, Weekday::Sat],
            },
            When::Day {
                at: vec![at("02:30")],
                weekdays: Vec::new(),
            },
            When::Month {
                day: 31,
                at: at("00:00"),
            },
            When::Hours { hours: 7 },
        ] {
            let s = Schedule {
                when,
                catch_up: false,
            };
            assert_eq!(ScheduleForm::of(Some(&s)).result(), Ok(Some(s)));
        }
        assert_eq!(ScheduleForm::default().result(), Ok(None));
        let mut f = ScheduleForm {
            every: Every::Day,
            times: "9:00 25:00".into(),
            ..ScheduleForm::default()
        };
        assert!(f.result().is_err());
        f.times = String::new();
        assert!(f.result().is_err());
    }
}
