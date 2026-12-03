import type { Change } from "./gen/Change";
import type { Delta } from "./gen/Delta";
import type { Snapshot } from "./gen/Snapshot";

type Keyed = { id: string };

function upsert<T extends Keyed>(list: T[], value: T): void {
  const i = list.findIndex((x) => x.id === value.id);
  if (i < 0) list.push(value);
  else list[i] = value;
}

function remove<T extends Keyed>(list: T[], id: string): void {
  const i = list.findIndex((x) => x.id === id);
  if (i >= 0) list.splice(i, 1);
}

/** Applies one change in place. The caller passes a store draft so that only the touched node reacts. */
export function applyChange(state: Snapshot, change: Change): void {
  switch (change.op) {
    case "decision_upsert":
      upsert(state.decisions, change.value);
      state.decisions.sort((a, b) => b.impact - a.impact);
      break;
    case "decision_remove":
      remove(state.decisions, change.id);
      break;
    case "session_upsert":
      upsert(state.sessions, change.value);
      break;
    case "session_remove":
      remove(state.sessions, change.id);
      break;
    case "objective_upsert":
      upsert(state.objectives, change.value);
      break;
    case "account_upsert":
      upsert(state.accounts, change.value);
      break;
    case "feed_add":
      state.feed.unshift(change.value);
      if (state.feed.length > 200) state.feed.length = 200;
      break;
    case "delivered_add":
      state.delivered.unshift(change.value);
      break;
    case "project_upsert":
      upsert(state.projects, change.value);
      break;
    case "routine_upsert":
      upsert(state.routines, change.value);
      break;
    case "routine_remove":
      remove(state.routines, change.id);
      break;
    case "settings_set":
      state.settings = change.value;
      break;
  }
}

/** Returns false when a delta does not follow the state: the caller then fetches a new snapshot. */
export function applyDelta(state: Snapshot, delta: Delta): boolean {
  if (delta.seq <= state.seq) return true;
  if (delta.seq !== state.seq + 1) return false;
  applyChange(state, delta.change);
  state.seq = delta.seq;
  return true;
}
