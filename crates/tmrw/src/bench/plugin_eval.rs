//! `tmrw plugin eval`: the cases of a plugin (`evals/<case>/prompt.md` or `evals/<case>/case.yaml`)
//! run on the bench engine, once with the plugin (`--plugin-dir`) and once without, in throwaway
//! directories. The hosted publication of Claude Code is out of scope: `--no-publish` is implicit.

use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Args as ClapArgs;
use serde::Serialize;

use super::exec;
use super::harness::{self, Harness, Metrics};

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// The plugin directory, with its `evals/` folder
    pub dir: PathBuf,

    /// Only this case (repeatable)
    #[arg(long = "case", value_name = "NAME")]
    pub cases: Vec<String>,

    /// Accepted for Claude Code: nothing is published
    #[arg(long, hide = true)]
    pub no_publish: bool,

    /// Passed to the agent as `--model`
    #[arg(long)]
    pub model: Option<String>,

    /// Passed to the agent as `--max-turns`
    #[arg(long, value_name = "N")]
    pub max_turns: Option<u32>,

    /// Seconds allowed to each run
    #[arg(long, value_name = "SECONDS", default_value_t = 1800)]
    pub timeout: u64,

    /// The tmrw to run; this binary by default
    #[arg(long)]
    pub tmrw_bin: Option<String>,

    /// Where the results are written, next to those of the bench
    #[arg(long, default_value = "bench/results")]
    pub out: PathBuf,
}

struct Case {
    name: String,
    prompt: String,
    expectations: Vec<String>,
}

#[derive(Debug, Serialize)]
struct Run {
    with_plugin: bool,
    completed: bool,
    duration_ms: u64,
    metrics: Option<Metrics>,
    error: Option<String>,
    result: String,
}

#[derive(Debug, Serialize)]
struct Outcome {
    case: String,
    expectations: Vec<String>,
    with_plugin: Run,
    without_plugin: Run,
}

#[derive(Debug, Serialize)]
struct Results {
    plugin: String,
    model: Option<String>,
    cases: Vec<Outcome>,
}

/// The exit code of the command.
pub fn run(args: Args) -> Result<i32, String> {
    let results = collect(&args)?;
    output(&args, &results)?;
    let failed = results
        .cases
        .iter()
        .any(|outcome| !outcome.with_plugin.completed);
    Ok(i32::from(failed))
}

fn collect(args: &Args) -> Result<Results, String> {
    let dir = args
        .dir
        .canonicalize()
        .map_err(|error| format!("cannot read {}: {error}", args.dir.display()))?;
    let plugin = dir
        .file_name()
        .map_or_else(|| "plugin".into(), |n| n.to_string_lossy().into_owned());
    let cases: Vec<Case> = read_cases(&dir)?
        .into_iter()
        .filter(|case| args.cases.is_empty() || args.cases.contains(&case.name))
        .collect();
    if cases.is_empty() {
        return Err("no case matches".into());
    }
    let bin = match &args.tmrw_bin {
        Some(bin) => bin.clone(),
        None => std::env::current_exe()
            .map_err(|error| format!("cannot locate this binary, pass --tmrw-bin: {error}"))?
            .to_string_lossy()
            .into_owned(),
    };
    let mut outcomes = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        eprintln!("[{}/{}] case {}", index + 1, cases.len(), case.name);
        outcomes.push(Outcome {
            case: case.name.clone(),
            expectations: case.expectations.clone(),
            with_plugin: attempt(args, &bin, &dir, case, true),
            without_plugin: attempt(args, &bin, &dir, case, false),
        });
    }
    Ok(Results {
        plugin,
        model: args.model.clone(),
        cases: outcomes,
    })
}

fn read_cases(plugin: &Path) -> Result<Vec<Case>, String> {
    let evals = plugin.join("evals");
    let mut names: Vec<_> = std::fs::read_dir(&evals)
        .map_err(|error| format!("cannot read {}: {error}", evals.display()))?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut cases = Vec::new();
    for name in names {
        let folder = evals.join(&name);
        let case = if let Ok(text) = std::fs::read_to_string(folder.join("case.yaml")) {
            parse_yaml(&name, &text)
        } else if let Ok(prompt) = std::fs::read_to_string(folder.join("prompt.md")) {
            Case {
                name,
                prompt,
                expectations: Vec::new(),
            }
        } else {
            continue;
        };
        cases.push(case);
    }
    Ok(cases)
}

/// The two keys a case uses: `prompt` (a scalar or a `|` block) and `expectations` (a list).
fn parse_yaml(name: &str, text: &str) -> Case {
    let mut prompt = Vec::new();
    let mut expectations = Vec::new();
    let mut section = "";
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("prompt:") {
            section = "prompt";
            let rest = rest.trim();
            if !matches!(rest, "" | "|" | ">") {
                prompt.push(rest.trim_matches(|c| c == '"' || c == '\'').to_owned());
            }
        } else if line.starts_with("expectations:") {
            section = "expectations";
        } else if !line.starts_with(char::is_whitespace) && !line.starts_with('-') {
            section = "";
        } else if section == "prompt" {
            prompt.push(line.trim().to_owned());
        } else if section == "expectations" {
            if let Some(item) = line.trim().strip_prefix("- ") {
                expectations.push(
                    item.trim()
                        .trim_matches(|c| c == '"' || c == '\'')
                        .to_owned(),
                );
            }
        }
    }
    Case {
        name: name.to_owned(),
        prompt: prompt.join("\n"),
        expectations,
    }
}

fn attempt(args: &Args, bin: &str, plugin: &Path, case: &Case, with_plugin: bool) -> Run {
    let mut run = Run {
        with_plugin,
        completed: false,
        duration_ms: 0,
        metrics: None,
        error: None,
        result: String::new(),
    };
    if let Err(error) = execute(args, bin, plugin, case, &mut run) {
        run.error = Some(error);
    }
    run
}

fn execute(
    args: &Args,
    bin: &str,
    plugin: &Path,
    case: &Case,
    run: &mut Run,
) -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    exec::run(
        exec::git(&["init", "-q"]),
        dir.path(),
        None,
        Duration::from_secs(60),
    )?;
    let mut command = harness::command(bin, args.model.as_deref(), args.max_turns);
    if run.with_plugin {
        command.arg("--plugin-dir").arg(plugin);
    }
    let output = exec::run(
        command,
        dir.path(),
        Some(&case.prompt),
        Duration::from_secs(args.timeout),
    )?;
    run.duration_ms = output.wall.as_millis() as u64;
    run.metrics = Harness::Tmrw.read(&output.stdout, args.model.as_deref());
    run.result = output
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .rfind(|event| event["type"] == "result")
        .and_then(|event| event["result"].as_str().map(str::to_owned))
        .unwrap_or_default();
    run.completed = !output.timed_out && run.metrics.as_ref().is_some_and(|m| !m.is_error);
    if !run.completed {
        run.error = Some(if output.timed_out {
            format!("agent timed out after {}s", args.timeout)
        } else {
            "no successful result from the agent".into()
        });
    }
    Ok(())
}

fn output(args: &Args, results: &Results) -> Result<(), String> {
    println!("plugin {}", results.plugin);
    for outcome in &results.cases {
        let line = |run: &Run| {
            let cost = run.metrics.as_ref().map_or(0.0, |m| m.cost_usd);
            let turns = run.metrics.as_ref().map_or(0, |m| m.turns);
            format!(
                "{} ${cost:.4} {turns} turns {}ms",
                if run.completed { "ok " } else { "ERR" },
                run.duration_ms
            )
        };
        println!(
            "case {}: with {} | without {}",
            outcome.case,
            line(&outcome.with_plugin),
            line(&outcome.without_plugin)
        );
    }
    std::fs::create_dir_all(&args.out)
        .map_err(|error| format!("cannot create {}: {error}", args.out.display()))?;
    let path = args.out.join(format!("plugin-{}.json", results.plugin));
    let text = serde_json::to_string_pretty(results).map_err(|error| error.to_string())?;
    std::fs::write(&path, text).map_err(|error| format!("cannot write {}: {error}", path.display()))
}
