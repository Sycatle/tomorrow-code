//! The colours of the screen. A theme is a palette of roles (what is dim, what went well, what
//! failed), and the view asks for the role, never for a colour. The colour-blind themes swap green
//! and red for blue and orange, which stay apart for the common kinds of colour blindness.

use std::path::{Path, PathBuf};

use ratatui::style::Color;
use serde_json::Value;

/// The colour an agent's `color` names, among Claude Code's: its name shows in it.
pub fn agent_color(name: &str) -> Option<Color> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "red" => Color::Red,
        "blue" => Color::Blue,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "purple" => Color::Magenta,
        "orange" => Color::Rgb(0xff, 0x99, 0x33),
        "pink" => Color::Rgb(0xff, 0x77, 0xbb),
        "cyan" => Color::Cyan,
        _ => return None,
    })
}

/// The theme the user picks in `theme` (`dark`, `light`, `dark-daltonized`, `light-daltonized`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Secondary text, borders, notices.
    pub dim: Color,
    /// A call or a command that went well, a line a diff added.
    pub ok: Color,
    /// A call or a command that failed, a line a diff removed.
    pub error: Color,
    pub warn: Color,
    /// The choice under the cursor, a hunk header.
    pub accent: Color,
    /// The suggestions under the input.
    pub hint: Color,
    /// An agent at work: the sign of the wait.
    pub working: Color,
    /// The background of a line a diff added.
    pub added: Color,
    /// The background of a line a diff removed.
    pub removed: Color,
    /// The mode that accepts the edits, in the footer.
    pub accept_edits: Color,
    /// Plan mode, in the footer.
    pub plan_mode: Color,
    /// The background of the element under the cursor of a list: the whole line, never a bar.
    pub selection: Color,
    /// The background of a code block and of the user's prompts.
    pub surface: Color,
    /// The `code` inside the text of an answer.
    pub code: Color,
    /// The code of the answers and of the edits is coloured with these roles: off with
    /// `syntaxHighlightingDisabled` or `CLAUDE_CODE_SYNTAX_HIGHLIGHT=0`, Ctrl+T in `/theme`.
    pub syntax: bool,
}

impl Default for Theme {
    fn default() -> Self {
        Self::DARK
    }
}

impl Theme {
    const DARK: Self = Self {
        dim: Color::DarkGray,
        ok: Color::Green,
        error: Color::Red,
        warn: Color::Yellow,
        accent: Color::Cyan,
        hint: Color::Gray,
        working: Color::Indexed(43),
        added: Color::Indexed(22),
        removed: Color::Indexed(52),
        accept_edits: Color::Indexed(141),
        plan_mode: Color::Indexed(66),
        selection: Color::Indexed(236),
        surface: Color::Indexed(235),
        code: Color::Indexed(180),
        syntax: true,
    };

    const LIGHT: Self = Self {
        dim: Color::DarkGray,
        ok: Color::Green,
        error: Color::Red,
        // Yellow is unreadable on a light background.
        warn: Color::Indexed(130),
        accent: Color::Blue,
        hint: Color::DarkGray,
        working: Color::Indexed(30),
        added: Color::Indexed(194),
        removed: Color::Indexed(224),
        accept_edits: Color::Indexed(93),
        plan_mode: Color::Indexed(23),
        selection: Color::Indexed(254),
        surface: Color::Indexed(255),
        code: Color::Indexed(94),
        syntax: true,
    };

    const DARK_DALTONIZED: Self = Self {
        ok: Color::Indexed(39),
        error: Color::Indexed(208),
        added: Color::Indexed(17),
        removed: Color::Indexed(94),
        ..Self::DARK
    };

    const LIGHT_DALTONIZED: Self = Self {
        ok: Color::Indexed(25),
        error: Color::Indexed(166),
        added: Color::Indexed(153),
        removed: Color::Indexed(223),
        ..Self::LIGHT
    };

    /// For those who need the roles further apart: brighter text, bright signals.
    const DARK_HIGH_CONTRAST: Self = Self {
        dim: Color::Gray,
        ok: Color::LightGreen,
        error: Color::LightRed,
        warn: Color::LightYellow,
        accent: Color::LightCyan,
        hint: Color::White,
        working: Color::LightCyan,
        added: Color::Indexed(28),
        removed: Color::Indexed(88),
        accept_edits: Color::LightMagenta,
        plan_mode: Color::LightBlue,
        selection: Color::Indexed(240),
        surface: Color::Indexed(237),
        code: Color::LightYellow,
        syntax: true,
    };

    const LIGHT_HIGH_CONTRAST: Self = Self {
        dim: Color::Black,
        ok: Color::Indexed(22),
        error: Color::Indexed(124),
        warn: Color::Indexed(94),
        accent: Color::Indexed(18),
        hint: Color::Black,
        working: Color::Indexed(23),
        added: Color::Indexed(157),
        removed: Color::Indexed(217),
        accept_edits: Color::Indexed(54),
        plan_mode: Color::Indexed(17),
        selection: Color::Indexed(250),
        surface: Color::Indexed(253),
        code: Color::Indexed(52),
        syntax: true,
    };

    /// The names `/theme` offers, `auto` first, as Claude Code lists its own.
    pub const NAMES: [&'static str; 7] = [
        "auto",
        "dark",
        "light",
        "dark-daltonized",
        "light-daltonized",
        "dark-high-contrast",
        "light-high-contrast",
    ];

    /// `auto`: the light theme on a terminal that says its background is light (`COLORFGBG`, as
    /// rxvt, Konsole and iTerm2 set it), else the dark one.
    pub fn auto(colorfgbg: Option<&str>) -> Self {
        let background = colorfgbg
            .and_then(|value| value.rsplit(';').next())
            .and_then(|bg| bg.trim().parse::<u8>().ok());
        match background {
            Some(7 | 9..=15) => Self::LIGHT,
            _ => Self::DARK,
        }
    }

    /// The theme called `name`, `auto` read from `colorfgbg`, a custom one from a file of `dirs`.
    pub fn resolve(name: &str, colorfgbg: Option<&str>, dirs: &[PathBuf]) -> Result<Self, String> {
        if name == "auto" {
            return Ok(Self::auto(colorfgbg));
        }
        if let Some(theme) = Self::named(name) {
            return Ok(theme);
        }
        let custom = name.strip_prefix("custom:").unwrap_or(name);
        match dirs
            .iter()
            .map(|dir| dir.join(format!("{custom}.json")))
            .find(|path| path.is_file())
        {
            Some(path) => Self::custom(&path),
            None => Err(format!("unknown theme `{name}`")),
        }
    }

    /// The custom themes of `dirs`: the name of each `<name>.json`, once.
    pub fn customs(dirs: &[PathBuf]) -> Vec<String> {
        let mut names: Vec<String> = dirs
            .iter()
            .filter_map(|dir| std::fs::read_dir(dir).ok())
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                (path.extension()? == "json")
                    .then(|| path.file_stem()?.to_str().map(str::to_owned))?
            })
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// A custom theme: `{ "base": "dark", "colors": { "ok": "#22cc88", "error": "red" } }`.
    /// `colors` names tmrw's roles or Claude Code's (`success`, `warning`, `subtle`,
    /// `suggestion`, `diffAdded`, `diffRemoved`, `autoAccept`, `planMode`…); a colour is a
    /// name, `#rrggbb` or an index of the palette.
    pub fn custom(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let value: Value =
            serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
        let base = value.get("base").and_then(Value::as_str).unwrap_or("dark");
        let mut theme = Self::named(base)
            .ok_or_else(|| format!("{}: unknown base theme `{base}`", path.display()))?;
        let Some(colors) = value.get("colors").and_then(Value::as_object) else {
            return Ok(theme);
        };
        for (role, color) in colors {
            let color = color
                .as_str()
                .and_then(parse_color)
                .or_else(|| {
                    color
                        .as_u64()
                        .and_then(|n| u8::try_from(n).ok())
                        .map(Color::Indexed)
                })
                .ok_or_else(|| format!("{}: `{role}` is not a colour", path.display()))?;
            let slot = match role.as_str() {
                "dim" | "subtle" | "inactive" => &mut theme.dim,
                "ok" | "success" => &mut theme.ok,
                "error" => &mut theme.error,
                "warn" | "warning" => &mut theme.warn,
                "accent" | "claude" | "permission" => &mut theme.accent,
                "hint" | "suggestion" => &mut theme.hint,
                "working" => &mut theme.working,
                "added" | "diffAdded" => &mut theme.added,
                "removed" | "diffRemoved" => &mut theme.removed,
                "accept_edits" | "autoAccept" => &mut theme.accept_edits,
                "plan_mode" | "planMode" => &mut theme.plan_mode,
                "selection" => &mut theme.selection,
                _ => continue,
            };
            *slot = color;
        }
        Ok(theme)
    }

    /// The theme called `name`: those of the `theme` setting, and the names Claude Code gives its
    /// own (`dark-ansi`, `light-ansi`, which are the dark and the light ones here, since every
    /// colour of these themes is a colour of the terminal's palette already).
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "dark" | "dark-ansi" => Self::DARK,
            "light" | "light-ansi" => Self::LIGHT,
            "dark-daltonized" => Self::DARK_DALTONIZED,
            "light-daltonized" => Self::LIGHT_DALTONIZED,
            "dark-high-contrast" => Self::DARK_HIGH_CONTRAST,
            "light-high-contrast" => Self::LIGHT_HIGH_CONTRAST,
            _ => return None,
        })
    }
}

/// `red`, `#ff8800`, `ansi:red`.
fn parse_color(text: &str) -> Option<Color> {
    let text = text.trim().trim_start_matches("ansi:");
    if let Some(hex) = text.strip_prefix('#')
        && hex.len() == 6
    {
        let n = u32::from_str_radix(hex, 16).ok()?;
        let [_, r, g, b] = n.to_be_bytes();
        return Some(Color::Rgb(r, g, b));
    }
    text.parse().ok()
}

/// The file of the custom theme `name` in `dir`, created from the theme it starts from when
/// there is none yet, for `/theme edit` to open.
pub fn custom_file(dir: &Path, name: &str, base: &str) -> std::io::Result<PathBuf> {
    let path = dir.join(format!("{name}.json"));
    if !path.exists() {
        std::fs::create_dir_all(dir)?;
        let template = serde_json::json!({
            "base": base,
            "colors": {
                "ok": "green",
                "error": "red",
                "warn": "yellow",
                "accent": "cyan",
                "dim": "darkgray",
            },
        });
        std::fs::write(&path, serde_json::to_string_pretty(&template)? + "\n")?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_themes_have_their_names_and_the_default_is_dark() {
        assert_eq!(Theme::default(), Theme::named("dark").unwrap());
        for name in ["dark", "light", "dark-daltonized", "light-daltonized"] {
            assert!(Theme::named(name).is_some(), "{name}");
        }
        assert_eq!(Theme::named("light-ansi"), Theme::named("light"));
        assert_eq!(Theme::named("neon"), None);
    }

    #[test]
    fn auto_follows_the_background_the_terminal_tells() {
        assert_eq!(Theme::auto(Some("0;15")), Theme::LIGHT);
        assert_eq!(Theme::auto(Some("15;0")), Theme::DARK);
        assert_eq!(Theme::auto(None), Theme::DARK);
    }

    #[test]
    fn a_custom_theme_overrides_the_roles_of_its_base() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mine.json"),
            r##"{ "base": "light", "colors": { "success": "#010203", "error": 9 } }"##,
        )
        .unwrap();
        let dirs = [dir.path().to_path_buf()];
        let theme = Theme::resolve("mine", None, &dirs).unwrap();
        assert_eq!(theme.ok, Color::Rgb(1, 2, 3));
        assert_eq!(theme.error, Color::Indexed(9));
        assert_eq!(theme.accent, Theme::LIGHT.accent);
        assert_eq!(Theme::customs(&dirs), ["mine"]);
    }

    #[test]
    fn the_colour_blind_themes_do_not_use_green_and_red() {
        for name in ["dark-daltonized", "light-daltonized"] {
            let theme = Theme::named(name).unwrap();
            for color in [theme.ok, theme.error] {
                assert!(!matches!(color, Color::Green | Color::Red), "{name}");
            }
            assert_ne!(theme.ok, theme.error);
        }
        assert_ne!(Theme::named("light"), Theme::named("dark"));
    }
}
