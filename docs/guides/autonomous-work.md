# Autonomous work

This guide shows you how to let agents take tickets from your backlog, plan them, deliver them as pull requests and merge them, while you only answer the decisions they cannot take alone.

Autonomous work runs in the daemon, the background supervisor of `tmrw`. It reads your tickets where you already keep them, starts agents in parallel within the limits of your machine and your subscription, and stops to ask you whenever a rule says a person decides. You follow and steer it from the web client, on a laptop or a phone.

> [!IMPORTANT]
> Autonomous work is young. Read [What still needs you](#what-still-needs-you) and [Current limits](#current-limits) before you leave agents alone on a repository that matters.

## How it fits together

| Piece | What it is |
| --- | --- |
| Project | A folder the daemon knows: one where a session ran, or one you added from the web client. |
| Source of tickets | Where the tickets of a project live: a backlog file (`docs/backlog.md`) or the GitHub issues of the repository. tmrw reads the source; it never keeps a copy of its own to edit. |
| Goal | A `##` section of the backlog file, or a GitHub milestone. The web client calls them goals and shows their progress and pace. |
| Ticket | A `- [ ]` line of the backlog file, or a GitHub issue. A ticket with children is an epic. |
| Autopilot | The loop that takes the unchecked items of a goal, plans them and delivers them, the independent ones in parallel up to the free places. |
| Autonomy level | How much each agent session may do without asking you. |
| Waits for you | The queue of decisions, in the web client, that only a person settles. |

## Walkthrough: from an empty repository to agents picking tickets

This walkthrough uses a backlog file, the only source the autopilot follows today. Plan for about 15 minutes.

### Before you start

- `tmrw` is installed and signed in to a model provider. See [Getting started](../getting-started.md) and [Models and subscriptions](models-and-subscriptions.md).
- `git` and the GitHub CLI `gh` are installed, and `gh auth status` shows you signed in. The daemon merges pull requests with `gh`.

### Steps

1. Create the repository.

   ```sh
   mkdir -p ~/Workspace/notes-api && cd ~/Workspace/notes-api
   git init
   ```

2. Write the backlog and commit it. Each `##` heading is a goal; each `- [ ]` line under it is a ticket. Items outside any `##` section are never picked by the autopilot.

   ```sh
   mkdir -p docs
   cat > docs/backlog.md <<'EOF'
   # Backlog

   ## First release

   - [ ] Add a health endpoint that returns 200 and the version
   - [ ] Store notes in SQLite with a migration
   - [ ] List and create notes over HTTP, with tests
   EOF
   git add docs/backlog.md && git commit -m "docs: backlog"
   ```

3. Publish the repository on GitHub, so that each delivery can become a pull request.

   ```sh
   gh repo create notes-api --private --source . --push
   ```

4. Choose the autonomy level of the sessions. The default, `cautious`, asks you before every edit; `balanced` lets agents edit files on their own and still asks before commands that no rule allows. The levels are described in [Autonomy levels](#autonomy-levels).

   ```sh
   tmrw config set autonomy balanced
   ```

5. Start the daemon from the project folder. A folder with a backlog the daemon starts in joins its projects; the autopilot follows the backlog of every project of the daemon, each in its own folder, including those you add from the web client. One daemon runs per user: if the background service is running, stop it first with `tmrw daemon stop`, or skip this step and add the project from the web client, which the service then pilots.

   ```sh
   cd ~/Workspace/notes-api
   tmrw daemon run
   ```

   Within a few seconds, the autopilot files a planner for the first unchecked item of `First release`. Nothing else is needed to start it: a goal without a mode runs in `auto`, and the global autopilot switch is on by default.

6. Open the web client from another terminal on the same machine. The command prints a one-time pairing link, valid five minutes.

   ```sh
   tmrw web
   ```

   To follow from your phone, see [Web and phone](web-and-phone.md).

7. Watch the first item move. In the web client, **Sessions** shows the planner, then one executor per planned pull request; **Goals** and **Tickets** show the items of `First release`; **Pull requests** shows what is open; **Waits for you** on **Overview** lists any decision the agents need.

8. Keep the checkout clean and on its default branch. The executor of the last pull request of an item checks its box in the backlog in that same pull request; after each merge, the daemon fast-forwards the project folder, and the autopilot then reads the box checked and starts the next item. When the folder has uncommitted changes, sits on another branch or does not fast-forward, the daemon leaves it alone and says so in **Waits for you**; update it yourself:

   ```sh
   git -C ~/Workspace/notes-api pull --ff-only
   ```

> [!WARNING]
> As soon as a project of the daemon, or the folder it starts in, has a `docs/backlog.md` with an unchecked item under a `##` heading, the autopilot starts working on it. Set the goal to `manual`, or turn the autopilot off on **Overview**, before you add a project or start the daemon in a folder you only want to browse.

## What happens to one ticket

```mermaid
flowchart TD
    A[Next unchecked item of a goal] --> B[Planner session]
    B -->|questions| Q[Waits for you: scoping]
    B --> C[Pull request nodes, with their criteria]
    Q -->|answered| C
    C --> D[Executor in its own worktree]
    D --> E{Proof commands green?}
    E -->|no| F[New executor with the report, 3 attempts]
    F --> D
    E -->|yes| G{Guard profile}
    G -->|fast| H[Merge with gh]
    G -->|safe| R[Cold reviewer]
    R -->|block| F
    R -->|ok| H
    F -->|attempts spent| S[Supervisor: retry, stronger model, split or ask you]
    H --> I[Box checked in the same pull request]
    I --> A
```

1. **Plan.** A planner session on the strong model (`opus` by default) cuts the item into pull requests of medium size at most. Each pull request gets a scope, its dependencies and its criteria, each with a proof command when one can decide it. Open product, design or architecture questions go to **Waits for you** in one batch, each with a recommendation; only the pull requests that depend on an answer wait for it.
2. **Execute.** Each ready pull request gets a fresh executor session (`sonnet` by default) in a git worktree of its own, on a branch `pr/<node>`. The executor meets one criterion per session, commits and stops; the next criterion belongs to a fresh session, which starts from the journal and the git state rather than from the previous conversation. It must keep a task list: a task left open sends the pull request back to it.
3. **Prove.** When the executor ends, the daemon runs the proof commands of the criteria in the worktree. A red proof sends its report to a new executor. A pull request gets three failed attempts; an attempt that meets a new criterion does not count as failed.
4. **Review.** With the `safe` guard profile, a cold reviewer, a fresh session that did not write the change, judges the diff against the scope and the criteria and ends with `VERDICT: ok` or `VERDICT: block`. With `fast`, the default, green proofs are enough.
5. **Merge.** The daemon pushes the branch, opens its pull request with `gh pr create --fill` when it has none, and merges it with `gh pr merge --squash --delete-branch`, unless a rule asks you first (see below).
6. **Escalate.** When an executor gets stuck, asks a question nobody answered, runs out of attempts or hits a merge conflict, a supervisor session reads a bounded brief and answers with one action: retry with an instruction, raise the model, split the work into a new plan, or park a question for you.
7. **Next.** The autopilot chains the items and starts the independent ones together, up to the free places of the project, then of its group, then of the machine. An item waits for another when it names its key (`A2` names `A1`) or a file between backticks that an item in flight names too. The autopilot stops only on an exception: a question that waits, an item that failed twice in a row (one failure is tried again), an irreversible action submitted to you, or the quota. The reason shows on the goal and lands in **Waits for you**; it goes on by itself once the cause is gone. It never creates a ticket of its own.

### Plugins can change the method

A plugin can bring its own method under `tomorrow.method` in its manifest: one skill per phase (`frame`, `deliver`, `verify`, `review`). The mechanics stay the daemon's: worktrees, proofs, the reviewer, budgets and the merge rules. See [Coming from Claude Code](coming-from-claude-code.md) for plugins.

## Sources of tickets

### A backlog file

The backlog file is `docs/backlog.md` at the root of the project. It is plain Markdown:

| Markdown | Meaning |
| --- | --- |
| `## Name` | A goal. Its tickets are the items under it, in order. |
| `###` and deeper | A section inside the goal, for your own grouping. |
| `- [ ] text` | A ticket to do. `*` and `+` work as bullets too. |
| `- [x] text` | A delivered ticket. Its delivery date is the date of the commit that checked it. |
| An indented `- [ ]` under an item | A child ticket: the item above it becomes an epic, whose progress counts its children. |
| `#87` in the text | The reference of the ticket. Without one, tmrw identifies the line by a fingerprint of its goal, section and text, and keeps that identity when you edit the line. |

Lines inside fenced code blocks are ignored. tmrw writes to the file only to add a ticket you ask for or to change a box; the assignee of a line is read-only.

If the project has no backlog yet, **Tickets** and **Goals** offer **Create a backlog in the repository**, which writes an empty `docs/backlog.md`.

### GitHub issues

A project with a GitHub remote can read its issues instead: milestones become goals (with their due date), issues become tickets, sub-issues become the children of an epic, and a merged pull request that closed an issue is the proof of its delivery. The token comes from `gh auth token`, then `GH_TOKEN`, and is never stored. Reads are conditional, so a poll that finds nothing new costs no API quota.

GitHub issues feed the **Tickets** and **Goals** pages, **Hand to an agent** and the autopilot: once GitHub is connected, the autopilot takes the first open issue of a running goal (milestone), and the last pull request of an issue says `Closes #n`, so its merge closes it. Connecting writes `tickets.source` (`github:<owner>/<repo>`) to the project's `.tmrw/tmrw.jsonc`, so the choice survives a restart; the same setting can also name another backlog file, by its path from the project root. On a public repository, closing or reopening an issue asks you first: the question lands in **Waits for you**, and the write is done once you approve it. When you hand an issue to an agent, tmrw adds the `tmrw:working` label. Before each write, it checks that the issue has not changed since it last read it; if it has, nothing is written and the conflict is reported.

GitHub Projects and Linear appear in the interface but are not supported by the daemon: connecting them is refused.

> [!NOTE]
> The web client offers **Connect GitHub** only for a project with a GitHub remote.

### How often sources are read

The daemon reads the sources of each project every 60 seconds while a client is attached, every 5 minutes otherwise, and at once when you press **Sync** on **Tickets**. The source has the last word: when it moves a ticket after tmrw wrote to it, the web client shows a conflict and a notice lands in **Waits for you**.

## Autonomy levels

The `autonomy` setting is a preset of the permission mode of every session, interactive or in the background.

| Level | Web label | Permission mode | What runs without asking |
| --- | --- | --- | --- |
| `cautious` (default) | Cautious | `default` | Reads inside the working directories. Every edit and command asks unless a rule allows it. |
| `balanced` | Balanced | `acceptEdits` | Reads and file edits inside the working directories. Commands still ask unless a rule allows them. |
| `autonomous` | Autonomous | `bypassPermissions` | Everything, except what a deny or ask rule names and what is listed in [What still needs you](#what-still-needs-you). |

Precedence and scope:

- `permissions.defaultMode` in your settings wins over `autonomy`, and `--permission-mode` wins over both.
- A project file (`.tmrw/tmrw.jsonc`, `.claude/settings.json`) cannot start a session in `bypassPermissions` or `auto`: set `autonomous` in your user settings (`~/.config/tmrw/tmrw.jsonc`), which `tmrw config set` writes by default.
- The level applies at every level of the tree: background executors read the settings of their worktree and of your user folder like any session.

```sh
tmrw config set autonomy cautious
tmrw config get autonomy
```

The full list of settings, with their scopes, is in the [settings reference](../reference/settings.md).

## What still needs you

These stop and wait for a person, whatever the autonomy level:

| What | Where it waits | Default |
| --- | --- | --- |
| A command matched by a `boundary` rule | A permission request of the session | `gh pr merge`, `cargo add`, `npm install`/`npm i`/`npm add`, `pnpm add`, `yarn add`, `bun add`, `pip install`, `uv add`, `poetry add`, `go get`. A project can only add rules. |
| An irreversible command | A permission request of the session | `rm` outside the working directories and `/tmp`, a forced push, deleting a protected branch, SQL that drops or empties, `terraform destroy`, `kubectl delete`. |
| Running a command outside the sandbox (`dangerouslyDisableSandbox`) | A permission request of the session | Always asked, even in `bypassPermissions`. |
| A scoping question of the planner | **Waits for you**, Scoping | The pull requests that depend on it wait. It never applies by itself. |
| A question the supervisor parks | **Waits for you**, Scoping | The pull request waits; its recommendation applies by itself after `inbox.delay` (1 h by default). |
| A merge the rules leave to you | **Waits for you**, Deliveries | See the table below. Not reversible, so it never applies by itself. |

The merge of a pull request asks you first when:

| Guard profile | It asks when |
| --- | --- |
| `fast` (default) | The diff changes a lock file (`Cargo.lock`, `package-lock.json`, `pnpm-lock.yaml`, `yarn.lock`, `bun.lockb`, `uv.lock`, `go.sum`), or a plugin's method leaves pull requests of that size to a person. |
| `safe` | The same, or the diff crosses a plugin's boundary command. |

> [!WARNING]
> With the default `fast` profile, a pull request whose proofs are green is merged without a review and without a plugin's boundary commands. A new dependency still asks you. Use `safe` on repositories where a review matters:
>
> ```sh
> tmrw config set guardProfile safe
> ```

Questions an agent asks in a session nobody is watching are parked in **Waits for you**. If the question is reversible and has a recommendation, the recommendation applies by itself after `inbox.delay` (3,600 seconds by default). A permission request never applies by itself: the call waits for a person.

## Parallel work

The daemon runs the nodes of the task graph (planners, executors, reviewers, supervisors) in parallel, each in its own session:

- **Ceiling.** `maxConcurrent` sets how many run at once. Without a value, it is the smaller of 4 and a quarter of the cores, and never less than 1: a 4-core machine runs one node at a time.
- **Admission.** A node starts only while the load stays under 0.8 per core, at least 4 GB of memory is available, at least 30 GB of disk is free, and no window of your Claude subscription is on pace to hit its limit before it resets. When the disk is short, the daemon removes the `target` folders of idle worktrees. The web client shows why each ready node waits.
- **Worktrees.** Each pull request runs in a git worktree under `.claude/worktrees/`, from a warm pool when one is free, so build caches survive between branches. The `worktree` settings tune the base branch, sparse paths, linked folders and the size of the pool.
- **Other machines.** With hosts added by `tmrw remote add`, a pull request the local machine has no room for can run on another host's daemon, its worktree staying local.

Sessions you start by hand or hand over from **Tickets** have their own queue: they take one of `maxConcurrent` places too, or 8 when it is unset, and wait in **Sessions** for a place to free up.

## How work is delivered

| Path | Where it works | How it ends |
| --- | --- | --- |
| Autopilot item | A worktree and branch `pr/<node>` per planned pull request | The daemon pushes the branch, opens its pull request and merges it with `gh pr merge --squash --delete-branch`. The last pull request of the item checks its box in `docs/backlog.md`. |
| **Hand to an agent** on **Tickets** | The project folder itself | A session works on the ticket; you review and merge what it produced. |
| `tmrw batch` | One worktree per unit | Each unit is told to run the checks, commit, push its branch and open a pull request with `gh pr create`. |
| **Pull requests** page | Any open pull request of the project | **Merge** runs `gh pr merge --merge --delete-branch`; **Retry** reruns the failed jobs of the last workflow run of the branch. |

## Watch and steer

Everything below is in the web client, which works the same on a phone. See [Web and phone](web-and-phone.md) to reach it.

| Page | What you do there |
| --- | --- |
| **Overview** | See what waits for you, what is moving and what shipped, since your last visit or over a period. Turn the autopilot of all goals off and on. |
| **Goals** | Follow each goal's progress, its health (on track, at risk, blocked), its pace over 14 days and the date that pace reaches the end; set the autopilot mode of a goal. When a goal is at risk, apply a lever: autopilot day and night, or move the target to the forecast date. |
| **Tickets** | Filter tickets by state, **Hand to an agent**, **Sync** the source. |
| **Sessions** | See who works where, who waits and what starts next; pause, resume or reorder. |
| **Pull requests** | See checks and diffs; merge or retry. |
| **Capacity** | See what each project spent over 30 days, the load and the cache hit rate day by day. |
| **Journal** | See what was done, by whom and at what cost. |

The autopilot mode of a goal:

| Mode | The autopilot starts the next item |
| --- | --- |
| `auto` (default, `autopilot.default: on`) | At any time. |
| `night` | Between 22:00 and 07:00, local time of the machine. |
| `manual` (`autopilot.default: off`) | Never by itself: **Next** or Enter starts the next item. |

A goal you never set follows `autopilot.default` of its project; a mode you chose on the goal wins.

Turning the autopilot off everywhere lets running sessions finish their step and starts nothing new. The project page has its own switch, and **Next** starts the next item of its backlog now. In the terminal, Meta+A cuts or restarts the autopilot of the project of the session (`chat:togglePilot` in `keybindings.json`), and Enter on an empty input says « go »: the next item starts, unless a question waits (Enter opens it) or an agent runs (Enter opens it).

When a stuck session escalates to you and you accept the escalation, you can add a note: the next session of that ticket runs on the strong model and reads the brief with your note.

## Models of the engine

| Role | Model |
| --- | --- |
| Planner | `opus` |
| Executor | `sonnet` |
| Executor after two failed attempts of its pull request | `opus` |
| Supervisor | `opus` |
| Executor after the supervisor raises the model | `opus` |

`executorModel` sets the executor's model and `strongModel` the planner's, the reviewer's and that of an executor after two failed attempts.

## Current limits

- The **Autonomy** choice of the web composer is not applied yet: sessions take the `autonomy` setting.

## Next

- [Web and phone](web-and-phone.md): reach the web client from anywhere and get notified.
- [Security model](../concepts/security-model.md): what the sandbox and the permission rules enforce.
- [Context and cost](../concepts/context-and-cost.md): how tmrw keeps long autonomous runs cheap.
