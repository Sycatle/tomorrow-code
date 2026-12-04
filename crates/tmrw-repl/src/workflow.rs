//! Workflow scripts (P4-4d): plain JavaScript in a QuickJS context of its own, with `agent()`,
//! `parallel()`, `pipeline()`, `phase()` and `args`. `agent()` reaches an [`AgentRunner`]; the
//! script has no file system, no network, no clock and no randomness.

use futures::future::BoxFuture;
use rquickjs::{Context, Runtime};
use serde_json::{Value, json};

use crate::engine::Repl;
use crate::host::{CallOutcome, ToolHost};
use crate::output::EvalOutput;
use crate::script::Script;
use crate::stop::StopSignal;

const PRELUDE: &str = include_str!("workflow_prelude.js");
const META_HEAD: &str = "export const meta";
/// The longest a workflow script's own running time may be, tool calls apart.
const TIMEOUT_MS: u64 = 600_000;

const PLAIN_JS: &str = "Workflow scripts must be plain JavaScript (no TypeScript, no type annotations, no JSX). \
                        See the workflow-authoring skill.";

/// What runs the agents a script starts, and hears of its phases.
pub trait AgentRunner: Sync {
    /// One `agent({...})` call: its options as the script gave them, its result or its error.
    fn agent(&self, options: Value) -> BoxFuture<'_, Result<Value, String>>;

    /// A `phase('Title')` entered by the script.
    fn phase(&self, title: String);
}

/// The `export const meta = { name, description, phases }` block of a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowMeta {
    pub name: String,
    pub description: String,
    pub phases: Vec<String>,
}

/// A checked workflow script, ready to run.
#[derive(Debug, Clone)]
pub struct Workflow {
    meta: WorkflowMeta,
    code: String,
}

impl Workflow {
    /// Refuses what a workflow script may not hold, and reads its `meta` block.
    pub fn parse(source: &str) -> Result<Self, String> {
        if source
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err("Workflow scripts cannot contain control characters.".to_owned());
        }
        if Self::has_call(source, "import") {
            return Err("import() is not available in workflow scripts: they have no modules, no file system and no network. Everything goes through agent().".to_owned());
        }
        if Self::has_word_pair(source, "await", "using") {
            return Err("`await using` is not available in workflow scripts.".to_owned());
        }
        let at = source.find(META_HEAD).ok_or(
            "A workflow script starts with `export const meta = { name, description, phases }`.",
        )?;
        let literal_start = source[at + META_HEAD.len()..]
            .trim_start()
            .strip_prefix('=')
            .map(|rest| source.len() - rest.len())
            .ok_or("`export const meta` must be assigned an object literal.")?;
        let literal_end = Self::literal_end(source, literal_start)?;
        let meta = Self::read_meta(&source[literal_start..literal_end])?;
        // The body runs in an async function, as in Claude Code: its `return` is the result.
        let code = format!(
            "await (async () => {{\n{}{}\n}})()",
            &source[..at],
            &source[at + "export ".len()..]
        );
        Ok(Self { meta, code })
    }

    pub fn meta(&self) -> &WorkflowMeta {
        &self.meta
    }

    /// Runs the script with `args` as its global. `agent()` goes to `runner`.
    pub async fn run(
        &self,
        args: &Value,
        runner: &dyn AgentRunner,
        stop: &StopSignal,
    ) -> Result<EvalOutput, String> {
        let mut repl = Repl::new().map_err(|e| e.to_string())?;
        repl.define(PRELUDE)?;
        repl.define(&format!("globalThis.args = {args};"))?;
        let script = Script::new(self.code.clone(), Some(TIMEOUT_MS));
        let mut output = repl.eval(&script, &Host(runner), stop).await;
        if let Some(error) = output.error().filter(|e| e.starts_with("SyntaxError")) {
            output = output.clone().failed(format!("{PLAIN_JS}\n{error}"));
        }
        Ok(output)
    }

    fn has_call(source: &str, word: &str) -> bool {
        source.match_indices(word).any(|(i, _)| {
            let before = source[..i].chars().next_back();
            before.is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '.')))
                && source[i + word.len()..].trim_start().starts_with('(')
        })
    }

    fn has_word_pair(source: &str, first: &str, second: &str) -> bool {
        let mut words = source.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$')));
        let mut previous = "";
        words.any(|word| {
            let hit = previous == first && word == second;
            if !word.is_empty() {
                previous = word;
            }
            hit
        })
    }

    /// The index after the `{...}` that starts at `from` (after the `=`), strings skipped.
    fn literal_end(source: &str, from: usize) -> Result<usize, String> {
        let bytes = source.as_bytes();
        let mut i = from;
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        if bytes.get(i) != Some(&b'{') {
            return Err("`export const meta` must be assigned an object literal.".to_owned());
        }
        let (mut depth, mut quote) = (0usize, None);
        while let Some(&b) = bytes.get(i) {
            match (quote, b) {
                (Some(_), b'\\') => i += 1,
                (Some(q), b) if b == q => quote = None,
                (Some(_), _) => {}
                (None, b'\'' | b'"' | b'`') => quote = Some(b),
                (None, b'{') => depth += 1,
                (None, b'}') => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(i + 1);
                    }
                }
                _ => {}
            }
            i += 1;
        }
        Err("The `meta` object literal is never closed.".to_owned())
    }

    /// The literal evaluated in a context of its own, away from any script global.
    fn read_meta(literal: &str) -> Result<WorkflowMeta, String> {
        let invalid = |why: &str| format!("`meta` must be a pure object literal: {why}");
        let runtime = Runtime::new().map_err(|e| e.to_string())?;
        let context = Context::full(&runtime).map_err(|e| e.to_string())?;
        let text: String = context
            .with(|ctx| ctx.eval(format!("JSON.stringify(({literal}))")))
            .map_err(|e| invalid(&e.to_string()))?;
        let meta: Value = serde_json::from_str(&text).map_err(|e| invalid(&e.to_string()))?;
        let field = |key: &str| meta.get(key).and_then(Value::as_str).map(str::to_owned);
        let phases = match meta.get("phases") {
            None => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|p| {
                    p.as_str()
                        .or_else(|| p.get("title").and_then(Value::as_str))
                        .map(str::to_owned)
                        .ok_or_else(|| invalid("`phases` holds strings"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(invalid("`phases` is an array")),
        };
        Ok(WorkflowMeta {
            name: field("name").ok_or_else(|| invalid("`name` is a string"))?,
            description: field("description")
                .ok_or_else(|| invalid("`description` is a string"))?,
            phases,
        })
    }
}

/// The tools a workflow script sees: `agent` and the `phase` marker.
struct Host<'a>(&'a dyn AgentRunner);

impl ToolHost for Host<'_> {
    fn globals(&self) -> Vec<String> {
        vec!["agent".to_owned(), "__phase".to_owned()]
    }

    fn call(&self, name: String, input: Value) -> BoxFuture<'_, CallOutcome> {
        Box::pin(async move {
            if name == "__phase" {
                let title = input["title"].as_str().unwrap_or_default().to_owned();
                self.0.phase(title);
                return CallOutcome::Returned(json!(null));
            }
            match self.0.agent(input).await {
                Ok(value) => CallOutcome::Returned(value),
                Err(error) => CallOutcome::Failed(error),
            }
        })
    }
}
