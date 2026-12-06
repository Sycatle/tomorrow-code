//! The registry of the projects: the explicit list (a repository, or a folder added on purpose,
//! with a copy per host), the groups they form, and what is proposed once to the person.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::folders::{Folders, Kind};
use super::identity::{Checkout, ProjectId};

/// The host of the copies on this machine.
pub const LOCAL: &str = "local";
/// The version of the file the registry writes.
const VERSION: u32 = 1;

/// Where a project is checked out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Copy {
    host: String,
    path: String,
}

impl Copy {
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

/// A project: a repository, or a folder without git added on purpose.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    id: ProjectId,
    name: String,
    repo: bool,
    copies: Vec<Copy>,
    #[serde(default)]
    archived: bool,
    /// The host its new sessions go to when it is online (`sya-dev-01` for the Rust builds).
    #[serde(
        default,
        rename = "preferredHost",
        skip_serializing_if = "Option::is_none"
    )]
    preferred_host: Option<String>,
}

impl Project {
    pub fn id(&self) -> &ProjectId {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_repo(&self) -> bool {
        self.repo
    }

    pub fn copies(&self) -> &[Copy] {
        &self.copies
    }

    pub fn archived(&self) -> bool {
        self.archived
    }

    /// The folder of the copy on this machine.
    pub fn local_path(&self) -> Option<&str> {
        self.copy_on(LOCAL)
    }

    /// The folder of the copy on `host`.
    pub fn copy_on(&self, host: &str) -> Option<&str> {
        self.copies
            .iter()
            .find(|copy| copy.host == host)
            .map(|copy| copy.path.as_str())
    }
}

/// Projects shown and handled together: those of a folder of the workspace, or of a GitHub org.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    id: String,
    name: String,
    folder: Option<String>,
    org: Option<String>,
    projects: Vec<ProjectId>,
    #[serde(default, skip_serializing_if = "GroupSettings::is_empty")]
    settings: GroupSettings,
    /// The host the new sessions of its projects go to, unless a project names its own.
    #[serde(
        default,
        rename = "preferredHost",
        skip_serializing_if = "Option::is_none"
    )]
    preferred_host: Option<String>,
}

/// What a group sets for its projects; a project's own value wins, the user's comes after.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupSettings {
    /// One of the identity colors (1 to 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
    /// The budget of a session, in cents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_cents: Option<u64>,
    /// The agent places its projects share.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slots: Option<u32>,
}

impl GroupSettings {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl Group {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn folder(&self) -> Option<&str> {
        self.folder.as_deref()
    }

    pub fn org(&self) -> Option<&str> {
        self.org.as_deref()
    }

    pub fn projects(&self) -> &[ProjectId] {
        &self.projects
    }

    pub fn settings(&self) -> GroupSettings {
        self.settings
    }
}

/// What the registry offers once: a folder of the journal as a project, or projects as a group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Proposal {
    Project {
        path: String,
    },
    Group {
        name: String,
        folder: Option<String>,
        org: Option<String>,
        /// The folders of the projects it would hold.
        members: Vec<String>,
    },
}

impl Proposal {
    /// What the answer is kept under: the same proposal is never made twice.
    pub fn key(&self) -> String {
        match self {
            Self::Project { path } => format!("project:{path}"),
            Self::Group {
                folder: Some(folder),
                ..
            } => format!("group:folder:{folder}"),
            Self::Group { org, .. } => format!("group:org:{}", org.as_deref().unwrap_or("")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Accepted,
    Refused,
}

/// The projects, their groups and the open proposals, with the answers already given.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    version: u32,
    projects: Vec<Project>,
    groups: Vec<Group>,
    proposals: Vec<Proposal>,
    answers: BTreeMap<String, Answer>,
}

impl Registry {
    pub fn new() -> Self {
        Self {
            version: VERSION,
            ..Self::default()
        }
    }

    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    pub fn proposals(&self) -> &[Proposal] {
        &self.proposals
    }

    /// The folders of the projects on this machine, archived ones left out.
    pub fn local_paths(&self) -> Vec<String> {
        self.projects
            .iter()
            .filter(|project| !project.archived)
            .filter_map(Project::local_path)
            .map(str::to_owned)
            .collect()
    }

    pub fn group_of(&self, project: &ProjectId) -> Option<&Group> {
        self.groups
            .iter()
            .find(|group| group.projects.contains(project))
    }

    /// Adds the project at `folder` on this machine, or its copy to the project of the same
    /// repository; a folder that only holds projects, or one left out, is refused.
    pub fn add_local(&mut self, folder: &Path, folders: &Folders) -> Result<ProjectId, String> {
        let (id, repo) = match folders.kind(folder) {
            Kind::Repo => match Checkout::at(folder) {
                Some(checkout) => (checkout.identity(folder), true),
                None => return Err(format!("{} is not a repository", folder.display())),
            },
            Kind::Plain => (ProjectId::of_folder(folder), false),
            Kind::Container => {
                return Err(format!(
                    "{} only holds projects: it is not one",
                    folder.display()
                ));
            }
            Kind::LeftOut => {
                return Err(format!(
                    "{} is gone, temporary or a build tree",
                    folder.display()
                ));
            }
        };
        let path = folder.display().to_string();
        let copy = Copy {
            host: LOCAL.to_owned(),
            path: path.clone(),
        };
        match self.projects.iter_mut().find(|project| project.id == id) {
            Some(project) => {
                project.copies.retain(|known| known.host != LOCAL);
                project.copies.push(copy);
            }
            None => self.projects.push(Project {
                id: id.clone(),
                name: folder
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone()),
                repo,
                copies: vec![copy],
                archived: false,
                preferred_host: None,
            }),
        }
        let key = Proposal::Project { path }.key();
        self.proposals.retain(|proposal| proposal.key() != key);
        Ok(id)
    }

    pub fn archive(&mut self, id: &str, archived: bool) -> Result<(), String> {
        let project = self
            .projects
            .iter_mut()
            .find(|project| project.id.as_str() == id)
            .ok_or_else(|| format!("no project {id}"))?;
        project.archived = archived;
        Ok(())
    }

    /// Offers `proposal`, unless it was answered, is open already or no longer applies.
    pub fn propose(&mut self, proposal: Proposal) {
        let key = proposal.key();
        let settled = self.answers.contains_key(&key)
            || self.proposals.iter().any(|open| open.key() == key)
            || match &proposal {
                Proposal::Project { path } => self.at_path(path).is_some(),
                Proposal::Group { folder, org, .. } => self.groups.iter().any(|group| {
                    group.folder.is_some() && group.folder == *folder
                        || folder.is_none() && group.org.is_some() && group.org == *org
                }),
            };
        if !settled {
            self.proposals.push(proposal);
        }
    }

    /// Accepts or refuses the proposal `key`; the answer is kept and it is not made again.
    pub fn answer(&mut self, key: &str, accept: bool, folders: &Folders) -> Result<(), String> {
        let index = self
            .proposals
            .iter()
            .position(|proposal| proposal.key() == key)
            .ok_or_else(|| format!("no proposal {key}"))?;
        let proposal = self.proposals.remove(index);
        let answer = if accept {
            Answer::Accepted
        } else {
            Answer::Refused
        };
        self.answers.insert(key.to_owned(), answer);
        if let Proposal::Group { org: Some(org), .. } = &proposal {
            self.answers.insert(format!("group:org:{org}"), answer);
        }
        if !accept {
            return Ok(());
        }
        match proposal {
            Proposal::Project { path } => self.add_local(Path::new(&path), folders).map(drop),
            Proposal::Group {
                name,
                folder,
                org,
                members,
            } => {
                let ids: Vec<ProjectId> = members
                    .iter()
                    .filter_map(|path| self.add_local(Path::new(path), folders).ok())
                    .collect();
                let id = key.strip_prefix("group:").unwrap_or(key).to_owned();
                for group in &mut self.groups {
                    group.projects.retain(|project| !ids.contains(project));
                }
                self.groups.push(Group {
                    id,
                    name,
                    folder,
                    org,
                    projects: ids,
                    settings: GroupSettings::default(),
                    preferred_host: None,
                });
                Ok(())
            }
        }
    }

    pub fn rename_group(&mut self, id: &str, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("a group needs a name".to_owned());
        }
        self.group_mut(id)?.name = name.to_owned();
        Ok(())
    }

    /// Sets the color, budget and places of the group `id`; `None` leaves it to the user.
    pub fn set_settings(&mut self, id: &str, settings: GroupSettings) -> Result<(), String> {
        if settings
            .color
            .is_some_and(|color| !(1..=3).contains(&color))
        {
            return Err("a group color is 1, 2 or 3".to_owned());
        }
        if settings.slots == Some(0) {
            return Err("a group needs at least one place".to_owned());
        }
        self.group_mut(id)?.settings = settings;
        Ok(())
    }

    /// The group a session started in `folder` belongs to: the group of the project there,
    /// else the group whose folder it is.
    pub fn group_at(&self, folder: &Path) -> Option<&Group> {
        let path = folder.display().to_string();
        self.at_path(&path)
            .and_then(|project| self.group_of(project.id()))
            .or_else(|| {
                self.groups
                    .iter()
                    .find(|group| group.folder.as_deref() == Some(path.as_str()))
            })
    }

    /// The folders here of the projects of `group`, archived ones left out.
    pub fn group_paths(&self, group: &Group) -> Vec<PathBuf> {
        group
            .projects
            .iter()
            .filter_map(|id| self.projects.iter().find(|project| project.id == *id))
            .filter(|project| !project.archived)
            .filter_map(Project::local_path)
            .map(PathBuf::from)
            .collect()
    }

    /// Moves the projects of `from` into `into`; `from` is gone.
    pub fn merge_groups(&mut self, into: &str, from: &str) -> Result<(), String> {
        if into == from {
            return Err("a group cannot merge into itself".to_owned());
        }
        self.group_mut(into)?;
        let index = self
            .groups
            .iter()
            .position(|group| group.id == from)
            .ok_or_else(|| format!("no group {from}"))?;
        let gone = self.groups.remove(index);
        let target = self.group_mut(into)?;
        for project in gone.projects {
            if !target.projects.contains(&project) {
                target.projects.push(project);
            }
        }
        if target.org.is_none() {
            target.org = gone.org;
        }
        Ok(())
    }

    /// Takes `project` out of the group `id`; it stays a project, alone.
    pub fn detach(&mut self, id: &str, project: &str) -> Result<(), String> {
        let group = self.group_mut(id)?;
        let before = group.projects.len();
        group.projects.retain(|member| member.as_str() != project);
        if group.projects.len() == before {
            return Err(format!("{project} is not in the group {id}"));
        }
        Ok(())
    }

    /// Proposes as groups the folders of the workspace that hold at least two projects, among
    /// `candidates` and the parents of the projects, then the GitHub orgs of at least two
    /// projects that no folder covers.
    pub fn propose_groups(&mut self, candidates: Vec<PathBuf>, folders: &Folders) {
        let parents = self
            .local_paths()
            .into_iter()
            .filter_map(|path| Path::new(&path).parent().map(Path::to_path_buf));
        let candidates: BTreeSet<PathBuf> = candidates.into_iter().chain(parents).collect();
        for folder in candidates {
            if !folders.may_group(&folder) {
                continue;
            }
            let members = folders.repos_in(&folder);
            if members.len() < 2 {
                continue;
            }
            let orgs: BTreeSet<Option<String>> = members
                .iter()
                .map(|member| {
                    Checkout::at(member)
                        .and_then(|checkout| checkout.identity(member).org().map(str::to_owned))
                })
                .collect();
            let org = match orgs.into_iter().collect::<Vec<_>>().as_slice() {
                [Some(org)] => Some(org.clone()),
                _ => None,
            };
            self.propose(Proposal::Group {
                name: folder
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                folder: Some(folder.display().to_string()),
                org,
                members: members
                    .iter()
                    .map(|member| member.display().to_string())
                    .collect(),
            });
        }
        let mut by_org: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for project in self.projects.iter().filter(|project| !project.archived) {
            if let (Some(org), Some(path)) = (project.id.org(), project.local_path()) {
                by_org
                    .entry(org.to_owned())
                    .or_default()
                    .push(path.to_owned());
            }
        }
        for (org, members) in by_org {
            let covered = self.groups.iter().any(|group| group.org.as_deref() == Some(&org))
                || self.proposals.iter().any(|proposal| {
                    matches!(proposal, Proposal::Group { org: Some(known), .. } if *known == org)
                });
            if members.len() >= 2 && !covered {
                self.propose(Proposal::Group {
                    name: org.clone(),
                    folder: None,
                    org: Some(org),
                    members,
                });
            }
        }
    }

    /// The project named `key`: its id, its folder here or its name.
    pub fn find(&self, key: &str) -> Option<&Project> {
        let key = key.trim_end_matches('/');
        self.projects
            .iter()
            .find(|project| project.id.as_str() == key)
            .or_else(|| self.at_path(key))
            .or_else(|| self.projects.iter().find(|project| project.name == key))
    }

    /// The group named `key`: its id or its name, in any case.
    pub fn group(&self, key: &str) -> Option<&Group> {
        self.groups
            .iter()
            .find(|group| group.id == key)
            .or_else(|| {
                self.groups
                    .iter()
                    .find(|group| group.name.eq_ignore_ascii_case(key))
            })
    }

    /// The group of the GitHub org `org`.
    pub fn group_of_org(&self, org: &str) -> Option<&Group> {
        self.groups.iter().find(|group| {
            group
                .org
                .as_deref()
                .is_some_and(|known| known.eq_ignore_ascii_case(org))
        })
    }

    /// Puts `project` in the group `id`, out of any other.
    pub fn join(&mut self, id: &str, project: &ProjectId) -> Result<(), String> {
        self.group_mut(id)?;
        for group in &mut self.groups {
            group.projects.retain(|member| member != project);
        }
        self.group_mut(id)?.projects.push(project.clone());
        Ok(())
    }

    /// The host the new sessions of `project` prefer: its own, else its group's.
    pub fn preferred_host(&self, project: &ProjectId) -> Option<&str> {
        self.projects
            .iter()
            .find(|known| known.id == *project)
            .and_then(|known| known.preferred_host.as_deref())
            .or_else(|| self.group_of(project)?.preferred_host.as_deref())
    }

    /// Sets (or clears) the preferred host of the project or, failing one, the group named `key`.
    pub fn prefer_host(&mut self, key: &str, host: Option<&str>) -> Result<(), String> {
        let host = host.map(str::to_owned);
        if let Some(id) = self.find(key).map(|project| project.id.clone()) {
            let project = self.projects.iter_mut().find(|project| project.id == id);
            project.expect("found above").preferred_host = host;
            return Ok(());
        }
        let id = self
            .group(key)
            .map(|group| group.id.clone())
            .ok_or_else(|| format!("no project nor group {key}"))?;
        self.group_mut(&id)?.preferred_host = host;
        Ok(())
    }

    /// Records the copy of `project` on `host`, at `path`, in place of the one it had there.
    pub fn add_copy(&mut self, project: &ProjectId, host: &str, path: &str) -> Result<(), String> {
        let project = self
            .projects
            .iter_mut()
            .find(|known| known.id == *project)
            .ok_or_else(|| format!("no project {}", project.as_str()))?;
        project.copies.retain(|copy| copy.host != host);
        project.copies.push(Copy {
            host: host.to_owned(),
            path: path.to_owned(),
        });
        Ok(())
    }

    fn at_path(&self, path: &str) -> Option<&Project> {
        self.projects
            .iter()
            .find(|project| project.copies.iter().any(|copy| copy.path == path))
    }

    fn group_mut(&mut self, id: &str) -> Result<&mut Group, String> {
        self.groups
            .iter_mut()
            .find(|group| group.id == id)
            .ok_or_else(|| format!("no group {id}"))
    }
}

#[cfg(test)]
mod tests {
    use super::super::folders::tests::repo;
    use super::*;

    fn setup() -> (tempfile::TempDir, PathBuf, Folders) {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("Workspace");
        repo(
            &workspace.join("dev/code"),
            Some("git@github.com:dev/code.git"),
        );
        repo(
            &workspace.join("dev/labs"),
            Some("https://github.com/dev/labs"),
        );
        repo(&workspace.join("mine"), Some("git@github.com:me/mine.git"));
        let folders = Folders::new(workspace.clone(), Some(dir.path().to_path_buf()), vec![]);
        (dir, workspace, folders)
    }

    #[test]
    fn copies_of_one_repository_are_one_project_and_containers_are_refused() {
        let (dir, workspace, folders) = setup();
        let mut registry = Registry::new();
        let id = registry
            .add_local(&workspace.join("dev/code"), &folders)
            .unwrap();
        assert_eq!(id.as_str(), "github.com/dev/code");
        repo(
            &dir.path().join("elsewhere/code"),
            Some("https://github.com/Dev/code.git"),
        );
        registry
            .add_local(&dir.path().join("elsewhere/code"), &folders)
            .unwrap();
        assert_eq!(registry.projects().len(), 1);
        assert_eq!(
            registry.projects()[0].copies().len(),
            1,
            "one copy per host"
        );
        assert!(registry.add_local(&workspace, &folders).is_err());
        assert!(
            registry
                .add_local(&workspace.join("dev"), &folders)
                .is_err()
        );
        registry.archive("github.com/dev/code", true).unwrap();
        assert!(registry.local_paths().is_empty());
    }

    #[test]
    fn a_group_is_proposed_once_then_renamed_merged_and_detached() {
        let (_dir, workspace, folders) = setup();
        let mut registry = Registry::new();
        registry.propose_groups(vec![workspace.join("dev"), workspace.clone()], &folders);
        assert_eq!(registry.proposals().len(), 1, "the workspace is no group");
        let Proposal::Group {
            name, org, members, ..
        } = &registry.proposals()[0]
        else {
            panic!("a group");
        };
        assert_eq!((name.as_str(), org.as_deref()), ("dev", Some("dev")));
        assert_eq!(members.len(), 2);
        let key = registry.proposals()[0].key();

        registry.answer(&key, false, &folders).unwrap();
        registry.propose_groups(vec![workspace.join("dev")], &folders);
        assert!(registry.proposals().is_empty(), "a refusal is kept");

        let mut registry = Registry::new();
        registry.propose_groups(vec![workspace.join("dev")], &folders);
        registry.answer(&key, true, &folders).unwrap();
        assert_eq!(registry.projects().len(), 2);
        let group = registry.groups()[0].id().to_owned();
        assert_eq!(registry.groups()[0].projects().len(), 2);
        registry.propose_groups(vec![workspace.join("dev")], &folders);
        assert!(
            registry.proposals().is_empty(),
            "the org is covered by the folder"
        );

        registry.rename_group(&group, "Tomorrow").unwrap();
        assert_eq!(registry.groups()[0].name(), "Tomorrow");
        registry
            .add_local(&workspace.join("mine"), &folders)
            .unwrap();
        registry.groups.push(Group {
            id: "other".into(),
            name: "Other".into(),
            folder: None,
            org: None,
            projects: vec![ProjectId::of_remote("git@github.com:me/mine.git").unwrap()],
            settings: GroupSettings::default(),
            preferred_host: None,
        });
        registry.merge_groups(&group, "other").unwrap();
        assert_eq!(registry.groups().len(), 1);
        assert_eq!(registry.groups()[0].projects().len(), 3);
        registry.detach(&group, "github.com/me/mine").unwrap();
        assert!(
            registry
                .group_of(&ProjectId::of_remote("git@github.com:me/mine.git").unwrap())
                .is_none()
        );
        assert!(registry.detach(&group, "github.com/me/mine").is_err());

        let settings = GroupSettings {
            color: Some(2),
            budget_cents: Some(150),
            slots: Some(3),
        };
        registry.set_settings(&group, settings).unwrap();
        assert_eq!(registry.groups()[0].settings(), settings);
        let zero = GroupSettings {
            slots: Some(0),
            ..settings
        };
        assert!(registry.set_settings(&group, zero).is_err());
        let text = serde_json::to_string(&registry).unwrap();
        assert_eq!(serde_json::from_str::<Registry>(&text).unwrap(), registry);
    }

    #[test]
    fn repositories_of_one_org_out_of_a_shared_folder_are_proposed_by_org() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("Workspace");
        repo(&workspace.join("a"), Some("git@github.com:org/a.git"));
        repo(&workspace.join("x/b"), Some("git@github.com:org/b.git"));
        let folders = Folders::new(workspace.clone(), None, vec![]);
        let mut registry = Registry::new();
        registry.add_local(&workspace.join("a"), &folders).unwrap();
        registry
            .add_local(&workspace.join("x/b"), &folders)
            .unwrap();
        registry.propose_groups(Vec::new(), &folders);
        assert_eq!(registry.proposals().len(), 1);
        assert_eq!(registry.proposals()[0].key(), "group:org:org");
    }

    #[test]
    fn a_project_prefers_its_own_host_else_its_groups_and_keeps_a_copy_per_host() {
        let (_dir, workspace, folders) = setup();
        let mut registry = Registry::new();
        let code = registry
            .add_local(&workspace.join("dev/code"), &folders)
            .unwrap();
        registry.groups.push(Group {
            id: "dev".into(),
            name: "Dev".into(),
            folder: None,
            org: None,
            projects: vec![code.clone()],
            settings: GroupSettings::default(),
            preferred_host: None,
        });
        assert_eq!(registry.preferred_host(&code), None);
        registry.prefer_host("Dev", Some("big")).unwrap();
        assert_eq!(registry.preferred_host(&code), Some("big"));
        registry.prefer_host("code", Some("sya-dev-01")).unwrap();
        assert_eq!(registry.preferred_host(&code), Some("sya-dev-01"));
        assert!(registry.prefer_host("absent", None).is_err());

        registry
            .add_copy(&code, "big", "/home/me/Workspace/dev/code")
            .unwrap();
        let project = registry.find("code").unwrap();
        assert_eq!(project.copy_on("big"), Some("/home/me/Workspace/dev/code"));
        assert!(project.local_path().is_some());
        let text = serde_json::to_string(&registry).unwrap();
        assert!(text.contains("\"preferredHost\":\"sya-dev-01\""));
    }
}
