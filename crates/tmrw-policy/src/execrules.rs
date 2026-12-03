//! The `.rules` files of Codex's execpolicy: a subset of Starlark that holds `prefix_rule` calls.
//! A rule matches a command whose argv starts with its pattern; the strictest decision of the
//! rules that match wins (`forbidden`, then `prompt`, then `allow`).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::rule::Behavior;
use crate::units::{Subject, Unit};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RuleDecision {
    Allow,
    Prompt,
    Forbidden,
}

impl RuleDecision {
    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "allow" => Ok(Self::Allow),
            "prompt" => Ok(Self::Prompt),
            "forbidden" => Ok(Self::Forbidden),
            other => Err(format!(
                "decision must be allow, prompt or forbidden, not `{other}`"
            )),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Prompt => "prompt",
            Self::Forbidden => "forbidden",
        }
    }
}

/// One `prefix_rule`: each position of the pattern lists the words it accepts.
#[derive(Debug, Clone)]
pub struct PrefixRule {
    pattern: Vec<Vec<String>>,
    decision: RuleDecision,
    justification: Option<String>,
    origin: PathBuf,
}

impl PrefixRule {
    fn matches(&self, argv: &[String]) -> bool {
        argv.len() >= self.pattern.len()
            && self
                .pattern
                .iter()
                .zip(argv)
                .all(|(words, word)| words.contains(word))
    }

    fn reason(&self, tool: &str) -> String {
        let how = match self.decision {
            RuleDecision::Forbidden => "is forbidden by",
            _ => "needs approval from",
        };
        let because = self
            .justification
            .as_ref()
            .map_or_else(String::new, |why| format!(": {why}"));
        format!(
            "{tool} {how} a prefix_rule of {}{because}",
            self.origin.display()
        )
    }
}

/// The rules of every `.rules` file read.
#[derive(Debug, Clone, Default)]
pub struct ExecRules {
    rules: Vec<PrefixRule>,
}

impl ExecRules {
    /// The `*.rules` files of `dir`, by name.
    pub fn files_in(dir: &Path) -> Vec<PathBuf> {
        let mut files = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "rules"))
            .collect::<Vec<_>>();
        files.sort();
        files
    }

    /// Reads the rules of `file`.
    ///
    /// # Errors
    /// A message that names the file: unreadable, or not valid.
    pub fn read(&mut self, file: &Path) -> Result<(), String> {
        let text = std::fs::read_to_string(file)
            .map_err(|error| format!("cannot read {}: {error}", file.display()))?;
        self.parse(file, &text)
            .map_err(|error| format!("cannot use {}: {error}", file.display()))
    }

    /// Adds the rules of `text`, which `origin` names.
    ///
    /// # Errors
    /// What is wrong with the text; nothing of it is added.
    pub fn parse(&mut self, origin: &Path, text: &str) -> Result<(), String> {
        let rules = Parser::new(origin, text)?.rules()?;
        self.rules.extend(rules);
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    fn matching(&self, argv: &[String]) -> Vec<&PrefixRule> {
        self.rules
            .iter()
            .filter(|rule| rule.matches(argv))
            .collect()
    }

    /// `codex execpolicy check` for `argv`: the rules that match and the strictest decision.
    pub fn check(&self, argv: &[String]) -> Value {
        let matched = self.matching(argv);
        let rules = matched
            .iter()
            .map(|rule| {
                let mut found = json!({
                    "matchedPrefix": argv[..rule.pattern.len()],
                    "decision": rule.decision.name(),
                });
                if let Some(why) = &rule.justification {
                    found["justification"] = json!(why);
                }
                json!({ "prefixRuleMatch": found })
            })
            .collect::<Vec<_>>();
        let mut out = json!({ "matchedRules": rules });
        if let Some(decision) = matched.iter().map(|rule| rule.decision).max() {
            out["decision"] = json!(decision.name());
        }
        out
    }

    fn argv(unit: &Unit) -> Option<Vec<String>> {
        match &unit.subject {
            Subject::Command(command) if unit.tool == "Bash" => Some(command.words()),
            _ => None,
        }
    }

    /// The reason a deny (`forbidden`) or ask (`prompt`) rule covers `unit`.
    pub(crate) fn hit(&self, behavior: Behavior, unit: &Unit, tool: &str) -> Option<String> {
        let wanted = match behavior {
            Behavior::Deny => RuleDecision::Forbidden,
            Behavior::Ask => RuleDecision::Prompt,
            Behavior::Allow => return None,
        };
        let argv = Self::argv(unit)?;
        self.matching(&argv)
            .into_iter()
            .find(|rule| rule.decision == wanted)
            .map(|rule| rule.reason(tool))
    }

    /// Some `allow` rule covers `unit`; the deny and ask rules were asked first.
    pub(crate) fn allows(&self, unit: &Unit) -> bool {
        Self::argv(unit).is_some_and(|argv| {
            self.matching(&argv)
                .iter()
                .any(|rule| rule.decision == RuleDecision::Allow)
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Str(String),
    Open,
    Close,
    LBrack,
    RBrack,
    Comma,
    Equals,
}

#[derive(Debug, Clone)]
enum Literal {
    Str(String),
    List(Vec<Literal>),
    Name(String),
}

struct Parser<'a> {
    origin: &'a Path,
    tokens: Vec<Token>,
    at: usize,
}

impl<'a> Parser<'a> {
    fn new(origin: &'a Path, text: &str) -> Result<Self, String> {
        Ok(Self {
            origin,
            tokens: Self::lex(text)?,
            at: 0,
        })
    }

    fn lex(text: &str) -> Result<Vec<Token>, String> {
        let mut tokens = Vec::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                c if c.is_whitespace() => {}
                '#' => {
                    while chars.next_if(|c| *c != '\n').is_some() {}
                }
                '(' => tokens.push(Token::Open),
                ')' => tokens.push(Token::Close),
                '[' => tokens.push(Token::LBrack),
                ']' => tokens.push(Token::RBrack),
                ',' => tokens.push(Token::Comma),
                '=' => tokens.push(Token::Equals),
                '"' | '\'' => {
                    let mut word = String::new();
                    loop {
                        match chars.next() {
                            None | Some('\n') => return Err("unterminated string".into()),
                            Some(end) if end == c => break,
                            Some('\\') => word.push(match chars.next() {
                                Some('n') => '\n',
                                Some('t') => '\t',
                                Some(other) => other,
                                None => return Err("unterminated string".into()),
                            }),
                            Some(other) => word.push(other),
                        }
                    }
                    tokens.push(Token::Str(word));
                }
                c if c.is_alphabetic() || c == '_' => {
                    let mut word = c.to_string();
                    while let Some(next) = chars.next_if(|c| c.is_alphanumeric() || *c == '_') {
                        word.push(next);
                    }
                    tokens.push(Token::Ident(word));
                }
                other => return Err(format!("unexpected `{other}`")),
            }
        }
        Ok(tokens)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.at).cloned();
        self.at += 1;
        token
    }

    fn eat(&mut self, token: &Token) -> bool {
        let found = self.tokens.get(self.at) == Some(token);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, token: Token) -> Result<(), String> {
        match self.next() {
            Some(found) if found == token => Ok(()),
            found => Err(format!("expected {token:?}, found {found:?}")),
        }
    }

    fn rules(mut self) -> Result<Vec<PrefixRule>, String> {
        let mut rules = Vec::new();
        while self.at < self.tokens.len() {
            rules.push(self.call()?);
        }
        Ok(rules)
    }

    fn value(&mut self) -> Result<Literal, String> {
        match self.next() {
            Some(Token::Str(text)) => Ok(Literal::Str(text)),
            Some(Token::Ident(name)) => Ok(Literal::Name(name)),
            Some(Token::LBrack) => {
                let mut items = Vec::new();
                while !self.eat(&Token::RBrack) {
                    items.push(self.value()?);
                    if !self.eat(&Token::Comma) {
                        self.expect(Token::RBrack)?;
                        break;
                    }
                }
                Ok(Literal::List(items))
            }
            found => Err(format!("expected a value, found {found:?}")),
        }
    }

    fn call(&mut self) -> Result<PrefixRule, String> {
        match self.next() {
            Some(Token::Ident(name)) if name == "prefix_rule" => {}
            found => return Err(format!("expected prefix_rule(...), found {found:?}")),
        }
        self.expect(Token::Open)?;
        let mut arguments = Vec::new();
        while !self.eat(&Token::Close) {
            let Some(Token::Ident(name)) = self.next() else {
                return Err("prefix_rule takes keyword arguments".into());
            };
            self.expect(Token::Equals)?;
            arguments.push((name, self.value()?));
            if !self.eat(&Token::Comma) {
                self.expect(Token::Close)?;
                break;
            }
        }
        self.rule(arguments)
    }

    fn rule(&self, arguments: Vec<(String, Literal)>) -> Result<PrefixRule, String> {
        let (mut pattern, mut decision, mut justification) = (None, RuleDecision::Allow, None);
        let (mut matches, mut not_matches) = (Vec::new(), Vec::new());
        for (name, value) in arguments {
            match (name.as_str(), value) {
                ("pattern", Literal::List(items)) => pattern = Some(Self::pattern(items)?),
                ("decision", Literal::Str(text)) => decision = RuleDecision::parse(&text)?,
                ("justification", Literal::Str(text)) => justification = Some(text),
                ("justification", Literal::Name(none)) if none == "None" => {}
                ("match", Literal::List(items)) => matches = Self::examples(items)?,
                ("not_match", Literal::List(items)) => not_matches = Self::examples(items)?,
                (other, _) => return Err(format!("bad argument `{other}` of prefix_rule")),
            }
        }
        let pattern = pattern
            .filter(|pattern| !pattern.is_empty())
            .ok_or("prefix_rule needs a non-empty pattern")?;
        let rule = PrefixRule {
            pattern,
            decision,
            justification,
            origin: self.origin.to_path_buf(),
        };
        if let Some(example) = matches.iter().find(|example| !rule.matches(example)) {
            return Err(format!(
                "the rule should match `{}` and does not",
                example.join(" ")
            ));
        }
        if let Some(example) = not_matches.iter().find(|example| rule.matches(example)) {
            return Err(format!(
                "the rule should not match `{}` and does",
                example.join(" ")
            ));
        }
        Ok(rule)
    }

    fn pattern(items: Vec<Literal>) -> Result<Vec<Vec<String>>, String> {
        items
            .into_iter()
            .map(|item| match item {
                Literal::Str(word) => Ok(vec![word]),
                Literal::List(words) if !words.is_empty() => words
                    .into_iter()
                    .map(|word| match word {
                        Literal::Str(word) => Ok(word),
                        _ => Err("a pattern lists strings".to_owned()),
                    })
                    .collect(),
                _ => Err("a pattern holds strings and lists of strings".to_owned()),
            })
            .collect()
    }

    fn examples(items: Vec<Literal>) -> Result<Vec<Vec<String>>, String> {
        items
            .into_iter()
            .map(|item| match item {
                Literal::Str(text) => Ok(text.split_whitespace().map(str::to_owned).collect()),
                Literal::List(words) => words
                    .into_iter()
                    .map(|word| match word {
                        Literal::Str(word) => Ok(word),
                        _ => Err("an example lists strings".to_owned()),
                    })
                    .collect(),
                Literal::Name(_) => Err("an example is a string or a list of strings".to_owned()),
            })
            .collect()
    }
}
