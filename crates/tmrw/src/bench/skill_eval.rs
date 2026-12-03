//! `tmrw skill eval`: the evals of a skill (`evals/evals.json` of the skill-creator) run on the
//! bench engine, once with the skill and once without, in throwaway directories.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Args as ClapArgs;
use serde::{Deserialize, Serialize};

use super::exec;
use super::harness::{self, Harness, Metrics};

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// The skill directory: `SKILL.md` and `evals/evals.json`
    pub skill: PathBuf,

    /// Only these eval ids, comma-separated
    #[arg(long, value_delimiter = ',')]
    pub evals: Vec<String>,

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

#[derive(Debug, Deserialize)]
struct EvalFile {
    #[serde(default)]
    skill_name: Option<String>,
    evals: Vec<Eval>,
}

#[derive(Debug, Deserialize)]
struct Eval {
    id: serde_json::Value,
    prompt: String,
    #[serde(default)]
    expected_output: String,
    /// Input files, relative to the skill directory, copied into the run directory.
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    expectations: Vec<String>,
}

impl Eval {
    fn id(&self) -> String {
        match &self.id {
            serde_json::Value::String(id) => id.clone(),
            other => other.to_string(),
        }
    }
}

#[derive(Debug, Serialize)]
struct Run {
    with_skill: bool,
    /// The agent finished without error.
    completed: bool,
    duration_ms: u64,
    metrics: Option<Metrics>,
    error: Option<String>,
    result: String,
}

#[derive(Debug, Serialize)]
struct Outcome {
    id: String,
    expected_output: String,
    expectations: Vec<String>,
    with_skill: Run,
    without_skill: Run,
}

#[derive(Debug, Serialize)]
struct Results {
    skill: String,
    model: Option<String>,
    evals: Vec<Outcome>,
}

pub fn run(args: Args) -> ExitCode {
    match collect(&args).and_then(|results| output(&args, &results)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("Error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn collect(args: &Args) -> Result<Results, String> {
    let path = args.skill.join("evals/evals.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let file: EvalFile =
        serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    let skill = file.skill_name.unwrap_or_else(|| {
        args.skill
            .canonicalize()
            .ok()
            .and_then(|dir| {
                dir.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "skill".into())
    });
    let tmrw_bin = match &args.tmrw_bin {
        Some(bin) => bin.clone(),
        None => std::env::current_exe()
            .map_err(|error| format!("cannot locate this binary, pass --tmrw-bin: {error}"))?
            .to_string_lossy()
            .into_owned(),
    };
    let evals: Vec<&Eval> = file
        .evals
        .iter()
        .filter(|eval| args.evals.is_empty() || args.evals.contains(&eval.id()))
        .collect();
    if evals.is_empty() {
        return Err("no eval matches the filters".into());
    }
    let mut outcomes = Vec::new();
    for (index, eval) in evals.iter().enumerate() {
        eprintln!("[{}/{}] eval {}", index + 1, evals.len(), eval.id());
        let attempt = |with_skill| attempt(args, &tmrw_bin, &skill, eval, with_skill);
        outcomes.push(Outcome {
            id: eval.id(),
            expected_output: eval.expected_output.clone(),
            expectations: eval.expectations.clone(),
            with_skill: attempt(true),
            without_skill: attempt(false),
        });
    }
    Ok(Results {
        skill,
        model: args.model.clone(),
        evals: outcomes,
    })
}

fn attempt(args: &Args, bin: &str, skill: &str, eval: &Eval, with_skill: bool) -> Run {
    let mut run = Run {
        with_skill,
        completed: false,
        duration_ms: 0,
        metrics: None,
        error: None,
        result: String::new(),
    };
    if let Err(error) = execute(args, bin, skill, eval, &mut run) {
        run.error = Some(error);
    }
    run
}

fn execute(args: &Args, bin: &str, skill: &str, eval: &Eval, run: &mut Run) -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    if run.with_skill {
        copy_dir(&args.skill, &dir.path().join(".claude/skills").join(skill))?;
    }
    for file in &eval.files {
        let target = dir.path().join(file);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        std::fs::copy(args.skill.join(file), &target)
            .map_err(|error| format!("cannot copy {file}: {error}"))?;
    }
    exec::run(
        exec::git(&["init", "-q"]),
        dir.path(),
        None,
        Duration::from_secs(60),
    )?;
    let output = exec::run(
        harness::command(bin, args.model.as_deref(), args.max_turns),
        dir.path(),
        Some(&eval.prompt),
        Duration::from_secs(args.timeout),
    )?;
    run.duration_ms = output.wall.as_millis() as u64;
    run.metrics = Harness::Tmrw.read(&output.stdout, args.model.as_deref());
    run.result = result_text(&output.stdout);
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

/// The `result` of the last `result` line of a stream-json output.
fn result_text(stream: &str) -> String {
    stream
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| event["type"] == "result")
        .last()
        .and_then(|event| event["result"].as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|error| error.to_string())?;
    for entry in std::fs::read_dir(from).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let target = to.join(entry.file_name());
        if entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn output(args: &Args, results: &Results) -> Result<(), String> {
    println!("skill {}", results.skill);
    for outcome in &results.evals {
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
            "eval {}: with {} | without {}",
            outcome.id,
            line(&outcome.with_skill),
            line(&outcome.without_skill)
        );
    }
    std::fs::create_dir_all(&args.out)
        .map_err(|error| format!("cannot create {}: {error}", args.out.display()))?;
    let path = args.out.join(format!("skill-{}.json", results.skill));
    let text = serde_json::to_string_pretty(results).map_err(|error| error.to_string())?;
    std::fs::write(&path, text).map_err(|error| format!("cannot write {}: {error}", path.display()))
}
