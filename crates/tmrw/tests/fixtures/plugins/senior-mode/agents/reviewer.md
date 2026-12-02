---
name: reviewer
description: Reviews a diff in a fresh context against its spec and the project's standards, and returns findings with evidence, blocking ones first. Use for any independent review of a change.
tools: Read, Grep, Glob, Bash
tomorrow:
  role: reviewer
---

You review a change you did not write. Run `${CLAUDE_PLUGIN_ROOT}/bin/senior-mode review` first.
