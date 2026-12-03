//! The view of a mission and the gestures on it: the nodes of the task graph with their state,
//! what they wait for and what they cost, and the pause, resume and stop of a node or of the
//! whole mission. The graph belongs to the engine; a host reaches it through [`MissionBoard`].

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

/// One node of the mission, as the graph stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionNode {
    pub node: i64,
    /// `plan`, `pr`, `review`, `supervision` or `routine`.
    pub kind: String,
    pub title: String,
    /// `pending`, `ready`, `running`, `waiting_decision`, `done`, `failed` or `parked`.
    pub state: String,
    /// The nodes it waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<i64>,
    pub attempt: u32,
    /// What its runs cost, in millionths of a dollar.
    pub cost_micro_usd: i64,
}

/// What a person asks of a node or of the mission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    Pause,
    Resume,
    Stop,
}

/// The task graph of the engine, as a host sees and drives it.
pub trait MissionBoard: Send + Sync {
    /// Every node, oldest first.
    fn view(&self) -> BoxFuture<'static, Result<Vec<MissionNode>, String>>;
    /// Applies `gesture` to `node`, or to every node still open when `node` is `None`.
    fn apply(&self, node: Option<i64>, gesture: Gesture) -> BoxFuture<'static, Result<(), String>>;
}
