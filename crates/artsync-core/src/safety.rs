//! Rules that prevent a plan from being executed (see
//! `doc/spec/05-ausfuehrung-und-sicherheit.md`).

use serde::{Deserialize, Serialize};

use crate::plan::{Plan, SafetyWarning, Side};

/// What the user explicitly allowed for this run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Allow {
    /// Create the target directory if it does not exist.
    pub create_target: bool,
    /// Number of deletions confirmed despite `safety.max_delete_percent`.
    pub deletions: Option<u64>,
    /// The source or target may be on another device than in the last run.
    pub changed_device: bool,
    /// The source really is below `/mnt` or similar without being a mount.
    pub unmounted_source: bool,
}

/// What has to happen before a plan with a certain warning may be executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    Nothing,
    /// Cannot be confirmed.
    Never,
    CreateTarget,
    /// Confirm this number of deletions.
    Deletions(u64),
    ChangedDevice,
    UnmountedSource,
}

impl Need {
    fn is_met(self, allow: &Allow) -> bool {
        match self {
            Self::Nothing => true,
            Self::Never => false,
            Self::CreateTarget => allow.create_target,
            Self::Deletions(n) => allow.deletions.is_some_and(|a| a >= n),
            Self::ChangedDevice => allow.changed_device,
            Self::UnmountedSource => allow.unmounted_source,
        }
    }
}

pub fn need(w: &SafetyWarning, plan: &Plan) -> Need {
    match w {
        SafetyWarning::SourceEmpty
        | SafetyWarning::NestedNotMounted { .. }
        | SafetyWarning::WrongDevice { .. }
        | SafetyWarning::NotEnoughSpace { .. }
        | SafetyWarning::NotMounted {
            side: Side::Target, ..
        } => Need::Never,
        SafetyWarning::NotMounted {
            side: Side::Source, ..
        } => Need::UnmountedSource,
        SafetyWarning::DeviceChanged { .. } => Need::ChangedDevice,
        SafetyWarning::TargetMissing => Need::CreateTarget,
        SafetyWarning::ManyDeletions { deletions, .. } if !plan.deletions_postponed() => {
            Need::Deletions(*deletions)
        }
        SafetyWarning::ManyDeletions { .. }
        | SafetyWarning::DeletionsPostponed { .. }
        | SafetyWarning::SameTimeOtherContents { .. }
        | SafetyWarning::HardLinksNotSupported { .. }
        | SafetyWarning::HooksNotExecuted { .. }
        | SafetyWarning::PermissionsNotSupported { .. }
        | SafetyWarning::XattrsNotSupported { .. } => Need::Nothing,
    }
}

/// `delete_first` is set, but would delete what cannot be copied again.
pub const CANNOT_DELETE_FIRST: &str =
    "surplus files cannot be deleted first, because not everything in the source can be copied";

/// Why the plan must not be executed; empty if it may.
pub fn blockers(plan: &Plan, allow: &Allow) -> Vec<String> {
    plan.warnings
        .iter()
        .filter_map(|w| {
            let need = need(w, plan);
            let hint = match need {
                _ if need.is_met(allow) => return None,
                Need::UnmountedSource => {
                    " (--allow-unmounted-source if the source is really there)"
                }
                Need::ChangedDevice => " (--allow-changed-device if this is intended)",
                Need::CreateTarget => " (--create-target creates it)",
                Need::Deletions(_) => " (needs --allow-deletions with this number)",
                Need::Nothing | Need::Never => "",
            };
            Some(format!("{w}{hint}"))
        })
        .chain(
            (plan.delete_first && plan.deletions_postponed())
                .then(|| CANNOT_DELETE_FIRST.to_owned()),
        )
        .collect()
}
