//! Who a project is: the normalized URL of the `origin` remote of its repository, the same on every
//! host, else its folder.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The identity of a project. A repository with an `origin` remote is `host/owner/name`
/// (`github.com/tomorrow-dev/tomorrow-code`), whatever the URL form; anything else is its absolute
/// folder, which starts with `/`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectId(String);

impl ProjectId {
    /// The identity of the repository reached at `url`; `None` for a local remote.
    pub fn of_remote(url: &str) -> Option<Self> {
        normalize(url).map(Self)
    }

    pub fn of_folder(folder: &Path) -> Self {
        Self(folder.display().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The GitHub organization (or account) of the repository.
    pub fn org(&self) -> Option<&str> {
        self.github()
            .and_then(|repo| repo.split_once('/'))
            .map(|(org, _)| org)
    }

    /// `owner/name` on GitHub.
    pub fn github(&self) -> Option<&str> {
        self.0.strip_prefix("github.com/")
    }
}

/// `host/path` of a remote URL in any of its forms (`https://`, `ssh://`, `git@host:path`), with
/// no user, port, `.git` or trailing slash; GitHub paths are lowercased, as GitHub ignores case.
fn normalize(url: &str) -> Option<String> {
    let url = url.trim();
    let (authority, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            if scheme == "file" {
                return None;
            }
            rest.split_once('/')?
        }
        None => {
            let (authority, path) = url.split_once(':')?;
            if authority.contains('/') || authority.is_empty() {
                return None;
            }
            (authority, path)
        }
    };
    let host = authority.rsplit('@').next()?;
    let host = host.split(':').next()?.to_ascii_lowercase();
    let path = path.trim_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    if host.is_empty() || path.is_empty() {
        return None;
    }
    let path = if host == "github.com" {
        path.to_ascii_lowercase()
    } else {
        path.to_owned()
    };
    Some(format!("{host}/{path}"))
}

/// What a folder is to git: a repository (or worktree) and the URL of its `origin` remote.
pub struct Checkout {
    origin: Option<String>,
}

impl Checkout {
    /// The checkout whose root is `folder`; `None` when `folder` holds no `.git`.
    pub fn at(folder: &Path) -> Option<Self> {
        let dot = folder.join(".git");
        let git_dir = if dot.is_dir() {
            dot
        } else {
            let text = std::fs::read_to_string(&dot).ok()?;
            let target = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
            if target.is_absolute() {
                target
            } else {
                folder.join(target)
            }
        };
        let common = std::fs::read_to_string(git_dir.join("commondir"))
            .ok()
            .map(|dir| git_dir.join(dir.trim()))
            .unwrap_or(git_dir);
        let config = std::fs::read_to_string(common.join("config")).unwrap_or_default();
        Some(Self {
            origin: origin(&config),
        })
    }

    /// The root of the checkout that holds `folder`, looking up from it.
    pub fn root_of(folder: &Path) -> Option<PathBuf> {
        folder
            .ancestors()
            .find(|dir| dir.join(".git").exists())
            .map(Path::to_path_buf)
    }

    /// The identity of the project at `folder`, this checkout.
    pub fn identity(&self, folder: &Path) -> ProjectId {
        self.origin
            .as_deref()
            .and_then(ProjectId::of_remote)
            .unwrap_or_else(|| ProjectId::of_folder(folder))
    }
}

/// The `url` of `[remote "origin"]` in a git config.
fn origin(config: &str) -> Option<String> {
    let mut inside = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[remote \"origin\"]";
        } else if inside
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "url"
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_of_a_remote_is_the_same_project() {
        let forms = [
            "git@github.com:Tomorrow-Dev/tomorrow-code.git",
            "https://github.com/tomorrow-dev/tomorrow-code.git",
            "https://github.com/tomorrow-dev/tomorrow-code/",
            "ssh://git@github.com/tomorrow-dev/tomorrow-code.git",
            "ssh://git@github.com:22/tomorrow-dev/tomorrow-code",
            "https://user:token@GitHub.com/tomorrow-dev/tomorrow-code",
        ];
        for form in forms {
            let id = ProjectId::of_remote(form).unwrap();
            assert_eq!(
                id.as_str(),
                "github.com/tomorrow-dev/tomorrow-code",
                "{form}"
            );
            assert_eq!(id.org(), Some("tomorrow-dev"));
        }
        let gitlab = ProjectId::of_remote("git@gitlab.com:Team/Repo.git").unwrap();
        assert_eq!(gitlab.as_str(), "gitlab.com/Team/Repo");
        assert_eq!(gitlab.org(), None);
        assert!(ProjectId::of_remote("/srv/git/repo.git").is_none());
        assert!(ProjectId::of_remote("file:///srv/git/repo.git").is_none());
    }

    #[test]
    fn a_checkout_is_named_by_its_origin_else_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(
            repo.join(".git/config"),
            "[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = git@github.com:a/b.git\n\
             [remote \"origin\"]\n\turl = git@github.com:me/repo.git\n",
        )
        .unwrap();
        let checkout = Checkout::at(&repo).unwrap();
        assert_eq!(checkout.identity(&repo).as_str(), "github.com/me/repo");

        let worktree = dir.path().join("wt");
        std::fs::create_dir_all(repo.join(".git/worktrees/wt")).unwrap();
        std::fs::write(repo.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", repo.join(".git/worktrees/wt").display()),
        )
        .unwrap();
        let checkout = Checkout::at(&worktree).unwrap();
        assert_eq!(checkout.identity(&worktree).as_str(), "github.com/me/repo");

        let bare = dir.path().join("bare");
        std::fs::create_dir_all(bare.join(".git")).unwrap();
        let checkout = Checkout::at(&bare).unwrap();
        assert_eq!(checkout.identity(&bare), ProjectId::of_folder(&bare));
        assert!(Checkout::at(dir.path()).is_none());
        assert_eq!(Checkout::root_of(&repo.join("src/a")), Some(repo));
    }
}
