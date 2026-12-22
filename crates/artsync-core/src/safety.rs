//! Rules that prevent a plan from being executed (see
//! `doc/spec/05-ausfuehrung-und-sicherheit.md`).

use crate::plan::{Plan, SafetyWarning, Side};

/// What the user explicitly allowed for this run.
#[derive(Debug, Clone, Default)]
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

/// Why the plan must not be executed; empty if it may.
pub fn blockers(plan: &Plan, allow: &Allow) -> Vec<String> {
    plan.warnings
        .iter()
        .filter_map(|w| {
            let hint = match w {
                SafetyWarning::SourceEmpty
                | SafetyWarning::NestedNotMounted { .. }
                | SafetyWarning::WrongDevice { .. }
                | SafetyWarning::NotEnoughSpace { .. }
                | SafetyWarning::NotMounted {
                    side: Side::Target, ..
                } => "",
                SafetyWarning::NotMounted {
                    side: Side::Source, ..
                } if !allow.unmounted_source => {
                    " (--allow-unmounted-source if the source is really there)"
                }
                SafetyWarning::DeviceChanged { .. } if !allow.changed_device => {
                    " (--allow-changed-device if this is intended)"
                }
                SafetyWarning::TargetMissing if !allow.create_target => {
                    " (--create-target creates it)"
                }
                SafetyWarning::ManyDeletions { deletions, .. }
                    if !plan.deletions_postponed()
                        && allow.deletions.is_none_or(|a| a < *deletions) =>
                {
                    " (needs --allow-deletions with this number)"
                }
                SafetyWarning::NotMounted { .. }
                | SafetyWarning::DeviceChanged { .. }
                | SafetyWarning::TargetMissing
                | SafetyWarning::ManyDeletions { .. }
                | SafetyWarning::DeletionsPostponed { .. }
                | SafetyWarning::HardLinksNotSupported { .. }
                | SafetyWarning::HooksNotExecuted { .. }
                | SafetyWarning::PermissionsNotSupported { .. }
                | SafetyWarning::XattrsNotSupported { .. } => return None,
            };
            Some(format!("{w}{hint}"))
        })
        .chain(
            (plan.delete_first && plan.deletions_postponed()).then(|| {
                "surplus files cannot be deleted first, because not everything in the source can be copied"
                    .to_owned()
            }),
        )
        .collect()
}
