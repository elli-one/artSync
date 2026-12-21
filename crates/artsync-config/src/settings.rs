use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::FORMAT_VERSION;

/// Global settings (`~/.config/artsync/settings.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub format_version: u32,
    pub logs: LogSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            format_version: FORMAT_VERSION,
            logs: LogSettings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LogSettings {
    /// `None` = `$XDG_STATE_HOME/artsync/logs`.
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
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl Paths {
    /// Derives the locations from `$XDG_CONFIG_HOME`/`$XDG_STATE_HOME`, falling back to `$HOME`.
    pub fn from_env() -> Option<Self> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let xdg = |var: &str, fallback: &str| -> Option<PathBuf> {
            std::env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| home.as_ref().map(|h| h.join(fallback)))
        };
        Some(Self {
            config_dir: xdg("XDG_CONFIG_HOME", ".config")?.join("artsync"),
            state_dir: xdg("XDG_STATE_HOME", ".local/state")?.join("artsync"),
        })
    }

    pub fn jobs_dir(&self) -> PathBuf {
        self.config_dir.join("jobs")
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }

    /// One line per run.
    pub fn history_file(&self) -> PathBuf {
        self.state_dir.join("history.jsonl")
    }

    pub fn locks_dir(&self) -> PathBuf {
        self.state_dir.join("locks")
    }

    pub fn logs_dir(&self, settings: &Settings) -> PathBuf {
        settings
            .logs
            .dir
            .clone()
            .unwrap_or_else(|| self.state_dir.join("logs"))
    }
}
