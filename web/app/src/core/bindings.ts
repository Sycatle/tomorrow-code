import type { CoreCommand } from "../gen/CoreCommand";

/**
 * The web gesture that sends each command of the core to a session, passed as it is in
 * `{ cmd: "session", session, command }`. A command of the core without an entry is a type error,
 * and `crates/tmrw/tests/web_bindings.rs` fails on it from the Rust side.
 */
export const bindings: Record<CoreCommand["type"], string> = {
  prompt: "Session composer: send, with the images pasted or dropped",
  compact: "Session composer: /compact [instructions]",
  interrupt: "Session page: Interrupt, or Escape while a turn runs",
  resume: "Session page: Go on, on a turn that was interrupted",
  run_deferred: "None: only `tmrw -p --resume` runs a call a hook deferred",
  fork: "Session composer: /skill of a skill that runs in its own agent",
  subtask: "Session composer: /subtask <task>",
  stop_background: "Session page: stop the background tasks; Stop in the Tasks section of the panel",
  clean_worktrees: "System page: Clean worktrees on the worktree pool",
  aside: "Session composer: /btw <question>",
  recap: "Session composer: /recap, and the recap on coming back",
  enqueue: "Session composer while a turn runs: steer, or queue for the end of the turn",
  unqueue: "Session queue: edit, drop or move a queued prompt",
  autocompact: "Session context panel: automatic compaction",
  pin: "Session composer: /pin <fact>",
  effort: "Session composer: effort picker",
  auto_effort: "Session composer: effort picker, auto (the table decides)",
  fast: "Session composer: /fast [on|off]",
  context: "Session page: context panel",
  full: "Session page: back to the full history of a chapter",
  permission: "Session page: answer to a permission request, a plan or a question",
  undo: "Session page: Undo the turn",
  redo: "Session composer: /redo, take back the last undo of the files",
  rewind: "Session page: rewind to a prompt",
  diff: "Session page: changes of the session or of the last turn",
  review: "Session page: review of a turn, file by file",
  revert: "Session review: take back a hunk or a file",
  compact_preview: "Session composer: /compact preview",
  mission_view: "Session panel: the mission opens with the panel",
  task_pause: "Session panel, mission: pause a node",
  task_resume: "Session panel, mission: resume a paused node",
  task_stop: "Session panel, mission: stop a node, or the whole mission",
  decide: "Inbox: settle a parked decision, with its recommendation or another answer",
};
