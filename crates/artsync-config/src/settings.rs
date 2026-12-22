use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::FORMAT_VERSION;

/// Global settings (`~/.config/artsync/settings.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub format_version: u32,
    pub logs: LogSettings,
    pub queue: QueueSettings,
    pub notifications: Notifications,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            format_version: FORMAT_VERSION,
            logs: LogSettings::default(),
            queue: QueueSettings::default(),
            notifications: Notifications::default(),
        }
    }
}

/// How many jobs run at the same time (service and GUI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct QueueSettings {
    /// Altogether.
    pub max_parallel: usize,
    /// With a target on the same physical disk or server.
    pub per_device: usize,
}

impl Default for QueueSettings {
    fn default() -> Self {
        Self {
            max_parallel: 4,
            per_device: 1,
        }
    }
}

/// Which runs of the service are reported on the desktop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notifications {
    Never,
    /// Whatever was not successful.
    #[default]
    Problems,
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LogSettings {
    /// `None` = `$XDG_DATA_HOME/artsync/logs`.
    pub dir: Option<PathBuf>,
    /// Keep logs of successful runs (default: no, see spec 08/19).
    pub keep_successful: bool,
    pub keep_days: u32,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            dir: None,
            keep_successful: false,
            keep_days: 90,
        }
    }
}

/// Default locations according to the XDG Base Directory Specification.
#[derive(Debug, Clone)]
pub struct Paths {
    pub home: Option<PathBuf>,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    /// For what the user may want to read: the logs.
    pub data_dir: PathBuf,
    /// For the socket of the service; `None` = `state_dir`.
    pub runtime_dir: Option<PathBuf>,
}

impl Paths {
    /// Derives the locations from `$XDG_CONFIG_HOME` etc., falling back to `$HOME`.
    pub fn from_env() -> Option<Self> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        // A Flatpak has directories of its own; use the same as the other programs.
        let host = if std::env::var_os("FLATPAK_ID").is_some() {
            "HOST_"
        } else {
            ""
        };
        let xdg = |var: &str, fallback: &str| -> Option<PathBuf> {
            std::env::var_os(format!("{host}{var}"))
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| home.as_ref().map(|h| h.join(fallback)))
        };
        let (config, state, data) = (
            xdg("XDG_CONFIG_HOME", ".config")?,
            xdg("XDG_STATE_HOME", ".local/state")?,
            xdg("XDG_DATA_HOME", ".local/share")?,
        );
        Some(Self {
            home,
            config_dir: config.join("artsync"),
            state_dir: state.join("artsync"),
            data_dir: data.join("artsync"),
            runtime_dir: std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute()),
        })
    }

    pub fn jobs_dir(&self) -> PathBuf {
        self.config_dir.join("jobs")
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }

    pub fn ui_state_file(&self) -> PathBuf {
        self.config_dir.join("ui-state.json")
    }

    /// One line per run.
    pub fn history_file(&self) -> PathBuf {
        self.state_dir.join("history.jsonl")
    }

    /// Where the service listens.
    pub fn socket(&self) -> PathBuf {
        let dir = self.runtime_dir.as_ref().unwrap_or(&self.state_dir);
        dir.join("artsync.sock")
    }

    /// Held by the service while it is running.
    pub fn service_lock(&self) -> PathBuf {
        self.state_dir.join("service.lock")
    }

    /// Which times of the schedules were already dealt with.
    pub fn schedule_file(&self) -> PathBuf {
        self.state_dir.join("schedule.json")
    }

    /// What the targets contained after the last run (fast mode).
    pub fn targets_dir(&self) -> PathBuf {
        self.state_dir.join("state")
    }

    pub fn locks_dir(&self) -> PathBuf {
        self.state_dir.join("locks")
    }

    /// Where logs may be: also those that earlier versions stored in the state directory.
    pub fn all_logs_dirs(&self, settings: &Settings) -> Vec<PathBuf> {
        let mut dirs = vec![self.logs_dir(settings)];
        let old = self.state_dir.join("logs");
        if settings.logs.dir.is_none() && old != dirs[0] {
            dirs.push(old);
        }
        dirs
    }

    /// `~` at the beginning of `logs.dir` is the home directory.
    pub fn logs_dir(&self, settings: &Settings) -> PathBuf {
        let Some(dir) = &settings.logs.dir else {
            return self.data_dir.join("logs");
        };
        match (dir.strip_prefix("~"), &self.home) {
            (Ok(rest), Some(home)) => home.join(rest),
            _ => dir.clone(),
        }
    }
}
