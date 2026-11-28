//! `tmrw.jsonc`, Claude Code surfaces, `opencode.json`, `tomorrow.*` fields (ADR 0005, 0006).

use std::path::{Path, PathBuf};

pub const DEFAULT_MODEL: &str = "claude-sonnet-4-5";

/// `TMRW_MODEL` when set and not empty, else [`DEFAULT_MODEL`]. `--model` overrides both.
pub fn default_model() -> String {
    std::env::var("TMRW_MODEL")
        .ok()
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.into())
}

/// `$XDG_DATA_HOME/tmrw`, or `~/.local/share/tmrw`: where the login and the journal live.
pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local")
                .join("share")
        })
        .join("tmrw")
}

pub fn journal_path() -> PathBuf {
    data_dir().join("journal.db")
}

/// `$XDG_CONFIG_HOME/tmrw`, or `~/.config/tmrw`: the user's `tmrw.jsonc` and the account registry.
pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        })
        .join("tmrw")
}

/// The registry of named accounts (0600). It holds no token, only where each account's tokens are.
pub fn accounts_path() -> PathBuf {
    config_dir().join("accounts.json")
}

/// Where `tmrw login --account <name>` keeps the tokens it obtained.
pub fn accounts_dir() -> PathBuf {
    data_dir().join("accounts")
}

/// The account `tmrw.jsonc` chooses: the `account` of the nearest project file, from `cwd` up,
/// else the one of the user file in `user_dir`. `--account` overrides both; with none, the
/// provider's default account applies.
pub fn account(cwd: &Path, user_dir: &Path) -> Result<Option<String>, String> {
    let project = cwd
        .ancestors()
        .map(|dir| dir.join(FILE))
        .find(|file| file.is_file());
    for file in project.into_iter().chain([user_dir.join(FILE)]) {
        if let Some(account) = read_account(&file)? {
            return Ok(Some(account));
        }
    }
    Ok(None)
}

const FILE: &str = "tmrw.jsonc";

/// A missing file chooses nothing; an unreadable or malformed one is an error, not a silent
/// fallback to another account.
fn read_account(file: &Path) -> Result<Option<String>, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read {}: {error}", file.display())),
    };
    let config: serde_json::Value = serde_json::from_str(&strip_jsonc(&text))
        .map_err(|error| format!("{} is not valid JSONC: {error}", file.display()))?;
    match &config["account"] {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(name) if !name.is_empty() => Ok(Some(name.clone())),
        _ => Err(format!(
            "{}: `account` must be the name of an account",
            file.display()
        )),
    }
}

/// Removes `//` and `/* */` comments and the commas before a closing bracket, outside strings.
fn strip_jsonc(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < chars.len() {
        let ch = chars[at];
        at += 1;
        match (ch, chars.get(at)) {
            ('"', _) => {
                out.push(ch);
                while at < chars.len() {
                    let inner = chars[at];
                    out.push(inner);
                    at += 1;
                    if inner == '\\' && at < chars.len() {
                        out.push(chars[at]);
                        at += 1;
                    } else if inner == '"' {
                        break;
                    }
                }
            }
            ('/', Some('/')) => {
                while at < chars.len() && chars[at] != '\n' {
                    at += 1;
                }
            }
            ('/', Some('*')) => {
                at += 1;
                while at + 1 < chars.len() && !(chars[at] == '*' && chars[at + 1] == '/') {
                    at += 1;
                }
                at += 2;
                out.push(' ');
            }
            _ => out.push(ch),
        }
    }
    drop_trailing_commas(&out)
}

fn drop_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for (at, &ch) in chars.iter().enumerate() {
        if in_string {
            in_string = !(ch == '"' && !escaped);
            escaped = ch == '\\' && !escaped;
        } else if ch == '"' {
            in_string = true;
        } else if ch == ','
            && chars[at + 1..]
                .iter()
                .find(|next| !next.is_whitespace())
                .is_some_and(|next| matches!(next, '}' | ']'))
        {
            continue;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, text: &str) {
        std::fs::write(dir.join(FILE), text).unwrap();
    }

    #[test]
    fn comments_and_trailing_commas_are_dropped_but_not_inside_strings() {
        let text = r#"{
            // the account
            "account": "ultra", /* block */
            "note": "a // b, /* c */ \" d",
            "list": [1, 2,],
        }"#;
        let value: serde_json::Value = serde_json::from_str(&strip_jsonc(text)).unwrap();
        assert_eq!(value["account"], "ultra");
        assert_eq!(value["note"], "a // b, /* c */ \" d");
        assert_eq!(value["list"], serde_json::json!([1, 2]));
    }

    #[test]
    fn the_project_account_wins_over_the_user_account() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let nested = project.path().join("src/deep");
        std::fs::create_dir_all(&nested).unwrap();

        assert_eq!(account(&nested, user.path()), Ok(None));
        write(user.path(), r#"{ "account": "max" } // user"#);
        assert_eq!(account(&nested, user.path()), Ok(Some("max".into())));
        write(project.path(), r#"{ "account": "ultra", }"#);
        assert_eq!(account(&nested, user.path()), Ok(Some("ultra".into())));
        // A project file without `account` leaves the choice to the user file.
        write(project.path(), r#"{ "other": 1 }"#);
        assert_eq!(account(&nested, user.path()), Ok(Some("max".into())));
    }

    #[test]
    fn a_broken_file_is_an_error_not_a_fallback() {
        let user = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write(cwd.path(), "{ nope");
        assert!(
            account(cwd.path(), user.path())
                .unwrap_err()
                .contains("not valid JSONC")
        );
        write(cwd.path(), r#"{ "account": 3 }"#);
        assert!(
            account(cwd.path(), user.path())
                .unwrap_err()
                .contains("must be the name")
        );
    }
}
