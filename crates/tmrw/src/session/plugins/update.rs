//! `tmrw plugin update`, as `claude plugin update` 2.1.330: the install of a scope moved to the
//! version its marketplace now holds, copied beside the previous one and recorded in
//! `installed_plugins.json`.

use super::super::range::engine_failure;
use super::super::read_json;
use super::install::{Market, Sourcing, Staged, head_of, now, one_component, plugin_version};
use super::{Ending, Node, PluginHome, Report, name_of, ordered};

/// The scopes `--scope` names, the first being the one an update without it prefers.
const SCOPES: [&str; 4] = ["local", "project", "user", "managed"];

impl PluginHome {
    /// `update <plugin> [--scope]`: the version of the install, then the marketplace's.
    pub(super) fn update(&self, arg: &str, scope: Option<&str>) -> Result<Report, String> {
        let mut report = Report::new("update", format!("Failed to update plugin \"{arg}\""));
        if let Some(scope) = scope.filter(|scope| !SCOPES.contains(scope)) {
            report.failure.clear();
            return Ok(report.failed(
                format!("Unknown scope \"{scope}\". Use one of: user, project, local, managed"),
                "invalid_scope",
            ));
        }
        let place = scope.map_or(String::new(), |scope| format!(" at {scope} scope"));
        report.progress_lines(format!(
            "Checking for updates for plugin \"{arg}\"{place}…\n"
        ));
        report.field("plugin", arg);
        let name = name_of(arg);
        let path = self.installed_file();
        let mut installed = ordered::read(&path)?;
        let id = match arg.contains('@') {
            true => Some(arg.to_owned()),
            false => installed
                .get("plugins")
                .map(|all| all.keys())
                .into_iter()
                .flatten()
                .find(|id| name_of(id) == arg)
                .map(str::to_owned),
        };
        let records = id
            .as_deref()
            .and_then(|id| installed.get("plugins")?.get(id));
        let Some(records @ Node::Array(_)) = records else {
            if let Some(id) = id.filter(|_| arg.contains('@')) {
                report.field("pluginId", id);
            }
            return Ok(report.failed(
                format!("Plugin \"{name}\" is not installed"),
                "not_installed",
            ));
        };
        let id = id.unwrap_or_default();
        report.field("pluginId", id.as_str());
        let Node::Array(records) = records else {
            return Ok(report);
        };
        let project = self.root.display().to_string();
        let mine = |record: &Node| {
            let own = record.get("scope").and_then(Node::as_str);
            let place = record.get("projectPath").and_then(Node::as_str);
            matches!(own, Some("user" | "managed")) || place == Some(project.as_str())
        };
        let chosen = SCOPES
            .iter()
            .filter(|each| scope.is_none_or(|scope| scope == **each))
            .find_map(|each| {
                records.iter().position(|record| {
                    record.get("scope").and_then(Node::as_str) == Some(each) && mine(record)
                })
            });
        let Some(at) = chosen else {
            let wanted = scope.unwrap_or_default();
            report.field("scope", wanted);
            let place = match matches!(wanted, "project" | "local") {
                true => format!(" ({project})"),
                false => String::new(),
            };
            return Ok(report.failed(
                format!("Plugin \"{name}\" is not installed at scope {wanted}{place}"),
                "not_installed_at_scope",
            ));
        };
        let record = records[at].clone();
        let scope = record.get("scope").and_then(Node::as_str).unwrap_or("user");
        let old = record
            .get("version")
            .and_then(Node::as_str)
            .unwrap_or("unknown");
        report.field("scope", scope);
        let market_name = id.split_once('@').map_or("", |(_, market)| market);
        let known = read_json(&self.known_file())?.unwrap_or_default();
        let Some(market) = Market::open(&known, market_name) else {
            return Ok(report.failed(
                format!("Marketplace \"{market_name}\" not found"),
                "marketplace_not_found",
            ));
        };
        let Some(entry) = market.entry(name).cloned() else {
            return Ok(report.failed(
                format!("Plugin \"{name}\" not found in marketplace \"{market_name}\""),
                "not_found",
            ));
        };
        let accepted = record.get("sourceCommand").and_then(Node::as_str);
        let source = match self.source_of(&market, market_name, &id, &entry, accepted) {
            Ok(source) => source,
            Err(Sourcing::Refused(refusal)) => return Ok(report.refused(refusal)),
            Err(Sourcing::Failed(error)) => return Err(error),
        };
        let manifest = read_json(&source.dir.join(".claude-plugin/plugin.json"))
            .ok()
            .flatten()
            .unwrap_or_default();
        if let Some(reason) = engine_failure(&manifest) {
            return Ok(report.failed(format!("Plugin \"{id}\" {reason}"), "incompatible"));
        }
        let sha = head_of(&source.dir);
        let version = plugin_version(&source.dir, &entry, sha.as_deref());
        let text = |value: &str| Node::Scalar(value.into());
        if version == old {
            if market.is_folder() {
                report.progress_lines(format!(
                    "Checking for updates for plugin \"{arg}\"{place}…\n{name} is read from its \
                     folder, {}: nothing to update. Edits there take effect at the next session \
                     start or /reload-plugins.\n",
                    source.dir.display()
                ));
            }
            report.extra("updateOutcome", text("up_to_date"));
            report.extra("oldVersion", text(old));
            report.extra("newVersion", text(&version));
            return Ok(report.ok(format!(
                "{name} is already at the latest version ({version})."
            )));
        }
        if let Some(part) = [market_name, name, version.as_str()]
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
            .join(market_name)
            .join(name)
            .join(&version);
        let staging =
            Staged(target.with_file_name(format!(".{version}.tmp-{}", std::process::id())));
        source.place(&staging.0)?;
        super::remove_dir(&target)?;
        std::fs::rename(&staging.0, &target)
            .map_err(|error| format!("{}: {error}", target.display()))?;
        let slot = installed
            .entry("plugins")
            .and_then(|all| all.entry(&id))
            .and_then(Node::items_mut)
            .and_then(|records| records.get_mut(at))
            .ok_or_else(|| format!("{}: plugins is not an object", path.display()))?;
        slot.set("installPath", text(&target.display().to_string()));
        slot.set("version", text(&version));
        slot.set("lastUpdated", text(&now()));
        if let Some(sha) = sha {
            slot.set("gitCommitSha", text(&sha));
        }
        if let Some(grant) = &source.grant {
            slot.set("sourceCommand", text(grant));
        }
        ordered::write(&path, &installed, Ending::Brace)?;
        report.extra("updateOutcome", text("updated"));
        report.extra("oldVersion", text(old));
        report.extra("newVersion", text(&version));
        Ok(report.ok(format!(
            "Plugin \"{name}\" updated from {old} to {version} for scope {scope}. Restart to \
             apply changes."
        )))
    }
}
