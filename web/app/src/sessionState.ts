import type { DetailChange } from "./gen/DetailChange.ts";
import type { DetailDelta } from "./gen/DetailDelta.ts";
import type { SessionDetail } from "./gen/SessionDetail.ts";

/** Applies one change of the session stream in place (a store draft on the client, a plain object in the dev daemon). */
export function applyDetailChange(d: SessionDetail, c: DetailChange): void {
  switch (c.op) {
    case "turn_add":
      d.turns.push(c.turn);
      break;
    case "turns_cut": {
      const at = d.turns.findIndex((t) => t.id === c.from);
      if (at >= 0) d.turns.splice(at);
      break;
    }
    case "block_set": {
      const turn = d.turns.find((t) => t.id === c.turn);
      if (!turn) break;
      if (c.index >= turn.blocks.length) turn.blocks.push(c.block);
      else turn.blocks[c.index] = c.block;
      break;
    }
    case "recap_set": {
      const turn = d.turns.find((t) => t.id === c.turn);
      if (turn) turn.recap = c.recap;
      break;
    }
    case "head_set":
      d.head = c.head;
      break;
    case "team_set":
      d.team = c.team;
      break;
    case "todos_set":
      d.todos = c.todos;
      break;
    case "files_set":
      d.files = c.files;
      break;
    case "context_set":
      d.context = c.context;
      break;
    case "queued_set":
      d.queued = c.queued;
      break;
    case "waiting_set":
      d.waiting = c.waiting;
      break;
    case "asks_set":
      d.asks = c.asks;
      break;
    case "permissions_set":
      d.permissions = c.permissions;
      break;
    case "diff_set":
      d.diff = c.diff;
      break;
    case "mission_set":
      d.mission = c.mission;
      break;
    case "tasks_set":
      d.tasks = c.tasks;
      break;
    case "commands_set":
      d.commands = c.commands;
      break;
    case "history_set":
      d.history = c.history;
      break;
    case "story_set":
      d.story = c.story;
      break;
    case "progress_set":
      d.progress = c.progress;
      break;
  }
}

/** Returns false when a delta does not follow the state: the caller then fetches a new snapshot. */
export function applyDetailDelta(d: SessionDetail, delta: DetailDelta): boolean {
  if (delta.seq <= d.seq) return true;
  if (delta.seq !== d.seq + 1) return false;
  applyDetailChange(d, delta.change);
  d.seq = delta.seq;
  return true;
}
