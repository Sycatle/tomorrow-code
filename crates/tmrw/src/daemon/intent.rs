//! The intention line launches autonomous work: the intention becomes the planner node of the task
//! graph, which frames it with questions in the inbox before any PR starts.

use std::path::Path;

use serde_json::{Value, json};
use tmrw_store::{NewNode, NodeKind, TaskGraph};

use super::protocol::{INVALID_REQUEST, REFUSED, RpcError};

/// Files the planner node of the `intention` of `params`, linked to its `ticket` when it has one.
pub(super) fn launch(journal: Option<&Path>, params: &Value) -> Result<Value, RpcError> {
    let journal = journal.ok_or_else(|| RpcError::new(REFUSED, "the daemon has no journal"))?;
    let intention = params["intention"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default();
    if intention.is_empty() {
        return Err(RpcError::new(INVALID_REQUEST, "the intention is empty"));
    }
    let mut graph =
        TaskGraph::open(journal).map_err(|error| RpcError::new(REFUSED, error.to_string()))?;
    let node = graph
        .add(NewNode {
            kind: NodeKind::Plan,
            title: intention.to_owned(),
            ticket: params["ticket"].as_str().map(str::to_owned),
            depends_on: vec![],
            branch: None,
            worktree: None,
        })
        .map_err(|error| RpcError::new(REFUSED, error.to_string()))?;
    Ok(json!({ "node": node.0 }))
}
