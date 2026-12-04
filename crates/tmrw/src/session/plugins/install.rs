//! `tmrw plugin marketplace add` and `tmrw plugin install`, as `claude plugin` 2.1.330: a
//! marketplace from a folder, a `.json` file, a GitHub repository or a git URL; a plugin copied
//! from it into `~/.claude/plugins/cache/<marketplace>/<plugin>/<version>`, recorded in
//! `installed_plugins.json` and enabled in the settings of its scope. Nothing of the plugin runs.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::super::command_source::{CommandSource, Refusal};
use super::super::range::{dependencies, engine_failure, newest_first, satisfies};
use super::super::read_json;
use super::{Ending, Node, PluginHome, PluginScope, Report, name_of, ordered};

/// Where a marketplace comes from, as `marketplace add` reads its argument.
enum MarketSource {
    Directory(PathBuf),
    File(PathBuf),
    GitHub(String),
    Git(String),
}

impl MarketSource {
    /// The source `text` names, relative to `cwd`; the failure Claude Code reports otherwise.
    fn parse(text: &str, cwd: &Path) -> Result<Self, (String, &'static str)> {
        let pathlike = text.starts_with(['.', '/', '~']) || Path::new(text).is_absolute();
        if pathlike {
            let path = match text.strip_prefix("~/") {
                Some(rest) => std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(rest))
                    .unwrap_or_else(|| cwd.join(text)),
                None => cwd.join(text),
            };
            if !path.exists() {
                return Err((
                    format!("Path does not exist: {}", path.display()),
                    "invalid_source",
                ));
            }
            return Ok(match path.is_file() {
                true => Self::File(path),
                false => Self::Directory(path),
            });
        }
        let git = text.starts_with("https://") || text.starts_with("git@");
        if git && (text.ends_with(".git") || text.starts_with("git@")) {
            return Ok(Self::Git(text.to_owned()));
        }
        let repo = text.split_once('/').is_some_and(|(owner, name)| {
            [owner, name].iter().all(|part| {
                !part.is_empty()
                    && part
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            })
        });
        match repo {
            true => Ok(Self::GitHub(text.to_owned())),
            false => Err((
                "Invalid marketplace source format. Try: owner/repo, https://..., or ./path"
                    .to_owned(),
                "invalid_source",
            )),
        }
    }

    /// The `source` object of `known_marketplaces.json` and `extraKnownMarketplaces`.
    fn node(&self) -> Node {
        let text = |value: &str| Node::Scalar(value.into());
        let (kind, key, value) = match self {
            Self::Directory(path) => ("directory", "path", path.display().to_string()),
            Self::File(path) => ("file", "path", path.display().to_string()),
            Self::GitHub(repo) => ("github", "repo", repo.clone()),
            Self::Git(url) => ("git", "url", url.clone()),
        };
        Node::Object(vec![
            ("source".into(), text(kind)),
            (key.into(), text(&value)),
        ])
    }

    /// The git URL to clone, for a repository.
    fn clone_url(&self) -> Option<String> {
        match self {
            Self::GitHub(repo) => Some(format!("https://github.com/{repo}.git")),
            Self::Git(url) => Some(url.clone()),
            Self::Directory(_) | Self::File(_) => None,
        }
    }
}

impl PluginHome {
    /// `marketplace add <source>`: records the marketplace and declares it in the settings of
    /// `scope`. A repository is cloned into `~/.claude/plugins/marketplaces/<name>`.
    pub(super) fn add_market(
        &self,
        text: &str,
        scope: PluginScope,
        sparse: &[String],
    ) -> Result<Report, String> {
        let mut report = Report::new("marketplace-add", "Failed to add marketplace".to_owned());
        let source = match MarketSource::parse(text, &self.cwd) {
            Ok(source) => source,
            Err((message, code)) => {
                // A source that cannot be read fails before anything is added, on its own words.
                report.failure.clear();
                return Ok(report.failed(message, code));
            }
        };
        if !sparse.is_empty() && source.clone_url().is_none() {
            report.failure.clear();
            return Ok(report.failed(
                "--sparse is only for GitHub and git marketplaces".to_owned(),
                "invalid_source",
            ));
        }
        let node = source.node().with_sparse(sparse);
        report.progress("Adding marketplace…".to_owned());
        let copies = self.plugins_dir().join("marketplaces");
        // A clone that is not moved in place is removed, whatever ends the command.
        let mut staged = None;
        let (location, catalog_file) = match &source {
            MarketSource::Directory(dir) => {
                (dir.clone(), dir.join(".claude-plugin/marketplace.json"))
            }
            MarketSource::File(file) => (file.clone(), file.clone()),
            MarketSource::GitHub(_) | MarketSource::Git(_) => {
                let url = source.clone_url().unwrap_or_default();
                let temp = copies.join(format!(".adding-{}", std::process::id()));
                staged = Some(Staged(temp.clone()));
                if let Err(message) = clone(&url, &temp, sparse) {
                    return Ok(report.failed(message, "add_failed"));
                }
                (temp.clone(), temp.join(".claude-plugin/marketplace.json"))
            }
        };
        let catalog = match read_json(&catalog_file) {
            Ok(Some(catalog)) => catalog,
            Ok(None) => {
                return Ok(report.failed(
                    format!("Marketplace file not found at {}", catalog_file.display()),
                    "add_failed",
                ));
            }
            Err(error) => return Ok(report.failed(error, "add_failed")),
        };
        let Some(name) = catalog["name"].as_str().filter(|name| one_component(name)) else {
            return Ok(report.failed(
                format!("{} has no valid name", catalog_file.display()),
                "add_failed",
            ));
        };
        let name = name.to_owned();
        let location = match source.clone_url() {
            Some(_) => {
                let target = copies.join(&name);
                super::remove_dir(&target)?;
                std::fs::rename(&location, &target)
                    .map_err(|error| format!("{}: {error}", target.display()))?;
                drop(staged);
                target
            }
            None => location,
        };
        report.field("marketplace", name.as_str());
        let known_path = self.known_file();
        let mut known = ordered::read(&known_path)?;
        let already = known.get(&name).is_some();
        known.set(
            &name,
            Node::Object(vec![
                ("source".into(), node.clone()),
                (
                    "installLocation".into(),
                    Node::Scalar(location.display().to_string().into()),
                ),
                ("lastUpdated".into(), Node::Scalar(now().into())),
            ]),
        );
        ordered::write(&known_path, &known, Ending::Brace)?;
        let mut settings = self.settings()?;
        settings.declare_market(scope, &name, node)?;
        settings.save()?;
        Ok(report.ok(match already {
            true => format!(
                "Marketplace '{name}' already on disk — declared in {} settings",
                scope.name()
            ),
            false => format!(
                "Successfully added marketplace: {name} (declared in {} settings)",
                scope.name()
            ),
        }))
    }

    /// `marketplace update [name]`: pulls the copy of a repository marketplace and stamps
    /// `lastUpdated`; a folder or file marketplace is read in place and only stamped.
    pub(super) fn update_markets(&self, name: Option<&str>) -> Result<Report, String> {
        let mut report = Report::new(
            "marketplace-update",
            "Failed to update marketplace".to_owned(),
        );
        let known_path = self.known_file();
        let mut known = ordered::read(&known_path)?;
        let names = match name {
            Some(name) if known.get(name).is_none() => {
                return Ok(
                    report.failed(format!("Marketplace '{name}' not found"), "not_configured")
                );
            }
            Some(name) => vec![name.to_owned()],
            None => known.keys().into_iter().map(str::to_owned).collect(),
        };
        if names.is_empty() {
            return Ok(report.ok("No marketplaces configured".to_owned()));
        }
        match name {
            Some(name) => report.progress(format!("Updating marketplace: {name}…")),
            None => report.progress("Updating all marketplaces…".to_owned()),
        }
        let mut failures = Vec::new();
        for each in &names {
            let Some(entry) = known.get(each).cloned() else {
                continue;
            };
            let repository = matches!(
                entry
                    .get("source")
                    .and_then(|s| s.get("source"))
                    .and_then(Node::as_str),
                Some("github" | "git")
            );
            if repository {
                let location = entry
                    .get("installLocation")
                    .and_then(Node::as_str)
                    .unwrap_or_default();
                let dir = Path::new(location);
                let pulled = git(dir, &["fetch", "--quiet", "--depth", "1", "origin"])
                    .and_then(|_| git(dir, &["reset", "--quiet", "--hard", "FETCH_HEAD"]));
                if let Err(error) = pulled {
                    failures.push(format!("{each}: {error}"));
                    continue;
                }
            }
            if let Some(entry) = known.entry(each) {
                entry.set("lastUpdated", Node::Scalar(now().into()));
            }
        }
        ordered::write(&known_path, &known, Ending::Brace)?;
        if !failures.is_empty() {
            return Ok(report.failed(failures.join("\n"), "update_failed"));
        }
        Ok(report.ok(match name {
            Some(name) => format!("Successfully updated marketplace: {name}"),
            None => format!("Successfully updated {} marketplace(s)", names.len()),
        }))
    }

    /// `install <plugin>[@<marketplace>]`: copies the plugin from its marketplace, records the
    /// install for `scope` and enables it there.
    pub(super) fn install(
        &self,
        arg: &str,
        scope: PluginScope,
        config: &[String],
    ) -> Result<Report, String> {
        self.install_within(arg, scope, None, config)
    }

    /// `install`, for a plugin that must be in version `range` (a dependency's) when given: its
    /// dependencies are installed after it, from the marketplace that holds it.
    fn install_within(
        &self,
        arg: &str,
        scope: PluginScope,
        range: Option<&str>,
        config: &[String],
    ) -> Result<Report, String> {
        let mut report = Report::new("install", format!("Failed to install plugin \"{arg}\""));
        report.progress(format!("Installing plugin \"{arg}\"..."));
        report.field("plugin", arg);
        let known = read_json(&self.known_file())?.unwrap_or_default();
        let name = name_of(arg);
        let market = match arg.split_once('@') {
            Some((_, market)) => Some(market.to_owned()),
            None => known.as_object().and_then(|markets| {
                markets
                    .keys()
                    .find(|market| {
                        Market::open(&known, market).is_some_and(|m| m.entry(name).is_some())
                    })
                    .cloned()
            }),
        };
        let Some(market_name) = market else {
            report.field("scope", scope.name());
            return Ok(report.failed(
                format!("Plugin \"{name}\" not found in any configured marketplace"),
                "not_found",
            ));
        };
        let Some(market) =
            Market::open(&known, &market_name).filter(|market| market.entry(name).is_some())
        else {
            report.field("scope", scope.name());
            return Ok(report.failed(
                format!(
                    "Plugin \"{name}\" not found in marketplace \"{market_name}\". Your local copy \
                     may be out of date — try `claude plugin marketplace update {market_name}`."
                ),
                "not_found",
            ));
        };
        let id = format!("{name}@{market_name}");
        report.field("pluginId", id.as_str());
        report.field("scope", scope.name());
        let path = self.installed_file();
        let mut installed = ordered::read(&path)?;
        if installed.get("version").is_none() {
            installed.set("version", Node::Scalar(2.into()));
        }
        let project = (scope != PluginScope::User).then(|| self.root.display().to_string());
        let same_install = |entry: &Node| {
            entry.get("scope").and_then(Node::as_str) == Some(scope.name())
                && entry.get("projectPath").and_then(Node::as_str) == project.as_deref()
        };
        let present = match installed.get("plugins").and_then(|all| all.get(&id)) {
            Some(Node::Array(entries)) => entries.iter().find(|entry| same_install(entry)).cloned(),
            _ => None,
        };
        // The catalog may list several versions of the plugin: the newest one this Claude Code
        // and `range` accept is installed, else the newest one's refusal is reported.
        let mut refusal = None;
        let mut chosen = None;
        let accepted = match installed.get("plugins").and_then(|all| all.get(&id)) {
            Some(Node::Array(entries)) => entries
                .iter()
                .find_map(|entry| entry.get("sourceCommand").and_then(Node::as_str))
                .map(str::to_owned),
            _ => None,
        };
        for candidate in newest_first(market.entries(name)) {
            let source =
                match self.source_of(&market, &market_name, &id, candidate, accepted.as_deref()) {
                    Ok(source) => source,
                    Err(Sourcing::Refused(refusal)) => return Ok(report.refused(refusal)),
                    Err(Sourcing::Failed(error)) => return Err(error),
                };
            let manifest = read_json(&source.dir.join(".claude-plugin/plugin.json"))
                .ok()
                .flatten()
                .unwrap_or_default();
            if let Some(reason) = engine_failure(&manifest) {
                refusal.get_or_insert((format!("Plugin \"{id}\" {reason}"), "incompatible"));
                continue;
            }
            if let Some(range) = range {
                let available = plugin_version(&source.dir, candidate, None);
                if !satisfies(&available, range) {
                    refusal.get_or_insert((
                        format!("Plugin \"{id}\" is {available}, which is outside {range}"),
                        "incompatible_version",
                    ));
                    continue;
                }
            }
            chosen = Some((candidate.clone(), source));
            break;
        }
        let Some((entry, source)) = chosen else {
            let (message, code) = refusal.unwrap_or((String::new(), "not_found"));
            return Ok(report.failed(message, code));
        };
        if let Some(present) = present {
            let version = present.get("version").and_then(Node::as_str).unwrap_or("");
            report.extra("installedVersion", Node::Scalar(version.into()));
            let available = plugin_version(&source.dir, &entry, None);
            report.extra("availableVersion", Node::Scalar(available.into()));
            let mut message = format!(
                "Plugin \"{id}\" is already installed (scope: {})",
                scope.name()
            );
            if market.is_folder() {
                message.push_str(&format!(
                    " — it loads in place from {}, so edits there take effect at the next session \
                     start or /reload-plugins",
                    source.dir.display()
                ));
            }
            return Ok(report.ok(message));
        }
        let sha = head_of(&source.dir);
        let version = plugin_version(&source.dir, &entry, sha.as_deref());
        // The folder made, and replaced, is named from the catalog and the manifest: each part
        // stays one plain name, so that it never lands outside the cache.
        if let Some(part) = [market_name.as_str(), name, version.as_str()]
            .into_iter()
            .find(|part| !one_component(part))
        {
            return Ok(report.failed(
                format!("\"{part}\" cannot name a folder of the plugin cache"),
                "invalid_name",
            ));
        }
        let target = self
            .plugins_dir()
            .join("cache")
            .join(&market_name)
            .join(name)
            .join(&version);
        // The copy is made beside the folder, then put in its place: a copy that fails leaves
        // the previous one, which another scope may use.
        let staging =
            Staged(target.with_file_name(format!(".{version}.tmp-{}", std::process::id())));
        source.place(&staging.0)?;
        super::remove_dir(&target)?;
        std::fs::rename(&staging.0, &target)
            .map_err(|error| format!("{}: {error}", target.display()))?;
        let at = now();
        let text = |value: &str| Node::Scalar(value.into());
        let mut record = vec![
            ("scope".to_owned(), text(scope.name())),
            (
                "installPath".to_owned(),
                text(&target.display().to_string()),
            ),
            ("version".to_owned(), text(&version)),
            ("installedAt".to_owned(), text(&at)),
            ("lastUpdated".to_owned(), text(&at)),
        ];
        record.extend(sha.map(|sha| ("gitCommitSha".to_owned(), text(&sha))));
        record.extend(
            source
                .grant
                .as_ref()
                .map(|grant| ("sourceCommand".to_owned(), text(grant))),
        );
        record.extend(project.map(|project| ("projectPath".to_owned(), text(&project))));
        let entries = installed
            .entry("plugins")
            .and_then(|all| all.entry(&id))
            .ok_or_else(|| format!("{}: plugins is not an object", path.display()))?;
        if !matches!(entries, Node::Array(_)) {
            *entries = Node::Array(Vec::new());
        }
        if let Some(entries) = entries.items_mut() {
            entries.push(Node::Object(record));
        }
        ordered::write(&path, &installed, Ending::Brace)?;
        let mut settings = self.settings()?;
        settings.enable(scope, &id, true)?;
        // `userConfig` options with a default are saved as the user's values; those without one
        // are left to `pluginConfigs`, and named so that they are not forgotten.
        let manifest = read_json(&target.join(".claude-plugin/plugin.json"))?.unwrap_or_default();
        let mut missing = Vec::new();
        for (key, option) in manifest["userConfig"].as_object().into_iter().flatten() {
            let default = match &option["default"] {
                Value::String(text) => Some(Node::Scalar(text.as_str().into())),
                Value::Bool(on) => Some(Node::Scalar((*on).into())),
                Value::Number(number) => number.as_i64().map(|n| Node::Scalar(n.into())),
                _ => None,
            };
            let given = config
                .iter()
                .rev()
                .find_map(|pair| pair.split_once('=').filter(|(name, _)| name == key));
            match default {
                _ if given.is_some() => {
                    let value = typed(option, given.map_or("", |(_, value)| value));
                    settings.default_option(scope, &id, key, value)?
                }
                Some(default) => settings.default_option(scope, &id, key, default)?,
                None if option["required"].as_bool() == Some(true) => {
                    match ask_option(&id, key, option, self.can_ask()) {
                        Some(value) => settings.default_option(scope, &id, key, value)?,
                        None => missing.push(key.as_str()),
                    }
                }
                None => {}
            }
        }
        settings.save()?;
        for (key, required) in [("dependencies", true), ("optionalDependencies", false)] {
            for (dependency, range) in dependencies(&manifest, key) {
                let wanted = match dependency.contains('@') {
                    true => dependency,
                    false => format!("{dependency}@{market_name}"),
                };
                let done = self.install_within(&wanted, scope, range.as_deref(), &[])?;
                if !done.succeeded() && required {
                    return Ok(report.failed(
                        format!(
                            "Plugin \"{id}\" is installed, but its dependency {wanted} is not: {}",
                            done.message()
                        ),
                        "dependency_failed",
                    ));
                }
            }
        }
        let mut message = format!(
            "Successfully installed plugin: {id} (scope: {})",
            scope.name()
        );
        if !missing.is_empty() {
            message.push_str(&format!(
                " — set its required options in pluginConfigs[\"{id}\"].options: {}",
                missing.join(", ")
            ));
        }
        Ok(report.ok(message))
    }
}

/// Why the folder of a plugin could not be had.
pub(super) enum Sourcing {
    /// A command source that was not accepted, or whose run failed: the report says it.
    Refused(Refusal),
    Failed(String),
}

impl From<String> for Sourcing {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl PluginHome {
    /// The folder of the plugin `id` of `entry`; a command source is shown, run once accepted
    /// (`accepted` is the grant of a copy already installed), and its output checked.
    pub(super) fn source_of(
        &self,
        market: &Market,
        market_name: &str,
        id: &str,
        entry: &Value,
        accepted: Option<&str>,
    ) -> Result<PluginSource, Sourcing> {
        let Some(command) = CommandSource::of(entry) else {
            return Ok(market.plugin_source(entry, self.can_ask())?);
        };
        let consent = self
            .consent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        command
            .consent(
                id,
                market_name,
                &market.revision(),
                accepted,
                &consent,
                self.can_ask(),
                &mut std::io::stderr(),
            )
            .map_err(Sourcing::Refused)?;
        let dir = command
            .produce(market.location())
            .map_err(Sourcing::Refused)?;
        Ok(PluginSource {
            dir,
            _clone: None,
            link: command.link,
            grant: Some(command.grant()),
        })
    }
}

/// A marketplace that `known_marketplaces.json` records, with its catalog.
pub(super) struct Market {
    location: PathBuf,
    folder: bool,
    catalog: Value,
}

impl Market {
    pub(super) fn open(known: &Value, name: &str) -> Option<Self> {
        let entry = known.get(name)?;
        let location = PathBuf::from(
            entry["installLocation"]
                .as_str()
                .or_else(|| entry["source"]["path"].as_str())?,
        );
        let kind = entry["source"]["source"].as_str();
        let catalog_file = match kind {
            Some("file") => location.clone(),
            _ => location.join(".claude-plugin/marketplace.json"),
        };
        let catalog = read_json(&catalog_file).ok()??;
        let location = match kind {
            Some("file") => location.parent()?.to_path_buf(),
            _ => location,
        };
        Some(Self {
            location,
            folder: kind == Some("directory"),
            catalog,
        })
    }

    pub(super) fn is_folder(&self) -> bool {
        self.folder
    }

    pub(super) fn entry(&self, name: &str) -> Option<&Value> {
        self.catalog["plugins"]
            .as_array()?
            .iter()
            .find(|plugin| plugin["name"] == name)
    }

    /// Every catalog entry of plugin `name`, one per version.
    fn entries(&self, name: &str) -> Vec<&Value> {
        self.catalog["plugins"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|plugin| plugin["name"] == name)
            .collect()
    }

    /// What the catalog is at: its commit when the marketplace is a clone, else a digest of it.
    pub(super) fn revision(&self) -> String {
        match head_of(&self.location) {
            Some(sha) => format!("gcs:{sha}"),
            None => {
                use sha2::Digest;
                let digest = sha2::Sha256::digest(self.catalog.to_string().as_bytes());
                let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                format!("sha256:{hex}")
            }
        }
    }

    pub(super) fn location(&self) -> &Path {
        &self.location
    }

    /// The folder holding the plugin of `entry`: a path in the marketplace, or a repository
    /// cloned for the install.
    pub(super) fn plugin_source(&self, entry: &Value, ask: bool) -> Result<PluginSource, String> {
        let root = self.catalog["metadata"]["pluginRoot"]
            .as_str()
            .map_or_else(|| self.location.clone(), |root| self.location.join(root));
        match &entry["source"] {
            Value::String(path) => {
                let base = match path.starts_with("./") {
                    true => &self.location,
                    false => &root,
                };
                Ok(PluginSource::local(
                    base.join(path.trim_start_matches("./")),
                ))
            }
            Value::Object(source)
                if source.get("source").and_then(Value::as_str) == Some("npm") =>
            {
                let package = source
                    .get("package")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("unsupported plugin source: {}", entry["source"]))?;
                PluginSource::packed(
                    package,
                    source.get("version").and_then(Value::as_str),
                    source.get("registry").and_then(Value::as_str),
                    ask,
                )
            }
            Value::Object(source) => {
                let url = match source.get("source").and_then(Value::as_str) {
                    Some("github") => source
                        .get("repo")
                        .and_then(Value::as_str)
                        .map(|repo| format!("https://github.com/{repo}.git")),
                    Some("url" | "git" | "git-subdir") => {
                        source.get("url").and_then(Value::as_str).map(str::to_owned)
                    }
                    _ => None,
                }
                .ok_or_else(|| format!("unsupported plugin source: {}", entry["source"]))?;
                let mut cloned =
                    PluginSource::cloned(&url, source.get("ref").and_then(Value::as_str), ask)?;
                if let Some(path) = source.get("path").and_then(Value::as_str) {
                    let inside = Path::new(path)
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)));
                    if !inside {
                        return Err(format!("unsupported plugin source: {}", entry["source"]));
                    }
                    cloned.dir = cloned.dir.join(path);
                }
                Ok(cloned)
            }
            other => Err(format!("unsupported plugin source: {other}")),
        }
    }
}

/// The folder a plugin is copied from; a clone made for it is removed when this is dropped.
pub(super) struct PluginSource {
    pub(super) dir: PathBuf,
    _clone: Option<tempfile::TempDir>,
    /// The folder is linked into the cache, not copied (a command source of mode `link`).
    link: bool,
    /// The acceptance of the command that made the folder, for the install record.
    pub(super) grant: Option<String>,
}

impl PluginSource {
    fn local(dir: PathBuf) -> Self {
        Self {
            dir,
            _clone: None,
            link: false,
            grant: None,
        }
    }

    /// Puts the plugin at `to`: a copy, or a link to the folder a command made.
    pub(super) fn place(&self, to: &Path) -> Result<(), String> {
        if !self.link {
            return copy_dir(&self.dir, to);
        }
        #[cfg(unix)]
        return std::os::unix::fs::symlink(&self.dir, to)
            .map_err(|error| format!("{}: {error}", to.display()));
        #[cfg(not(unix))]
        Err("plugin command source link mode unsupported on windows".to_owned())
    }

    /// The tarball of an npm package, unpacked in a folder made for the install.
    fn packed(
        package: &str,
        version: Option<&str>,
        registry: Option<&str>,
        ask: bool,
    ) -> Result<Self, String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let spec = match version {
            Some(version) => format!("{package}@{version}"),
            None => package.to_owned(),
        };
        confirm(&format!("npm pack {spec}"), ask)?;
        let mut pack = Command::new("npm");
        pack.args(["pack", "--silent", "--pack-destination"])
            .arg(temp.path())
            .arg(&spec);
        if let Some(registry) = registry {
            pack.args(["--registry", registry]);
        }
        let output =
            tmrw_sandbox::MemoryCap::confined_std(tmrw_sandbox::ProcessClass::Plugin, pack)
                .output()
                .map_err(|error| format!("npm cannot run: {error}"))?;
        if !output.status.success() {
            return Err(format!("Failed to download npm package {spec}"));
        }
        let tarball = String::from_utf8_lossy(&output.stdout)
            .lines()
            .last()
            .unwrap_or_default()
            .trim()
            .to_owned();
        let dir = temp.path().join("plugin");
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let mut untar = Command::new("tar");
        untar
            .arg("-xzf")
            .arg(temp.path().join(&tarball))
            .args(["--strip-components=1", "-C"])
            .arg(&dir);
        let status =
            tmrw_sandbox::MemoryCap::confined_std(tmrw_sandbox::ProcessClass::Plugin, untar)
                .status()
                .map_err(|error| format!("tar cannot run: {error}"))?;
        if !status.success() {
            return Err(format!("Failed to unpack npm package {spec}"));
        }
        Ok(Self {
            dir,
            _clone: Some(temp),
            link: false,
            grant: None,
        })
    }

    fn cloned(url: &str, reference: Option<&str>, ask: bool) -> Result<Self, String> {
        confirm(&format!("git clone {url}"), ask)?;
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let dir = temp.path().join("plugin");
        clone(url, &dir, &[])?;
        if let Some(reference) = reference {
            git(&dir, &["checkout", "--quiet", reference])?;
        }
        Ok(Self {
            dir,
            _clone: Some(temp),
            link: false,
            grant: None,
        })
    }
}

/// A folder being made; removed when dropped unless it was moved in place.
pub(super) struct Staged(pub(super) PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Whether `text` is one plain path component: not empty, no separator, not `.` nor `..`.
/// Asks on the terminal whether the command that fetches a plugin may run; without a terminal
/// nobody can answer, and it runs.
fn confirm(command: &str, ask: bool) -> Result<(), String> {
    use std::io::{IsTerminal, Write};
    let stdin = std::io::stdin();
    if !ask || !stdin.is_terminal() {
        return Ok(());
    }
    eprint!("This plugin is installed by running `{command}`. Run it? [y/N] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    stdin
        .read_line(&mut answer)
        .map_err(|error| error.to_string())?;
    match answer.trim().to_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => Err("Installation cancelled: the install command was not confirmed".into()),
    }
}

/// The value of a required `userConfig` option asked on the terminal; `None` when nobody can
/// answer (no terminal) or the answer is empty.
fn ask_option(id: &str, key: &str, option: &Value, ask: bool) -> Option<Node> {
    use std::io::{IsTerminal, Write};
    let stdin = std::io::stdin();
    if !ask || !stdin.is_terminal() {
        return None;
    }
    let title = option["title"].as_str().unwrap_or(key);
    let mut line = format!("{id}: {title}");
    if let Some(about) = option["description"].as_str() {
        line.push_str(&format!(" ({about})"));
    }
    eprint!("{line}: ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    stdin.read_line(&mut answer).ok()?;
    let answer = answer.trim();
    if answer.is_empty() {
        return None;
    }
    Some(typed(option, answer))
}

/// `answer` as the type `option` declares.
fn typed(option: &Value, answer: &str) -> Node {
    match option["type"].as_str() {
        Some("number") => answer
            .parse::<i64>()
            .map_or_else(|_| Node::Scalar(answer.into()), |n| Node::Scalar(n.into())),
        Some("boolean") => Node::Scalar(matches!(answer, "true" | "yes" | "y" | "1").into()),
        _ => Node::Scalar(answer.into()),
    }
}

pub(super) fn one_component(text: &str) -> bool {
    !text.is_empty() && !text.contains(['/', '\\', '\0']) && text != "." && text != ".."
}

/// The version an install is recorded under: the manifest's, else the catalog entry's, else the
/// commit's first twelve digits, else `unknown`.
pub(super) fn plugin_version(dir: &Path, entry: &Value, sha: Option<&str>) -> String {
    read_json(&dir.join(".claude-plugin/plugin.json"))
        .ok()
        .flatten()
        .and_then(|manifest| manifest["version"].as_str().map(str::to_owned))
        .or_else(|| entry["version"].as_str().map(str::to_owned))
        .or_else(|| sha.map(|sha| sha.chars().take(12).collect()))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// The commit `dir` is at, when it is in a git repository.
pub(super) fn head_of(dir: &Path) -> Option<String> {
    git(dir, &["rev-parse", "HEAD"]).ok()
}

fn clone(url: &str, into: &Path, sparse: &[String]) -> Result<(), String> {
    if let Some(parent) = into.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut clone = Command::new("git");
    clone
        .args(["clone", "--quiet", "--depth", "1"])
        .args(if sparse.is_empty() {
            &[][..]
        } else {
            &["--filter=blob:none", "--sparse"][..]
        })
        .arg(url)
        .arg(into)
        .env("GIT_TERMINAL_PROMPT", "0");
    let status = tmrw_sandbox::MemoryCap::confined_std(tmrw_sandbox::ProcessClass::Plugin, clone)
        .status()
        .map_err(|error| format!("git cannot run: {error}"))?;
    if !status.success() {
        return Err(format!("Failed to clone {url}"));
    }
    if !sparse.is_empty() {
        let mut args = vec!["sparse-checkout", "set", "--cone"];
        args.extend(sparse.iter().map(String::as_str));
        git(into, &args).map_err(|error| format!("Failed to set sparse paths: {error}"))?;
    }
    Ok(())
}

/// The trimmed output of `git -C dir args`.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|error| format!("git cannot run: {error}"))?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned()),
        false => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
    }
}

/// Copies the folder `from` to `to`, but its `.git`; symbolic links stay links.
pub(super) fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    let fail = |path: &Path, error: std::io::Error| format!("{}: {error}", path.display());
    std::fs::create_dir_all(to).map_err(|error| fail(to, error))?;
    for entry in std::fs::read_dir(from).map_err(|error| fail(from, error))? {
        let entry = entry.map_err(|error| fail(from, error))?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(|error| fail(&source, error))?;
        if entry.file_name() == ".git" {
            continue;
        }
        if kind.is_symlink() {
            let link = std::fs::read_link(&source).map_err(|error| fail(&source, error))?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(link, &target).map_err(|error| fail(&target, error))?;
            #[cfg(not(unix))]
            let _ = link;
        } else if kind.is_dir() {
            copy_dir(&source, &target)?;
        } else {
            std::fs::copy(&source, &target).map_err(|error| fail(&source, error))?;
        }
    }
    Ok(())
}

/// Now, as Claude Code writes it: `2026-12-02T13:24:37.016Z`.
pub(super) fn now() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    let (seconds, millis) = (millis / 1000, millis % 1000);
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}
