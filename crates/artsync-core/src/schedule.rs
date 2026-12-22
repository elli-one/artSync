//! When a schedule is due (see `doc/spec/05-ausfuehrung-und-sicherheit.md`).

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use artsync_config::{Schedule, TimeOfDay, Weekday, When};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan, ZonedDateTime};
use serde::{Deserialize, Serialize};

/// A missed run does not start right after the login or the end of standby.
pub const CATCH_UP_DELAY: SignedDuration = SignedDuration::from_mins(3);

/// The computer may wake up just for a run, or a little late.
const ON_TIME: SignedDuration = SignedDuration::from_mins(2);

/// The first time after `after`.
pub fn next_after(s: &Schedule, after: &ZonedDateTime) -> Option<ZonedDateTime> {
    let tz = after.time_zone();
    let at = |d: Date, t: &TimeOfDay| {
        let civil = d.at(t.hour() as i8, t.minute() as i8, 0, 0);
        // A time that is skipped when the clocks change becomes the one after it.
        let z = tz.to_ambiguous_zoned_datetime(civil).compatible().ok()?;
        (z > *after).then_some(z)
    };
    match &s.when {
        When::Day {
            at: times,
            weekdays,
        } => (0..=8).find_map(|n| {
            let d = after.date().checked_add(n.days()).ok()?;
            let day = Weekday::ALL[d.weekday().to_monday_zero_offset() as usize];
            let is_due = weekdays.is_empty() || weekdays.contains(&day);
            let times = times.iter().filter(|_| is_due);
            times.filter_map(|t| at(d, t)).min()
        }),
        When::Month { day, at: time } => {
            let first = after.date().first_of_month();
            (0..=2).find_map(|n| {
                let month = first.checked_add(n.months()).ok()?;
                let last = month.days_in_month();
                let day = i8::try_from(*day).unwrap_or(last).clamp(1, last);
                at(Date::new(month.year(), month.month(), day).ok()?, time)
            })
        }
        When::Hours { hours } => {
            let wait = SignedDuration::from_hours(i64::from((*hours).max(1)));
            after.checked_add(wait).ok()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    No,
    Now,
    /// Was missed and is to be caught up later.
    Later,
    /// Was missed and is not caught up.
    Dropped,
}

/// Is a schedule due, of which everything up to `handled` was dealt with? `awake` is when the
/// service was started or the computer woke up.
pub fn due(
    s: &Schedule,
    handled: Timestamp,
    now: Timestamp,
    awake: Timestamp,
    tz: &TimeZone,
) -> Due {
    // Nobody needs to know how often something was missed in years.
    let earliest = now - SignedDuration::from_hours(24 * 400);
    let mut last = None;
    let mut t = handled.max(earliest).to_zoned_datetime(tz.clone());
    while let Some(n) = next_after(s, &t).filter(|n| n.timestamp() <= now) {
        last = Some(n.timestamp());
        t = n;
    }
    match last {
        None => Due::No,
        Some(t) if t + ON_TIME >= awake => Due::Now,
        Some(_) if !s.catch_up => Due::Dropped,
        Some(_) if now.duration_since(awake) < CATCH_UP_DELAY => Due::Later,
        Some(_) => Due::Now,
    }
}

/// What the service remembers about the schedules, by path of the job file or group.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Handled(BTreeMap<String, Entry>);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    schedule: Schedule,
    handled: Timestamp,
}

impl Handled {
    pub fn load(file: &Path) -> Self {
        // Without the file, everything counts as new.
        let text = std::fs::read_to_string(file).ok();
        text.and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, file: &Path) -> io::Result<()> {
        if let Some(d) = file.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(tmp, file)
    }

    /// Forgets schedules that no longer exist.
    pub fn retain(&mut self, known: impl Fn(&str) -> bool) {
        self.0.retain(|k, _| known(k));
    }

    /// Returns whether to run now. A new or changed schedule starts to count now.
    pub fn check(
        &mut self,
        key: &str,
        s: &Schedule,
        now: Timestamp,
        awake: Timestamp,
        tz: &TimeZone,
    ) -> bool {
        let same = self.0.get(key).filter(|e| e.schedule == *s);
        // The clock may have been wrong.
        let Some(handled) = same.map(|e| e.handled).filter(|h| *h <= now) else {
            self.done(key, s, now);
            return false;
        };
        let due = due(s, handled, now, awake, tz);
        if matches!(due, Due::Now | Due::Dropped) {
            self.done(key, s, now);
        }
        due == Due::Now
    }

    fn done(&mut self, key: &str, s: &Schedule, now: Timestamp) {
        let entry = Entry {
            schedule: s.clone(),
            handled: now,
        };
        self.0.insert(key.to_owned(), entry);
    }

    /// When the schedule is due next.
    pub fn next(&self, key: &str, s: &Schedule, now: &ZonedDateTime) -> Option<ZonedDateTime> {
        let handled = self.0.get(key).filter(|e| e.schedule == *s);
        let from = match (&s.when, handled) {
            // The others do not depend on the last time.
            (When::Hours { .. }, Some(e)) => e.handled.to_zoned_datetime(now.time_zone().clone()),
            _ => now.clone(),
        };
        next_after(s, &from).map(|n| n.max(now.clone()))
    }
}

/// The key of a group in [`Handled`].
pub fn group_key(jobs_dir: &Path, group: &[String]) -> String {
    let mut p = jobs_dir.to_owned();
    p.extend(group);
    format!("{}/", p.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(times: &[&str], weekdays: &[Weekday]) -> Schedule {
        Schedule::new(When::Day {
            at: times.iter().map(|t| t.parse().unwrap()).collect(),
            weekdays: weekdays.to_vec(),
        })
    }

    fn next(s: &Schedule, after: &str) -> String {
        let z: ZonedDateTime = format!("{after}[Europe/Berlin]").parse().unwrap();
        let n = next_after(s, &z).unwrap();
        n.strftime("%F %H:%M %:z").to_string()
    }

    #[test]
    fn next_times() {
        let daily = at(&["18:00", "02:30"], &[]);
        assert_eq!(next(&daily, "2026-01-05T02:29"), "2026-01-05 02:30 +01:00");
        assert_eq!(next(&daily, "2026-01-05T02:30"), "2026-01-05 18:00 +01:00");
        assert_eq!(next(&daily, "2026-01-05T18:00"), "2026-01-06 02:30 +01:00");
        // A Monday.
        let weekly = at(&["08:00"], &[Weekday::Mon]);
        assert_eq!(next(&weekly, "2026-01-05T07:00"), "2026-01-05 08:00 +01:00");
        assert_eq!(next(&weekly, "2026-01-05T08:00"), "2026-01-12 08:00 +01:00");
        // The clocks change: 02:30 does not exist, or exists twice.
        assert_eq!(next(&daily, "2026-03-28T19:00"), "2026-03-29 03:30 +02:00");
        assert_eq!(next(&daily, "2026-10-24T19:00"), "2026-10-25 02:30 +02:00");
        assert_eq!(
            next(&daily, "2026-10-25T02:30+02:00"),
            "2026-10-25 18:00 +01:00"
        );
        let monthly = Schedule::new(When::Month {
            day: 31,
            at: "12:00".parse().unwrap(),
        });
        assert_eq!(
            next(&monthly, "2026-01-31T12:00"),
            "2026-02-28 12:00 +01:00"
        );
        assert_eq!(
            next(&monthly, "2026-12-31T12:00"),
            "2027-01-31 12:00 +01:00"
        );
        let hours = Schedule::new(When::Hours { hours: 5 });
        assert_eq!(next(&hours, "2026-01-05T23:10"), "2026-01-06 04:10 +01:00");
    }

    #[test]
    fn missed_times() {
        let tz = TimeZone::UTC;
        let t = |s: &str| -> Timestamp { format!("2026-01-{s}Z").parse().unwrap() };
        let mut s = at(&["12:00"], &[]);
        let mut h = Handled::default();
        let start = t("05T13:00");
        // New: what was before does not count.
        assert!(!h.check("a", &s, start, start, &tz));
        assert!(!h.check("a", &s, t("06T11:59"), start, &tz));
        assert!(h.check("a", &s, t("06T12:00"), start, &tz));
        assert!(!h.check("a", &s, t("06T12:01"), start, &tz));
        // Off for days: once, and not immediately.
        let awake = t("09T18:00");
        assert!(!h.check("a", &s, t("09T18:01"), awake, &tz));
        assert!(h.check("a", &s, t("09T18:03"), awake, &tz));
        assert!(!h.check("a", &s, t("09T18:04"), awake, &tz));
        assert!(h.check("a", &s, t("10T12:00"), awake, &tz));
        // Not caught up. A changed schedule starts to count when it is changed.
        s.catch_up = false;
        assert!(!h.check("a", &s, t("10T12:05"), awake, &tz));
        let awake = t("12T18:00");
        assert!(!h.check("a", &s, t("12T19:00"), awake, &tz));
        assert!(h.check("a", &s, t("13T12:00"), awake, &tz));
        // The clock was set back.
        assert!(!h.check("a", &s, t("01T00:00"), t("01T00:00"), &tz));
        assert!(h.check("a", &s, t("01T12:00"), t("01T00:00"), &tz));

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x/schedule.json");
        h.save(&file).unwrap();
        assert_eq!(Handled::load(&file), h);
    }
}
