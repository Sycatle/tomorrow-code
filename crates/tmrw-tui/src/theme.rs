//! The colours of the screen. A theme is a palette of roles (what is dim, what went well, what
//! failed), and the view asks for the role, never for a colour. The colour-blind themes swap green
//! and red for blue and orange, which stay apart for the common kinds of colour blindness.

use ratatui::style::Color;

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

    /// The theme called `name`: those of the `theme` setting, and the names Claude Code gives its
    /// own (`dark-ansi`, `light-ansi`, which are the dark and the light ones here, since every
    /// colour of these themes is a colour of the terminal's palette already).
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "dark" | "dark-ansi" => Self::DARK,
            "light" | "light-ansi" => Self::LIGHT,
            "dark-daltonized" => Self::DARK_DALTONIZED,
            "light-daltonized" => Self::LIGHT_DALTONIZED,
            _ => return None,
        })
    }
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
