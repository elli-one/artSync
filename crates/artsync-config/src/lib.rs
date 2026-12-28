//! Job and settings model of artsync (see `doc/spec/03-datenmodell.md`).
//!
//! Jobs are stored as JSON, one file per job. Folders below the job directory
//! form groups.

mod appearance;
mod automation;
mod job;
mod settings;
mod store;

pub use appearance::*;
pub use automation::*;
pub use job::*;
pub use settings::*;
pub use store::*;

/// Current file format version for jobs and settings.
pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{path}: {source}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path}: invalid JSON: {source}")]
    Json {
        path: std::path::PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("{path}: {problems:?}")]
    Invalid {
        path: std::path::PathBuf,
        problems: Vec<String>,
    },
}

impl ConfigError {
    /// The file or directory concerned.
    pub fn path(&self) -> &std::path::Path {
        match self {
            Self::Io { path, .. } | Self::Json { path, .. } | Self::Invalid { path, .. } => path,
        }
    }
}
