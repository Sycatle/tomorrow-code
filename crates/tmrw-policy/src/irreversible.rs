//! What cannot be taken back once it ran: a push, a deletion outside the project, a deployment or
//! a release. The screens mark such a call in red when they ask about it (decision « Mise en page
//! du TUI », Permissions); the rules and the mode decide as for any call.

use std::fmt;
use std::path::Path;

use crate::bash;
use crate::path;

/// Why a call cannot be taken back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Irreversible {
    /// `git push`, `docker push`: what leaves for a remote.
    Push,
    /// `rm` and its kin on a path outside the project, which no checkpoint covers.
    DeleteOutside(String),
    /// A deployment or an infrastructure change: `kubectl apply`, `terraform apply`,
    /// `vercel --prod`...
    Deploy(String),
    /// A release to a registry or a merge: `cargo publish`, `npm publish`, `gh pr merge`.
    Publish(String),
}

impl fmt::Display for Irreversible {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Push => f.write_str("pushes to a remote"),
            Self::DeleteOutside(path) => write!(f, "deletes {path}, outside the project"),
            Self::Deploy(what) => write!(f, "deploys ({what})"),
            Self::Publish(what) => write!(f, "publishes ({what})"),
        }
    }
}

/// Programs that only remove files.
const DELETERS: [&str; 4] = ["rm", "rmdir", "shred", "unlink"];

impl Irreversible {
    /// What the call `tool` with `input` cannot take back, its paths read from `cwd`; `None` when
    /// it can be undone or is no Bash command.
    pub fn of(tool: &str, input: &serde_json::Value, cwd: &Path, home: Option<&Path>) -> Option<Self> {
        let command = input.get("command").and_then(serde_json::Value::as_str)?;
        matches!(tool, "Bash" | "PowerShell").then(|| Self::of_command(command, cwd, home))?
    }

    /// What the shell `command` cannot take back.
    pub fn of_command(command: &str, cwd: &Path, home: Option<&Path>) -> Option<Self> {
        let commands = match bash::parse(command) {
            Some(parsed) => parsed.commands().to_vec(),
            None => bash::fallback(command),
        };
        let root = path::absolute(
            &tmrw_config::project_root(cwd, home).to_string_lossy(),
            cwd,
            home,
        );
        commands
            .iter()
            .find_map(|command| Self::of_words(&command.words(), cwd, &root, home))
    }

    fn of_words(words: &[String], cwd: &Path, root: &Path, home: Option<&Path>) -> Option<Self> {
        let (program, args) = words.split_first()?;
        let program = program.rsplit('/').next().unwrap_or(program);
        let operands: Vec<&str> = args
            .iter()
            .map(String::as_str)
            .filter(|arg| !arg.starts_with('-'))
            .collect();
        let sub = operands.first().copied().unwrap_or_default();
        let has = |flag: &str| args.iter().any(|arg| arg == flag);
        let deploy = |what: &str| Some(Self::Deploy(what.to_owned()));
        let publish = |what: &str| Some(Self::Publish(what.to_owned()));
        match program {
            "git" if sub == "push" => Some(Self::Push),
            "docker" | "podman" if sub == "push" => Some(Self::Push),
            _ if DELETERS.contains(&program) => operands
                .iter()
                .find(|operand| !path::absolute(operand, cwd, home).starts_with(root))
                .map(|operand| Self::DeleteOutside((*operand).to_owned())),
            "kubectl" if matches!(sub, "apply" | "delete" | "replace" | "rollout" | "scale") => {
                deploy(&format!("kubectl {sub}"))
            }
            "terraform" | "tofu" if matches!(sub, "apply" | "destroy") => {
                deploy(&format!("{program} {sub}"))
            }
            "helm" if matches!(sub, "install" | "upgrade" | "uninstall" | "rollback") => {
                deploy(&format!("helm {sub}"))
            }
            "vercel" if has("--prod") || sub == "promote" => deploy("vercel --prod"),
            "netlify" if sub == "deploy" && has("--prod") => deploy("netlify deploy --prod"),
            "fly" | "flyctl" | "firebase" | "wrangler" | "railway" | "serverless" | "sls"
                if sub == "deploy" =>
            {
                deploy(&format!("{program} deploy"))
            }
            "gcloud" | "aws" | "az" if operands.contains(&"deploy") => deploy(program),
            "cargo" | "npm" | "pnpm" | "yarn" | "twine" | "gem" if sub == "publish" => {
                publish(&format!("{program} publish"))
            }
            "gh" if (sub == "pr" && operands.get(1) == Some(&"merge"))
                || (sub == "release" && operands.get(1) == Some(&"create")) =>
            {
                publish(&format!("gh {sub} {}", operands[1]))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(command: &str) -> Option<Irreversible> {
        let dir = Path::new("/work/project");
        Irreversible::of_command(command, dir, Some(Path::new("/home/me")))
    }

    #[test]
    fn a_push_a_deployment_and_a_release_are_irreversible() {
        assert_eq!(of("cargo test && git push origin main"), Some(Irreversible::Push));
        assert_eq!(of("git -C x status"), None);
        assert_eq!(
            of("kubectl apply -f deploy.yaml"),
            Some(Irreversible::Deploy("kubectl apply".into()))
        );
        assert_eq!(of("vercel --prod"), Some(Irreversible::Deploy("vercel --prod".into())));
        assert_eq!(of("vercel"), None, "a preview");
        assert_eq!(
            of("cargo publish -p tmrw"),
            Some(Irreversible::Publish("cargo publish".into()))
        );
        assert_eq!(of("gh pr merge 12 --squash").map(|it| it.to_string()).as_deref(), Some("publishes (gh pr merge)"));
    }

    #[test]
    fn a_deletion_is_irreversible_outside_the_project_only() {
        assert_eq!(of("rm -rf target"), None);
        assert_eq!(of("rm -rf ./build/../dist"), None);
        assert_eq!(
            of("rm -rf ~/.cache/x"),
            Some(Irreversible::DeleteOutside("~/.cache/x".into()))
        );
        assert_eq!(
            of("rm ../other/file"),
            Some(Irreversible::DeleteOutside("../other/file".into()))
        );
    }
}
