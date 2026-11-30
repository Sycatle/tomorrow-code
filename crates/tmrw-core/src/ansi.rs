//! Removes terminal escape sequences from what tools return: they cost tokens and mean nothing to
//! the model. Colors, cursor moves, window titles and hyperlinks all go; text, newlines, tabs and
//! carriage returns stay.

use tmrw_provider::{ResultBlock, ToolContent};

const ESC: char = '\u{1b}';
const BEL: char = '\u{7}';
/// The 8-bit forms of CSI, OSC and ST that a UTF-8 string can carry as code points.
const C1_CSI: char = '\u{9b}';
const C1_OSC: char = '\u{9d}';
const C1_ST: char = '\u{9c}';

pub(crate) fn strip_content(content: ToolContent) -> ToolContent {
    match content {
        ToolContent::Text(text) => ToolContent::Text(clean(text)),
        ToolContent::Blocks(blocks) => ToolContent::Blocks(
            blocks
                .into_iter()
                .map(|block| match block {
                    ResultBlock::Text { text } => ResultBlock::Text { text: clean(text) },
                    other => other,
                })
                .collect(),
        ),
    }
}

/// `text`, as it is when it holds no escape.
fn clean(text: String) -> String {
    match may_hold_escape(&text) {
        true => strip(&text),
        false => text,
    }
}

/// Whether `text` may hold an escape: it has an ESC byte, or a byte that starts a U+0080 to
/// U+00BF character (the C1 forms are two bytes, `C2 9B` and `C2 9D`). The second one also starts
/// other characters, which the full pass keeps: this only has to never miss one.
fn may_hold_escape(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.contains(&0x1b) || bytes.contains(&0xc2)
}

/// `text` without CSI (`ESC [`), OSC (`ESC ]`), DCS, SOS, PM and APC strings, character-set
/// selections (`ESC ( B`) and two-character escapes (`ESC 7`). A string sequence ends at BEL, at ST
/// (`ESC \`) or at the end of its line, so that an unterminated one never swallows what follows.
pub(crate) fn strip(text: &str) -> String {
    if !may_hold_escape(text) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            C1_CSI => skip_csi(&mut chars),
            C1_OSC => skip_string(&mut chars),
            ESC => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    skip_csi(&mut chars);
                }
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    chars.next();
                    skip_string(&mut chars);
                }
                // `ESC` + intermediates (0x20-0x2F) + a final byte, as `ESC ( B`.
                Some('\u{20}'..='\u{2f}') => {
                    while chars
                        .next_if(|next| ('\u{20}'..='\u{2f}').contains(next))
                        .is_some()
                    {}
                    chars.next_if(|next| ('\u{30}'..='\u{7e}').contains(next));
                }
                Some('\u{30}'..='\u{7e}') => {
                    chars.next();
                }
                _ => {}
            },
            _ => out.push(ch),
        }
    }
    out
}

/// Parameters (0x30-0x3F), intermediates (0x20-0x2F), then one final byte (0x40-0x7E). A sequence
/// cut short by a character outside those ranges ends there, and the character stays.
fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars>) {
    while chars
        .next_if(|next| ('\u{20}'..='\u{3f}').contains(next))
        .is_some()
    {}
    chars.next_if(|next| ('\u{40}'..='\u{7e}').contains(next));
}

fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars>) {
    while let Some(next) = chars.peek().copied() {
        match next {
            BEL | C1_ST => {
                chars.next();
                return;
            }
            ESC => {
                chars.next();
                chars.next_if_eq(&'\\');
                return;
            }
            '\n' => return,
            _ => {
                chars.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_and_cursor_moves_go() {
        assert_eq!(strip("\x1b[1;31merror\x1b[0m: bad"), "error: bad");
        assert_eq!(strip("a\x1b[2K\x1b[1Gb\x1b[?25lc"), "abc");
        assert_eq!(strip("\x1b[38;2;1;2;3mx\x1b[m"), "x");
    }

    #[test]
    fn osc_titles_and_hyperlinks_go_with_either_terminator() {
        assert_eq!(strip("\x1b]0;title\x07text"), "text");
        assert_eq!(strip("\x1b]0;title\x1b\\text"), "text");
        assert_eq!(
            strip("\x1b]8;;https://example.test\x1b\\link\x1b]8;;\x1b\\"),
            "link"
        );
    }

    #[test]
    fn other_escapes_go() {
        assert_eq!(strip("\x1b(Bplain\x1b7\x1b8\x1b="), "plain");
        assert_eq!(strip("\x1bPq#0;2;0;0;0\x1b\\after"), "after");
        assert_eq!(strip("\u{9b}31mred\u{9b}0m \u{9d}0;t\u{7}ok"), "red ok");
    }

    #[test]
    fn text_newlines_tabs_and_carriage_returns_stay() {
        let text = "héllo\tworld\r\nline 2 ✓\n";
        assert_eq!(strip(text), text);
        assert_eq!(strip("50%\r\x1b[K100%\n"), "50%\r100%\n");
    }

    #[test]
    fn c1_controls_other_than_csi_and_osc_and_accents_come_out_unchanged() {
        // U+0080..U+00BF start with the byte C2, which sends the text through the full pass.
        let c1 = ('\u{80}'..='\u{bf}')
            .filter(|&ch| ch != C1_CSI && ch != C1_OSC)
            .collect::<String>();
        let text = format!("a{c1}é\u{a0}\u{9c}z");
        assert_eq!(strip(&text), text);
        assert_eq!(
            strip_content(ToolContent::Text(text.clone())),
            ToolContent::Text(text)
        );
        assert_eq!(strip("é"), "é");
        assert_eq!(
            strip_content(ToolContent::Text("é".into())),
            ToolContent::Text("é".into())
        );
    }

    #[test]
    fn a_truncated_sequence_never_eats_the_next_line() {
        assert_eq!(strip("a\x1b[31"), "a");
        assert_eq!(strip("a\x1b"), "a");
        assert_eq!(strip("a\x1b]0;unterminated\nnext"), "a\nnext");
        assert_eq!(strip("a\x1b[3\u{e9}"), "a\u{e9}");
    }

    #[test]
    fn blocks_are_cleaned_and_references_kept() {
        let content = ToolContent::Blocks(vec![
            ResultBlock::Text {
                text: "\x1b[1mx\x1b[0m".into(),
            },
            ResultBlock::ToolReference {
                tool_name: "mcp__a__b".into(),
            },
        ]);
        assert_eq!(
            strip_content(content),
            ToolContent::Blocks(vec![
                ResultBlock::Text { text: "x".into() },
                ResultBlock::ToolReference {
                    tool_name: "mcp__a__b".into()
                },
            ])
        );
    }
}
