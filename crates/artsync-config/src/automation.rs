//! When jobs run without being started by the user.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::Hooks;

/// What starts a job by itself. This needs the background service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Automation {
    pub schedule: Option<Schedule>,
    /// What happens when the target device is connected (needs `target_device`).
    pub on_connect: OnConnect,
    /// [`Hooks::fingerprint`] of the commands that may be executed without supervision.
    /// With other commands, the job does not start by itself.
    pub approved_commands: Option<String>,
}

impl Automation {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// May the commands be executed without asking?
    pub fn approves(&self, hooks: &Hooks) -> bool {
        self.approved_commands.as_ref() == Some(&hooks.fingerprint())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnConnect {
    #[default]
    Nothing,
    /// Offer to run the job.
    Ask,
    /// Run it without asking; the safety rules apply.
    Run,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub when: When,
    /// Run once later if the computer was off or asleep at that time.
    #[serde(default = "yes")]
    pub catch_up: bool,
}

fn yes() -> bool {
    true
}

/// Local time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "every", rename_all = "snake_case", deny_unknown_fields)]
pub enum When {
    Day {
        at: Vec<TimeOfDay>,
        /// Empty: every day.
        #[serde(default)]
        weekdays: Vec<Weekday>,
    },
    Month {
        /// In shorter months the last day.
        day: u8,
        at: TimeOfDay,
    },
    /// Counted from the last time.
    Hours { hours: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Weekday {
    pub const ALL: [Self; 7] = [
        Self::Mon,
        Self::Tue,
        Self::Wed,
        Self::Thu,
        Self::Fri,
        Self::Sat,
        Self::Sun,
    ];

    pub fn name(self) -> &'static str {
        ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][self as usize]
    }
}

/// `HH:MM`
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TimeOfDay {
    hour: u8,
    minute: u8,
}

impl TimeOfDay {
    pub fn new(hour: u8, minute: u8) -> Option<Self> {
        (hour < 24 && minute < 60).then_some(Self { hour, minute })
    }

    pub fn hour(self) -> u8 {
        self.hour
    }

    pub fn minute(self) -> u8 {
        self.minute
    }
}

impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.hour, self.minute)
    }
}

impl FromStr for TimeOfDay {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let parts = s.trim().split_once(':');
        let number = |s: &str| {
            let is_number = matches!(s.len(), 1 | 2) && s.bytes().all(|b| b.is_ascii_digit());
            is_number.then(|| s.parse().ok()).flatten()
        };
        parts
            .and_then(|(h, m)| Self::new(number(h)?, number(m)?))
            .ok_or_else(|| format!("{s:?} is not a time like 02:30"))
    }
}

impl TryFrom<String> for TimeOfDay {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        s.parse()
    }
}

impl From<TimeOfDay> for String {
    fn from(t: TimeOfDay) -> Self {
        t.to_string()
    }
}

impl Schedule {
    pub fn new(when: When) -> Self {
        Self {
            when,
            catch_up: true,
        }
    }

    pub fn validate(&self) -> Vec<String> {
        let mut p = Vec::new();
        match &self.when {
            When::Day { at, .. } if at.is_empty() => {
                p.push("the schedule needs at least one time".into());
            }
            When::Month { day, .. } if !(1..=31).contains(day) => {
                p.push("the day of the schedule must be between 1 and 31".into());
            }
            When::Hours { hours } if !(1..=24 * 365).contains(hours) => {
                p.push("the schedule must wait between 1 and 8760 hours".into());
            }
            _ => {}
        }
        p
    }
}

impl fmt::Display for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |l: Vec<String>| l.join(", ");
        match &self.when {
            When::Day { at, weekdays } => {
                let days = if weekdays.is_empty() || weekdays.len() == 7 {
                    "every day".to_owned()
                } else {
                    list(weekdays.iter().map(|d| d.name().to_owned()).collect())
                };
                let times = list(at.iter().map(TimeOfDay::to_string).collect());
                write!(f, "{days} at {times}")
            }
            When::Month { day, at } => write!(f, "every month on day {day} at {at}"),
            When::Hours { hours: 1 } => f.write_str("every hour"),
            When::Hours { hours } => write!(f, "every {hours} hours"),
        }
    }
}

impl Hooks {
    /// Changes with every change of a command. No protection against somebody who can write
    /// job files: they could also change the approval.
    pub fn fingerprint(&self) -> String {
        // FNV-1a; the standard library does not promise a stable hash.
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut add = |bytes: &[u8]| {
            for b in bytes {
                h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
            }
        };
        for (_, commands) in self.all() {
            add(&(commands.len() as u64).to_le_bytes());
            for c in commands {
                add(&(c.len() as u64).to_le_bytes());
                add(c.as_bytes());
            }
        }
        format!("{h:016x}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_of_schedules() {
        let json = r#"{"when":{"every":"day","at":["02:30","9:05"],"weekdays":["mon","sun"]}}"#;
        let s: Schedule = serde_json::from_str(json).unwrap();
        assert!(s.catch_up && s.validate().is_empty());
        assert_eq!(s.to_string(), "Mon, Sun at 02:30, 09:05");
        let back: Schedule = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        for bad in [
            r#"{"when":{"every":"day","at":["24:00"]}}"#,
            r#"{"when":{"every":"day","at":["+1:00"]}}"#,
            r#"{"when":{"every":"day","at":["1:00"],"x":1}}"#,
            r#"{"when":{"every":"year"}}"#,
            r#"{"when":{"every":"hours","hours":1},"cachup":true}"#,
        ] {
            assert!(serde_json::from_str::<Schedule>(bad).is_err(), "{bad}");
        }
        assert!(
            !Schedule::new(When::Hours { hours: 0 })
                .validate()
                .is_empty()
        );
    }

    #[test]
    fn approval_ends_with_a_change() {
        let mut h = Hooks {
            pre: vec!["a".into(), "b".into()],
            ..Hooks::default()
        };
        let a = Automation {
            approved_commands: Some(h.fingerprint()),
            ..Automation::default()
        };
        assert!(a.approves(&h));
        h.timeout_s = 1;
        assert!(a.approves(&h));
        let moved = Hooks {
            pre: vec!["a".into()],
            post: vec!["b".into()],
            ..Hooks::default()
        };
        assert!(!a.approves(&moved));
        h.pre = vec!["ab".into()];
        assert!(!a.approves(&h));
        assert!(!Automation::default().approves(&h));
    }
}
