---
name: ship
disable-model-invocation: true
description: "Commit and push your work and open a pull request if the branch has none, review it in this session, fix the real problems, then watch the pull request (CI failures, conflicts, and review comments) until it is merged or closed. Claude is told never to merge the pull request. - Never call it yourself: only a line that the user types starts it. If they ask for it in other words, tell them to type /ship."
menu-description: 'Commit, push, open a pull request, review it, then watch it'
argument-hint: '[stop]'
---

# /ship - take the work to a pull request, then tend it

Input: $ARGUMENTS

If the input is `stop`: run `/steward stop`, and end.

1. Commit what is uncommitted, in the project's commit style, with selective staging. On the default branch, branch first. Push the branch.
2. If the branch has no open pull request, open one with `gh pr create`, with a short title and a body that says what changed and why.
3. Review the pull request in this session (`/code-review` at `medium` on the pull request). Fix the real problems it finds, commit and push; leave the nits.
4. Run `/steward <N>` with the pull request's number, to watch it: failing checks, conflicts and review comments, until it is merged or closed.

Never merge the pull request.
