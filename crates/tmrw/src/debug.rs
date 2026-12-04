//! `tmrw debug`: what tmrw sees of the machine and the project, read from the real state.
//! Nothing is written.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde_json::{Map, Value};
use tmrw_config::{Dirs, Schema, SettingsStore};
use tmrw_policy::SettingsFiles;
use tmrw_tools::{ExtensionRoots, Skills};

use crate::cli::DebugCommand;
use crate::model_settings::ModelSettings;

/// The folder a debug report is about, and the directories of tmrw.
pub struct Debug {
    cwd: PathBuf,
    dirs: Dirs,
    home: Option<PathBuf>,
}

impl Debug {
    pub fn new(cwd: PathBuf, dirs: Dirs) -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Self { cwd, dirs, home }
    }

    /// Prints the report of `command`.
    ///
    /// # Errors
    /// The report cannot be written, or a setting cannot be read.
    pub fn run(&self, command: &DebugCommand, out: &mut impl Write) -> Result<(), String> {
        let written = match command {
            DebugCommand::Agent => self.agent(out),
            DebugCommand::Config => return self.config(out),
            DebugCommand::File { path } => self.file(path, out),
            DebugCommand::Lsp => self.lsp(out),
            DebugCommand::Ripgrep => self.ripgrep(out),
            DebugCommand::Scrap => return self.scrap(out),
            DebugCommand::Skill => self.skill(out),
            DebugCommand::Snapshot => self.snapshot(out),
            DebugCommand::Startup => self.startup(out),
        };
        written.map_err(|error| error.to_string())
    }

    fn store(&self) -> SettingsStore {
        SettingsStore::open(Schema::builtin(), &self.cwd, self.dirs.config())
    }

    fn user_dirs(&self) -> Vec<PathBuf> {
        let home = self.home.iter();
        std::iter::once(self.dirs.config().to_path_buf())
            .chain(home.flat_map(|home| [home.join(".agents"), home.join(".claude")]))
            .collect()
    }

    fn agent(&self, out: &mut impl Write) -> std::io::Result<()> {
        let settings = ModelSettings::read(&self.cwd, self.dirs.config());
        writeln!(
            out,
            "default model: {}",
            settings.default_model().unwrap_or("(none)")
        )?;
        let project = [".tmrw", ".agents", ".claude"].map(|name| self.cwd.join(name));
        for root in project.into_iter().chain(self.user_dirs()) {
            let Ok(entries) = std::fs::read_dir(root.join("agents")) else {
                continue;
            };
            for entry in entries
                .flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
            {
                writeln!(
                    out,
                    "agent {}: {}",
                    entry
                        .path()
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy(),
                    entry.path().display()
                )?;
            }
        }
        Ok(())
    }

    /// The settings files as a session reads them (tmrw's, `~/.claude`, the project's, the local
    /// ones), merged from the least specific to the most: objects merge, lists add up, other
    /// values are replaced.
    fn config(&self, out: &mut impl Write) -> Result<(), String> {
        let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.home.as_ref().map(|home| home.join(".claude")));
        let mut merged = Value::Object(Map::new());
        let user = SettingsFiles::read_user_tmrw(self.dirs.config());
        let rest = claude_dir.map(|dir| SettingsFiles::read(&self.cwd, &dir));
        for found in std::iter::once(&user).chain(rest.as_ref()) {
            if let Some(why) = found.unreadable() {
                return Err(why.to_string());
            }
            for file in found.files() {
                let value = serde_json::from_str::<Value>(file.json())
                    .map_err(|error| format!("{}: {error}", file.path().display()))?;
                merge(&mut merged, value);
            }
        }
        let text = serde_json::to_string_pretty(&merged).map_err(|error| error.to_string())?;
        writeln!(out, "{text}").map_err(|error| error.to_string())
    }

    fn file(&self, path: &Path, out: &mut impl Write) -> std::io::Result<()> {
        let path = self.cwd.join(path);
        writeln!(out, "path: {}", path.display())?;
        match std::fs::metadata(&path) {
            Ok(meta) => writeln!(out, "size: {} bytes", meta.len())?,
            Err(error) => writeln!(out, "unreadable: {error}")?,
        }
        let ignored = Command::new("git")
            .current_dir(&self.cwd)
            .args(["check-ignore", "-q"])
            .arg(&path)
            .status()
            .is_ok_and(|status| status.success());
        writeln!(out, "ignored by git: {ignored}")
    }

    /// The language servers of the plugins, and whether the program of each is found.
    fn lsp(&self, out: &mut impl Write) -> std::io::Result<()> {
        let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| self.home.as_ref().map(|home| home.join(".claude")));
        let mut warnings = Vec::new();
        let servers = crate::session::plugin_lsp_servers(
            &self.cwd,
            claude.as_deref(),
            self.dirs.config(),
            &mut warnings,
        );
        if servers.is_empty() {
            writeln!(out, "No language server: no plugin declares one.")?;
        }
        for (name, config) in &servers {
            let found = Self::program(config.command());
            let status = found.map_or_else(
                || "program not found".to_owned(),
                |path| format!("found at {}", path.display()),
            );
            let extensions: Vec<&str> = config.extensions().collect();
            writeln!(
                out,
                "{name}: {} ({status}); handles {}",
                config.command(),
                extensions.join(", ")
            )?;
        }
        warnings
            .iter()
            .try_for_each(|warning| writeln!(out, "warning: {warning}"))
    }

    /// The file `program` names, or the first of `PATH` that holds it.
    fn program(program: &str) -> Option<PathBuf> {
        let path = Path::new(program);
        if path.components().count() > 1 {
            return path.is_file().then(|| path.to_path_buf());
        }
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file())
    }

    fn ripgrep(&self, out: &mut impl Write) -> std::io::Result<()> {
        match Command::new("rg").arg("--version").output() {
            Ok(found) => out.write_all(&found.stdout),
            Err(error) => writeln!(out, "rg not found: {error}"),
        }
    }

    fn scrap(&self, out: &mut impl Write) -> Result<(), String> {
        let journal = self.dirs.journal();
        let db = rusqlite::Connection::open_with_flags(
            &journal,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|error| format!("{}: {error}", journal.display()))?;
        let mut query = db
            .prepare(
                "SELECT cwd, COUNT(*) FROM sessions GROUP BY cwd ORDER BY MAX(created_at) DESC",
            )
            .map_err(|error| error.to_string())?;
        let rows = query
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|error| error.to_string())?;
        for (cwd, count) in rows.flatten() {
            writeln!(out, "{cwd}: {count} sessions").map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn skill(&self, out: &mut impl Write) -> std::io::Result<()> {
        let skills = Skills::load(&ExtensionRoots::new(&self.cwd, &self.user_dirs()));
        for def in skills.iter() {
            let origin = if def.is_bundled() {
                "bundled".into()
            } else {
                def.file().display().to_string()
            };
            writeln!(out, "{}: {origin}", def.name())?;
        }
        Ok(())
    }

    fn snapshot(&self, out: &mut impl Write) -> std::io::Result<()> {
        let git_dir = self.dirs.data().join("shadow");
        writeln!(out, "shadow repository: {}", git_dir.display())?;
        if !git_dir.exists() {
            return writeln!(out, "absent: no turn changed files yet");
        }
        let tracked = Command::new("git")
            .arg("--git-dir")
            .arg(&git_dir)
            .arg("--work-tree")
            .arg(&self.cwd)
            .arg("ls-files")
            .output()?;
        writeln!(
            out,
            "tracked files: {}",
            tracked
                .stdout
                .split(|b| *b == b'\n')
                .filter(|l| !l.is_empty())
                .count()
        )
    }

    fn startup(&self, out: &mut impl Write) -> std::io::Result<()> {
        let step = |name: &str, out: &mut dyn Write, run: &dyn Fn()| {
            let start = Instant::now();
            run();
            writeln!(out, "{name}: {:?}", start.elapsed())
        };
        step("settings", out, &|| drop(self.store().list(None)))?;
        step("skills", out, &|| {
            drop(Skills::load(&ExtensionRoots::new(
                &self.cwd,
                &self.user_dirs(),
            )));
        })?;
        step("journal", out, &|| {
            drop(tmrw_store::Journal::open(self.dirs.journal()))
        })
    }
}

/// Lays `over` onto `base`: objects merge key by key, lists add the items they lack, other values
/// are replaced.
fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                match base.get_mut(&key) {
                    Some(slot) => merge(slot, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (Value::Array(base), Value::Array(over)) => {
            for item in over {
                if !base.contains(&item) {
                    base.push(item);
                }
            }
        }
        (base, over) => *base = over,
    }
}
