//! The read-only commands Claude Code 2.1.330 knows by name rather than by their flags: `ls`,
//! `cat` and the other text tools, `echo`, `printf`, `cd`, `find`, `jq`...

use super::Operands;
use super::flags::is_flag;

/// What the names tell about a command.
pub(super) enum Known {
    /// It only reads; its operands, and whether they name files.
    Reads(Operands, Vec<String>),
    /// A name this table knows, used in a way that may change something.
    Writes,
    /// A name this table does not know: the table of flags decides.
    Unknown,
}

/// Run with any argument, they read the files they are given and print.
const READ_FILES: [&str; 25] = [
    "cat", "head", "tail", "wc", "stat", "strings", "hexdump", "od", "nl", "du", "realpath", "cut",
    "paste", "column", "tac", "rev", "fold", "expand", "unexpand", "fmt", "comm", "cmp",
    "readlink", "diff", "tsort",
];

/// Run with any argument, they print what the system or their arguments say.
const PRINT_TEXT: [&str; 19] = [
    "cal", "uptime", "id", "uname", "free", "df", "locale", "groups", "nproc", "basename",
    "dirname", "tr", "true", "false", "sleep", "type", "expr", "seq", "numfmt",
];

/// Commands that are read-only only without arguments.
const BARE: [&str; 3] = ["pwd", "whoami", "alias"];

/// Exact commands.
const EXACT: [&[&str]; 7] = [
    &["claude", "-h"],
    &["claude", "--help"],
    &["node", "-v"],
    &["node", "--version"],
    &["python", "--version"],
    &["python3", "--version"],
    &["ip", "addr"],
];

/// `find` primaries that delete, run a command or write a file.
const FIND_ACTIONS: [&str; 11] = [
    "-delete",
    "-rm",
    "-exec",
    "-execdir",
    "-ok",
    "-okdir",
    "-fprint",
    "-fprint0",
    "-fls",
    "-fprintf",
    "-files0-from",
];

pub(super) fn recognize(text: &str, argv: &[String]) -> Known {
    let program = argv[0].as_str();
    let reads = |kind| Known::Reads(kind, operands(&argv[1..]));
    let verdict = |passes: bool, kind| match passes {
        true => reads(kind),
        false => Known::Writes,
    };
    if BARE.contains(&program) {
        return verdict(argv.len() == 1, Operands::Text);
    }
    if EXACT.iter().any(|exact| exact.iter().eq(argv.iter())) {
        return reads(Operands::Text);
    }
    match program {
        _ if READ_FILES.contains(&program) => {
            verdict(plain(text) && !follows_links(&argv[1..]), Operands::Paths)
        }
        _ if PRINT_TEXT.contains(&program) => verdict(plain(text), Operands::Text),
        "ls" => verdict(plain(text) && !follows_links(&argv[1..]), Operands::Paths),
        "echo" => reads(Operands::Text),
        "printf" => verdict(printf_passes(&argv[1..]), Operands::Text),
        "cd" => verdict(argv.len() <= 2, Operands::Paths),
        "find" => verdict(find_passes(text, &argv[1..]), Operands::Paths),
        "history" => verdict(
            argv.len() == 1 || (argv.len() == 2 && is_number(&argv[1])),
            Operands::Text,
        ),
        "arch" => verdict(
            argv.len() == 1 || (argv.len() == 2 && matches!(argv[1].as_str(), "-h" | "--help")),
            Operands::Text,
        ),
        "ifconfig" => verdict(
            argv.len() == 1
                || (argv.len() == 2
                    && argv[1].starts_with(|c: char| c.is_ascii_alphabetic())
                    && argv[1]
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')),
            Operands::Text,
        ),
        "jq" => verdict(jq_passes(&argv[1..]), Operands::Paths),
        _ => Known::Unknown,
    }
}

/// The words that may name files: the operands, and the values given to flags with `=`.
fn operands(args: &[String]) -> Vec<String> {
    args.iter()
        .filter_map(|arg| match is_flag(arg) {
            true => arg.split_once('=').map(|(_, value)| value.to_owned()),
            false => Some(arg.clone()),
        })
        .collect()
}

/// No shell character in the text, quoted or not: Claude Code matches these commands on text.
fn plain(text: &str) -> bool {
    !text.contains(['<', '>', '(', ')', '$', '`', '|', '{', '}', '&', ';'])
}

fn is_number(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit())
}

fn find_passes(text: &str, args: &[String]) -> bool {
    !text.contains(['<', '>', '$', '`', '|', '{', '}', '&', ';'])
        && !args.iter().any(|arg| {
            FIND_ACTIONS.contains(&arg.as_str()) || matches!(arg.as_str(), "-L" | "-follow")
        })
}

/// A flag that follows symbolic links (`-L`, `--dereference`): a link inside the working
/// directories would lead the command out of them.
fn follows_links(args: &[String]) -> bool {
    args.iter().any(|arg| {
        arg.starts_with("--dereference")
            || arg
                .strip_prefix('-')
                .is_some_and(|letters| !letters.starts_with('-') && letters.contains('L'))
    })
}

/// `jq` with no program file, module path, environment or `system`.
fn jq_passes(args: &[String]) -> bool {
    let reads_a_file = |arg: &str| {
        let short = arg
            .strip_prefix('-')
            .filter(|rest| !rest.starts_with('-'))
            .is_some_and(|letters| {
                letters
                    .trim_start_matches(|c: char| c.is_ascii_alphabetic() && c != 'f' && c != 'L')
                    .starts_with(['f', 'L'])
            });
        let long = [
            "--from-file",
            "--rawfile",
            "--slurpfile",
            "--argfile",
            "--run-tests",
            "--library-path",
        ]
        .iter()
        .any(|flag| arg.starts_with(flag));
        short || long
    };
    let names_the_environment = |arg: &str| {
        arg.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|word| matches!(word, "env" | "include" | "import" | "ENV" | "system"))
    };
    !args
        .iter()
        .any(|arg| reads_a_file(arg) || names_the_environment(arg))
}

/// `printf` with no option (`-v` assigns a variable) and, when its format converts numbers or
/// takes a width from an argument, numbers only for arguments.
fn printf_passes(args: &[String]) -> bool {
    if args
        .first()
        .is_some_and(|first| first.starts_with('-') && first != "--")
    {
        return false;
    }
    let at = usize::from(args.first().is_some_and(|first| first == "--"));
    let format = args.get(at).map_or("", String::as_str).replace("%%", "");
    if format.contains("\\u") || format.contains("\\U") {
        return false;
    }
    let Some(simple) = simple_conversions(&format) else {
        return false;
    };
    simple || args.iter().skip(at + 1).all(|arg| is_numeric_literal(arg))
}

/// A number as `printf` reads it: `-12`, `0x1f`, `16#ff`, `1.5e3`.
fn is_numeric_literal(word: &str) -> bool {
    let unsigned = word.strip_prefix(['-', '+']).unwrap_or(word);
    let all = |text: &str, ok: fn(&u8) -> bool| !text.is_empty() && text.as_bytes().iter().all(ok);
    if let Some(hex) = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))
    {
        return all(hex, u8::is_ascii_hexdigit);
    }
    if let Some((radix, digits)) = unsigned.split_once('#') {
        return all(radix, u8::is_ascii_digit) && all(digits, u8::is_ascii_alphanumeric);
    }
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (unsigned, None),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or(("", mantissa));
    let whole_ok = whole.is_empty() || all(whole, u8::is_ascii_digit);
    let exponent_ok = exponent.is_none_or(|exponent| {
        all(
            exponent.strip_prefix(['-', '+']).unwrap_or(exponent),
            u8::is_ascii_digit,
        )
    });
    whole_ok && all(fraction, u8::is_ascii_digit) && exponent_ok
}

/// Whether every conversion of `format` prints a string as it is (`%s`, `%-10s`); `None` when
/// one escapes to an octal or hexadecimal byte.
fn simple_conversions(format: &str) -> Option<bool> {
    let mut simple = true;
    let mut rest = format;
    while let Some(at) = rest.find('%') {
        let spec = rest[at + 1..].trim_start_matches(['-', '+', ' ', '0', '#', '\'']);
        let after_width = spec.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
        let star =
            spec.len() != after_width.len() && spec.contains('*') || after_width.starts_with('*');
        let conversion = after_width.trim_start_matches(['l', 'L', 'h', 'q', 'j', 'z', 'Z', 't']);
        if conversion.starts_with('\\') {
            return None;
        }
        if star || !conversion.starts_with(['s', 'c', 'q', 'b']) {
            simple = false;
        }
        rest = &rest[at + 1..];
    }
    Some(simple)
}
