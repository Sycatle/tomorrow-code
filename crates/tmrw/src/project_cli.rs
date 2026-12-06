//! `tmrw project new|add|clone|list|remove`: the projects of the registry from the shell.

use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use tmrw_config::Dirs;

use crate::projects::{Creator, GitHub, RegistryFile, Runner, System};

#[derive(Debug, Args)]
pub struct ProjectArgs {
    #[command(subcommand)]
    command: ProjectCommand,
}

#[derive(Debug, Subcommand)]
enum ProjectCommand {
    /// Create a folder in the workspace (or the folder of a group) with git and a starting CLAUDE.md
    New {
        name: String,
        /// The group it joins, by id or name
        #[arg(long)]
        group: Option<String>,
        /// Also create a private GitHub repository, in ORG (by default the org of the group)
        #[arg(long, value_name = "ORG", num_args = 0..=1, default_missing_value = "")]
        github: Option<String>,
    },
    /// Register an existing folder (the current one by default)
    Add {
        path: Option<PathBuf>,
        #[arg(long)]
        group: Option<String>,
    },
    /// Clone a repository (a URL or org/repo) in the workspace, or the group of its org, and register it
    Clone {
        repo: String,
        #[arg(long)]
        group: Option<String>,
    },
    /// List the projects by group
    List,
    /// Archive a project (by id, folder or name; the current one by default): it leaves the lists,
    /// nothing is deleted
    Remove { project: Option<String> },
}

impl ProjectArgs {
    /// Returns the exit code.
    pub fn run(self, dirs: &Dirs, out: &mut impl Write, err: &mut impl Write) -> i32 {
        let file = RegistryFile::of_machine(dirs.data());
        let cwd = std::env::current_dir().unwrap_or_default();
        match self.command.run(&file, &System, &cwd, out) {
            Ok(()) => 0,
            Err(error) => {
                let _ = writeln!(err, "Error: {error}");
                1
            }
        }
    }
}

impl ProjectCommand {
    fn run(
        self,
        file: &RegistryFile,
        runner: &dyn Runner,
        cwd: &Path,
        out: &mut impl Write,
    ) -> Result<(), String> {
        let creator = Creator::new(file, runner);
        let made = match self {
            Self::New {
                name,
                group,
                github,
            } => {
                let github = match github {
                    None => GitHub::Off,
                    Some(org) if org.is_empty() => GitHub::OfGroup,
                    Some(org) => GitHub::Org(org),
                };
                creator.create(&name, group.as_deref(), true, github, true)?
            }
            Self::Add { path, group } => {
                let path = path.map_or_else(|| cwd.to_path_buf(), |path| cwd.join(path));
                let made = creator.add(&path, group.as_deref())?;
                for line in crate::projects::detect(&made.1) {
                    let _ = writeln!(out, "  {} {}", if line.ok { "✓" } else { "·" }, line.text);
                }
                made
            }
            Self::Clone { repo, group } => creator.clone(&repo, group.as_deref())?,
            Self::List => return list(file, out),
            Self::Remove { project } => {
                let project = project.unwrap_or_else(|| {
                    crate::projects::Checkout::root_of(cwd)
                        .unwrap_or_else(|| cwd.to_path_buf())
                        .display()
                        .to_string()
                });
                let name = file.update(|registry, _| {
                    let id = registry
                        .find(&project)
                        .ok_or_else(|| format!("no project {project}"))?
                        .id()
                        .as_str()
                        .to_owned();
                    registry.archive(&id, true)?;
                    Ok(id)
                })?;
                let _ = writeln!(out, "archived {name}");
                return Ok(());
            }
        };
        let _ = writeln!(out, "added {} ({})", made.0.as_str(), made.1.display());
        Ok(())
    }
}

/// `/project <args>` of the TUI: the same commands, from a line; what they print.
pub fn run_line(
    file: &RegistryFile,
    runner: &dyn Runner,
    cwd: &Path,
    line: &str,
) -> Result<String, String> {
    #[derive(clap::Parser)]
    #[command(name = "/project", no_binary_name = true)]
    struct Line {
        #[command(subcommand)]
        command: ProjectCommand,
    }
    let words = line.split_whitespace();
    let parsed = <Line as clap::Parser>::try_parse_from(words).map_err(|error| {
        error
            .render()
            .to_string()
            .lines()
            .next()
            .unwrap_or_default()
            .trim_start_matches("error: ")
            .to_owned()
    })?;
    let mut out = Vec::new();
    parsed.command.run(file, runner, cwd, &mut out)?;
    Ok(String::from_utf8_lossy(&out).trim_end().to_owned())
}

/// The projects by group, then those of no group; archived ones left out.
fn list(file: &RegistryFile, out: &mut impl Write) -> Result<(), String> {
    let registry = file.load()?;
    let line = |out: &mut dyn Write, project: &crate::projects::Project| {
        let _ = writeln!(
            out,
            "  {}  {}",
            project.name(),
            project.local_path().unwrap_or(project.id().as_str())
        );
    };
    let live = |id: &crate::projects::ProjectId| {
        registry
            .projects()
            .iter()
            .find(|project| project.id() == id && !project.archived())
    };
    for group in registry.groups() {
        let _ = writeln!(out, "{}", group.name());
        for project in group.projects().iter().filter_map(live) {
            line(out, project);
        }
    }
    let alone: Vec<_> = registry
        .projects()
        .iter()
        .filter(|project| !project.archived() && registry.group_of(project.id()).is_none())
        .collect();
    if !alone.is_empty() && !registry.groups().is_empty() {
        let _ = writeln!(out, "—");
    }
    for project in alone {
        line(out, project);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::projects::Folders;
    use crate::projects::create::tests::Fake;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: ProjectCommand,
    }

    fn run(file: &RegistryFile, fake: &Fake, cwd: &Path, args: &[&str]) -> Result<String, String> {
        let cli = Cli::try_parse_from(std::iter::once("project").chain(args.iter().copied()))
            .map_err(|error| error.to_string())?;
        let mut out = Vec::new();
        cli.command.run(file, fake, cwd, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn new_add_clone_list_and_remove_on_a_temporary_home() {
        let home = tempfile::tempdir().unwrap();
        let workspace = home.path().join("Workspace");
        std::fs::create_dir_all(workspace.join("notes")).unwrap();
        let file = RegistryFile::new(
            &home.path().join(".local/share/tmrw"),
            Folders::new(workspace.clone(), Some(home.path().to_path_buf()), vec![]),
        );
        let fake = Fake::default();

        run(&file, &fake, &workspace, &["new", "app", "--github"]).unwrap();
        run(&file, &fake, &workspace, &["new", "lib", "--github", "acme"]).unwrap();
        let added = run(&file, &fake, &workspace, &["add", "notes"]).unwrap();
        assert!(added.contains("no git"), "{added}");
        run(&file, &fake, &workspace, &["clone", "acme/site"]).unwrap();
        assert!(run(&file, &fake, &workspace, &["new", "x", "--group", "none"]).is_err());

        let listed = run(&file, &fake, &workspace, &["list"]).unwrap();
        for name in ["app", "lib", "notes", "site"] {
            assert!(listed.contains(name), "{listed}");
        }
        run(&file, &fake, &workspace, &["remove", "notes"]).unwrap();
        let listed = run(&file, &fake, &workspace, &["list"]).unwrap();
        assert!(!listed.contains("notes"), "{listed}");
        assert!(run(&file, &fake, &workspace, &["remove", "nope"]).is_err());
        let removed = run_line(&file, &fake, &workspace.join("app"), "remove").unwrap();
        assert!(removed.starts_with("archived "), "{removed}");
        assert!(run_line(&file, &fake, &workspace, "frobnicate").is_err());

        let calls = fake.calls.lock().unwrap();
        assert!(calls.contains(&"gh repo create app --private --source . --remote origin".to_owned()));
        assert!(calls.contains(&"gh repo create acme/lib --private --source . --remote origin".to_owned()));
        assert!(workspace.join("app/CLAUDE.md").is_file());
    }
}
