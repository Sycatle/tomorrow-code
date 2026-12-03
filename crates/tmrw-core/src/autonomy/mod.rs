//! Admission control of the autonomy engine: before a node of the task graph starts, the machine
//! and the subscription windows must have room for it. A node that is refused stays ready, and
//! the reason is what the person reads ("waits: 3 GB free disk").

use std::fmt;

use crate::gauge::WindowPace;

mod estimate;
mod mechanics;
mod method;
mod planner;
mod roles;
mod supervisor;

pub use estimate::{Estimate, Phase, PhaseEstimate};
pub use mechanics::Mechanics;
pub use method::{Method, MethodPhase, PluginMethod};
pub use planner::{
    CARD_MAX_BYTES, GoalPlan, NodeCard, PlanError, PlannedCriterion, PlannedPr, PlannedQuestion,
};
pub use roles::{FAILURES_BEFORE_STRONG, ModelTier, Role, RoleModels};
pub use supervisor::{
    SupervisorBrief, SupervisorDecision, SupervisorDecisionError, SupervisorEvent,
};

/// Load of one core above which no node starts (share of the cores busy over one minute).
const MAX_LOAD_PER_CORE: f64 = 0.8;
/// Memory a node needs to start, in megabytes.
const MIN_AVAILABLE_MB: u64 = 4 * 1024;
/// Free disk a node needs to start, in megabytes.
const MIN_FREE_DISK_MB: u64 = 30 * 1024;

/// What the machine and the subscription say now. A figure that could not be read is `None` and
/// never refuses a node.
#[derive(Debug, Clone, Default)]
pub struct Load {
    pub cores: usize,
    /// The one minute load average.
    pub load: Option<f64>,
    pub available_mb: Option<u64>,
    /// Free megabytes of the disk that holds the worktrees.
    pub free_disk_mb: Option<u64>,
    pub windows: Vec<WindowPace>,
}

/// Why a node does not start yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait(String);

impl Wait {
    fn because(reason: impl fmt::Display) -> Self {
        Self(format!("waits: {reason}"))
    }
}

impl fmt::Display for Wait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The rule that lets a node start, and the ceiling of nodes that run at once.
#[derive(Debug, Clone, Copy)]
pub struct Admission {
    ceiling: usize,
}

impl Admission {
    /// The ceiling is `configured`, or min(4, cores / 4) when the person set none; never 0.
    pub fn new(cores: usize, configured: Option<usize>) -> Self {
        Self {
            ceiling: configured.unwrap_or_else(|| (cores / 4).min(4)).max(1),
        }
    }

    pub fn ceiling(&self) -> usize {
        self.ceiling
    }

    /// Whether one more node may start while `running` run.
    ///
    /// # Errors
    /// What the node waits for.
    pub fn admit(&self, running: usize, load: &Load) -> Result<(), Wait> {
        if running >= self.ceiling {
            return Err(Wait::because(format_args!(
                "{running} of {} running",
                self.ceiling
            )));
        }
        if let Some(current) = load.load
            && current >= MAX_LOAD_PER_CORE * load.cores.max(1) as f64
        {
            return Err(Wait::because(format_args!(
                "load {current:.1} on {} cores",
                load.cores
            )));
        }
        if let Some(mb) = load.available_mb.filter(|mb| *mb < MIN_AVAILABLE_MB) {
            return Err(Wait::because(format_args!("{} GB free memory", mb / 1024)));
        }
        if let Some(mb) = load.free_disk_mb.filter(|mb| *mb < MIN_FREE_DISK_MB) {
            return Err(Wait::because(format_args!("{} GB free disk", mb / 1024)));
        }
        if let Some(pace) = load
            .windows
            .iter()
            .find(|pace| pace.limit_before_reset().is_some())
        {
            return Err(Wait::because(format_args!(
                "the {} window reaches its limit before the reset",
                pace.window().label()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roomy() -> Load {
        Load {
            cores: 16,
            load: Some(1.0),
            available_mb: Some(32 * 1024),
            free_disk_mb: Some(100 * 1024),
            windows: vec![],
        }
    }

    #[test]
    fn a_node_starts_when_everything_has_room_and_waits_with_its_reason_otherwise() {
        let admission = Admission::new(16, None);
        assert_eq!(admission.ceiling(), 4);
        assert!(admission.admit(0, &roomy()).is_ok());
        let tight = Load {
            free_disk_mb: Some(3 * 1024),
            ..roomy()
        };
        assert_eq!(
            admission.admit(0, &tight).unwrap_err().to_string(),
            "waits: 3 GB free disk"
        );
        assert!(admission.admit(4, &roomy()).is_err());
    }
}
