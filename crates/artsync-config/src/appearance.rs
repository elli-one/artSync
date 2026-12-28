use serde::{Deserialize, Serialize};

/// Colors for groups and symbols. How exactly they look depends on the theme of the GUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Color {
    Red,
    Orange,
    Yellow,
    Green,
    Teal,
    Blue,
    Purple,
    Pink,
    Gray,
}

impl Color {
    pub const ALL: [Self; 9] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Teal,
        Self::Blue,
        Self::Purple,
        Self::Pink,
        Self::Gray,
    ];
}

/// The symbol of a job in the job list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobIcon {
    /// A character, e.g. an emoji.
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
}

/// How the jobs of a group look in the job list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupColors {
    pub background: Option<Color>,
    pub text: Option<Color>,
}
