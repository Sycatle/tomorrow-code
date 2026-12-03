---
name: auto-mode-setup
allowed-tools: Read, Edit, Write, Glob, Grep, Bash(tmrw auto-mode *)
description: Set up the auto mode classifier for this environment with autoMode.environment, allow and soft_deny rules
---

Help the user configure the auto mode classifier, which decides each tool call that no permission rule decides.

1. Run `tmrw auto-mode defaults` to read the default rules, and read the `autoMode` key of the user's `~/.claude/settings.json` if it exists.
2. Ask the user, in a few short questions, what the classifier should know about this environment: the trusted hosts, buckets and registries, the repositories that belong to them, the internal tools they run without asking, and the actions it must never allow.
3. Write the answers in the user's `~/.claude/settings.json` under `autoMode`: `environment` (sentences describing the trusted infrastructure), `allow` and `soft_deny` (rules that replace the defaults of the same name). Never write `autoMode` in a project or local settings file: the classifier ignores it there.
4. Show the user the resulting `autoMode` block, and tell them `tmrw auto-mode reset` restores the defaults and `/auto-review` shows the last call the classifier refused.
