Set up the status line of this terminal: {request}

The status line is a command that gets the session as JSON on its standard input and prints one line; its first line shows at the bottom of the screen. It is the `statusLine` setting of `~/.claude/settings.json`:

```json
{
  "statusLine": {
    "type": "command",
    "command": "~/.claude/statusline-command.sh",
    "padding": 0,
    "refreshInterval": 5
  }
}
```

`padding` (optional) is the number of spaces before the line; `refreshInterval` (optional) runs the command again every that many seconds while nothing changes.

The JSON on its standard input:

```json
{
  "session_id": "string",
  "cwd": "string",
  "model": { "id": "string", "display_name": "string" },
  "workspace": { "current_dir": "string", "project_dir": "string" },
  "version": "string",
  "output_style": { "name": "string" },
  "permission_mode": "string",
  "cost": { "total_cost_usd": 0, "total_duration_ms": 0 },
  "context_window": {
    "context_window_size": 0,
    "total_input_tokens": 0,
    "total_output_tokens": 0,
    "used_tokens": 0,
    "used_percentage": 0
  },
  "vim": { "mode": "INSERT" }
}
```

`vim` is there only while vim mode is on.

How to proceed:
1. When the request is to follow the shell's prompt, read the shell's configuration in this order: `~/.zshrc`, `~/.bashrc`, `~/.bash_profile`, `~/.profile`, and take its `PS1`. Translate its escapes into shell commands (`\u` is `$(whoami)`, `\h` is `$(hostname -s)`, `\w` is the current directory, `\W` its last part, `\$` is `$`, and so on), and use `cwd` from the JSON rather than the process' own directory. Keep the colours (ANSI codes); drop a trailing `$` or `>`.
2. A command longer than one line goes into a script, `~/.claude/statusline-command.sh`, made executable; it reads the JSON with `jq` (or another tool the machine has).
3. Edit `~/.claude/settings.json` to set `statusLine`, keeping every other setting. Create the file if it does not exist.
4. Tell the person what the line shows, the file you wrote, and that a later change goes through the same setting. Note that a `statusLine` of tmrw's own settings (`tmrw.jsonc`) wins over this one.

Only read files under the home folder, and only edit `~/.claude/settings.json` and the script.
