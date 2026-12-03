//! `/terminal-setup`, as in Claude Code 2.1.330: makes Shift+Enter add a line on a terminal that
//! sends it as Enter. The terminals that report keys apart (kitty, Ghostty, WezTerm, iTerm2, foot,
//! Windows Terminal) need nothing; VS Code, Cursor, Windsurf, Zed and Alacritty get a key binding
//! that sends Alt+Enter, which adds a line here. Each file is backed up before it changes, and left
//! as it was when it cannot be read.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// What Shift+Enter sends once set up: Alt+Enter.
const ALT_ENTER: &str = "\u{1b}\r";

/// The terminal the session runs in, as far as `/terminal-setup` cares.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Host {
    /// Reports Shift+Enter apart already.
    Native(&'static str),
    /// VS Code or one of its forks, by name and by the folder of its settings.
    Editor(&'static str, &'static str),
    Zed,
    Alacritty,
    /// Apple Terminal: Option becomes the Meta key, which Alt+Enter and the Alt shortcuts need.
    AppleTerminal,
    /// tmux or screen: the terminal under it is the one to set up.
    Multiplexer,
    Unknown,
}

fn detect(var: &impl Fn(&str) -> Option<String>) -> Host {
    let program = var("TERM_PROGRAM").unwrap_or_default();
    let term = var("TERM").unwrap_or_default();
    let has = |name: &str| var(name).is_some_and(|value| !value.is_empty());
    if has("TMUX") || has("STY") {
        return Host::Multiplexer;
    }
    if program == "vscode" {
        let askpass = var("VSCODE_GIT_ASKPASS_MAIN")
            .unwrap_or_default()
            .to_ascii_lowercase();
        return if has("CURSOR_TRACE_ID") || askpass.contains("cursor") {
            Host::Editor("Cursor", "Cursor")
        } else if askpass.contains("windsurf") {
            Host::Editor("Windsurf", "Windsurf")
        } else {
            Host::Editor("VS Code", "Code")
        };
    }
    if program == "zed" || has("ZED_TERM") {
        return Host::Zed;
    }
    if term == "alacritty" || has("ALACRITTY_WINDOW_ID") || has("ALACRITTY_SOCKET") {
        return Host::Alacritty;
    }
    if program == "Apple_Terminal" {
        return Host::AppleTerminal;
    }
    match () {
        () if program == "iTerm.app" => Host::Native("iTerm2"),
        () if program == "ghostty" || term == "xterm-ghostty" => Host::Native("Ghostty"),
        () if program == "WezTerm" => Host::Native("WezTerm"),
        () if term == "xterm-kitty" || has("KITTY_WINDOW_ID") => Host::Native("kitty"),
        () if term.starts_with("foot") => Host::Native("foot"),
        () if has("WT_SESSION") => Host::Native("Windows Terminal"),
        () => Host::Unknown,
    }
}

/// Where an application keeps its settings: `~/.config` on Linux, `~/Library/Application
/// Support` on macOS.
fn config_dir(home: &Path) -> PathBuf {
    match cfg!(target_os = "macos") {
        true => home.join("Library/Application Support"),
        false => home.join(".config"),
    }
}

/// Sets Shift+Enter up for the terminal `var` describes, and says what it did.
///
/// # Errors
/// What went wrong, for the person: a file that cannot be read or written.
pub(crate) fn run(var: impl Fn(&str) -> Option<String>, home: &Path) -> Result<String, String> {
    match detect(&var) {
        Host::Native(name) => Ok(format!(
            "Shift+Enter is natively supported in {name}. No configuration needed. Just use Shift+Enter to add newlines."
        )),
        Host::Multiplexer => Ok("This command sets up Shift+Enter for multi-line prompts. You can already use backslash (\\) + return to add newlines.\nTo set up the shortcut (optional):\n1. Exit tmux/screen temporarily\n2. Run /terminal-setup directly in one of these terminals: VS Code, Cursor, Windsurf, Zed, Alacritty\n3. Return to tmux/screen - settings will persist".to_owned()),
        Host::Unknown => Err(format!(
            "Terminal setup can't run from {}. Shift+Enter works natively in kitty, Ghostty, WezTerm, iTerm2, foot and Windows Terminal; elsewhere type a backslash and press Enter, or press Ctrl+J, to add a newline.",
            var("TERM_PROGRAM").or_else(|| var("TERM")).unwrap_or_else(|| "your current terminal".to_owned())
        )),
        Host::AppleTerminal => apple_terminal_meta(),
        Host::Editor(name, folder) => {
            let path = config_dir(home).join(folder).join("User/keybindings.json");
            edit_json(&path, name, json!([]), |file| {
                let bindings = file.as_array_mut()?;
                let present = bindings.iter().any(|binding| {
                    binding["key"] == "shift+enter"
                        && binding["command"] == "workbench.action.terminal.sendSequence"
                });
                if !present {
                    bindings.push(json!({
                        "key": "shift+enter",
                        "command": "workbench.action.terminal.sendSequence",
                        "args": { "text": ALT_ENTER },
                        "when": "terminalFocus"
                    }));
                }
                Some(!present)
            })
        }
        Host::Zed => {
            let path = home.join(".config/zed/keymap.json");
            edit_json(&path, "Zed", json!([]), |file| {
                let bindings = file.as_array_mut()?;
                let present = bindings.iter().any(|block| {
                    block["context"] == "Terminal" && !block["bindings"]["shift-enter"].is_null()
                });
                if !present {
                    bindings.push(json!({
                        "context": "Terminal",
                        "bindings": { "shift-enter": ["terminal::SendText", ALT_ENTER] }
                    }));
                }
                Some(!present)
            })
        }
        Host::Alacritty => {
            let path = home.join(".config/alacritty/alacritty.toml");
            let text = read(&path)?.unwrap_or_default();
            if text.contains("mods = \"Shift\"") && text.contains("key = \"Return\"") {
                return Ok("Alacritty Shift+Enter key binding already configured".to_owned());
            }
            let binding = "\n[[keyboard.bindings]]\nkey = \"Return\"\nmods = \"Shift\"\nchars = \"\\u001B\\r\"\n";
            write(&path, &text, &format!("{text}{binding}"))?;
            Ok(format!(
                "Installed Alacritty Shift+Enter key binding in {}",
                path.display()
            ))
        }
    }
}

/// Turns on "Use Option as Meta key" in the default profile of Apple Terminal.
fn apple_terminal_meta() -> Result<String, String> {
    let output = |program: &str, args: &[&str]| -> Result<String, String> {
        let out = std::process::Command::new(program)
            .args(args)
            .output()
            .map_err(|error| format!("Could not run {program}: {error}"))?;
        match out.status.success() {
            true => Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned()),
            false => Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
        }
    };
    let profile = output(
        "defaults",
        &["read", "com.apple.Terminal", "Default Window Settings"],
    )?;
    let plist = std::env::var("HOME")
        .map(|home| format!("{home}/Library/Preferences/com.apple.Terminal.plist"))
        .map_err(|error| error.to_string())?;
    let key = format!(":'Window Settings':'{profile}':useOptionAsMetaKey");
    let buddy = "/usr/libexec/PlistBuddy";
    if output(buddy, &["-c", &format!("Print {key}"), &plist]).as_deref() == Ok("true") {
        return Ok("Apple Terminal already uses Option as the Meta key".to_owned());
    }
    let set = if output(buddy, &["-c", &format!("Set {key} true"), &plist]).is_ok() {
        Ok(())
    } else {
        output(buddy, &["-c", &format!("Add {key} bool true"), &plist]).map(drop)
    };
    set.map(|()| {
        format!("Enabled Option as the Meta key in the Apple Terminal profile {profile}. Restart Terminal for it to apply.")
    })
}

/// The text of `path`; `None` when there is no such file.
fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Couldn't read {}: {error}", path.display())),
    }
}

/// Writes `new` to `path`, after a copy of its `old` text when it had one.
fn write(path: &Path, old: &str, new: &str) -> Result<(), String> {
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(format!(
            "{} is a symbolic link, so it was left unchanged.",
            path.display()
        ));
    }
    if !old.is_empty() {
        let backup = path.with_extension(format!(
            "{}.bak",
            path.extension().and_then(|ext| ext.to_str()).unwrap_or("")
        ));
        std::fs::write(&backup, old)
            .map_err(|error| format!("Couldn't back up {}: {error}", path.display()))?;
    }
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, new))
        .map_err(|error| format!("Couldn't update {}: {error}", path.display()))
}

/// Edits the JSON file `path` of `name` with `change`, which says whether it added the binding;
/// `empty` stands for a file that does not exist yet.
fn edit_json(
    path: &Path,
    name: &str,
    empty: Value,
    change: impl FnOnce(&mut Value) -> Option<bool>,
) -> Result<String, String> {
    let old = read(path)?.unwrap_or_default();
    let mut file = match old.trim() {
        "" => empty,
        text => serde_json::from_str(text).map_err(|_| {
            format!(
                "Couldn't read your {name} key bindings ({}), so they were left unchanged.",
                path.display()
            )
        })?,
    };
    match change(&mut file) {
        None => Err(format!(
            "Your {name} key bindings aren't a readable list, so they were left unchanged."
        )),
        Some(false) => Ok(format!("{name} Shift+Enter key binding already configured")),
        Some(true) => {
            let text = serde_json::to_string_pretty(&file).map_err(|error| error.to_string())?;
            write(path, &old, &format!("{text}\n"))?;
            Ok(format!(
                "Installed {name} Shift+Enter key binding in {}",
                path.display()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn the_terminal_is_told_by_its_variables() {
        assert_eq!(
            detect(&vars(&[("TERM", "xterm-kitty")])),
            Host::Native("kitty")
        );
        assert_eq!(
            detect(&vars(&[
                ("TERM_PROGRAM", "vscode"),
                ("CURSOR_TRACE_ID", "x")
            ])),
            Host::Editor("Cursor", "Cursor")
        );
        assert_eq!(
            detect(&vars(&[("TMUX", "/tmp/t"), ("TERM", "xterm-kitty")])),
            Host::Multiplexer
        );
        assert_eq!(detect(&vars(&[("TERM", "xterm-256color")])), Host::Unknown);
    }

    #[test]
    fn vs_code_gets_the_binding_once_and_a_backup() {
        let home = tempfile::tempdir().unwrap();
        let path = config_dir(home.path()).join("Code/User/keybindings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"[{"key": "ctrl+k", "command": "x"}]"#).unwrap();
        let var = vars(&[("TERM_PROGRAM", "vscode")]);

        let said = run(&var, home.path()).unwrap();
        assert!(said.starts_with("Installed VS Code"), "{said}");
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file.as_array().unwrap().len(), 2);
        assert_eq!(file[1]["args"]["text"], ALT_ENTER);
        assert!(path.with_extension("json.bak").exists());

        assert_eq!(
            run(&var, home.path()).unwrap(),
            "VS Code Shift+Enter key binding already configured"
        );
    }
}
