//! What tmrw knows of the machine it runs on: cores, memory, GPU, the disk of its data, the tools
//! it uses. The profile is a value: [`Probe`](crate::Probe) reads it, [`Tuning`] works the `auto`
//! settings out of it, and [`Report`] tells it to the person, in `tmrw doctor` and on the welcome
//! screen.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::schema::Lang;
use crate::tuning::Tuning;

/// RAM, in megabytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    total_mb: u64,
    available_mb: u64,
}

impl Memory {
    pub fn new(total_mb: u64, available_mb: u64) -> Self {
        Self {
            total_mb,
            available_mb: available_mb.min(total_mb),
        }
    }

    pub fn total_mb(&self) -> u64 {
        self.total_mb
    }

    pub fn available_mb(&self) -> u64 {
        self.available_mb
    }
}

/// The disk that holds the data directory of tmrw (the journal), in megabytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disk {
    path: PathBuf,
    total_mb: u64,
    free_mb: u64,
}

impl Disk {
    pub fn new(path: PathBuf, total_mb: u64, free_mb: u64) -> Self {
        Self {
            path,
            total_mb,
            free_mb: free_mb.min(total_mb),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn total_mb(&self) -> u64 {
        self.total_mb
    }

    pub fn free_mb(&self) -> u64 {
        self.free_mb
    }
}

/// A graphics card; the VRAM is not always known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gpu {
    name: String,
    vram_mb: Option<u64>,
}

impl Gpu {
    pub fn new(name: impl Into<String>, vram_mb: Option<u64>) -> Self {
        Self {
            name: name.into(),
            vram_mb,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn vram_mb(&self) -> Option<u64> {
        self.vram_mb
    }
}

/// How much tmrw needs a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Without it, something tmrw does is not available: its absence is a problem.
    Required,
    Optional,
}

/// A program on the search path, or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    name: &'static str,
    role: Role,
    /// `None` when it is not installed; the version inside when it could be read.
    installed: Option<Option<String>>,
}

impl Tool {
    pub fn found(name: &'static str, role: Role, version: Option<String>) -> Self {
        Self {
            name,
            role,
            installed: Some(version),
        }
    }

    pub fn missing(name: &'static str, role: Role) -> Self {
        Self {
            name,
            role,
            installed: None,
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn is_installed(&self) -> bool {
        self.installed.is_some()
    }

    pub fn version(&self) -> Option<&str> {
        self.installed.as_ref()?.as_deref()
    }
}

/// The machine profile. What could not be read is `None`, and nothing is guessed in its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    cpus: usize,
    memory: Option<Memory>,
    gpu: Option<Gpu>,
    disk: Option<Disk>,
    tools: Vec<Tool>,
}

impl Machine {
    pub fn new(
        cpus: usize,
        memory: Option<Memory>,
        gpu: Option<Gpu>,
        disk: Option<Disk>,
        tools: Vec<Tool>,
    ) -> Self {
        Self {
            cpus: cpus.max(1),
            memory,
            gpu,
            disk,
            tools,
        }
    }

    /// The same machine, with its disk.
    #[must_use]
    pub fn with_disk(mut self, disk: Option<Disk>) -> Self {
        self.disk = disk;
        self
    }

    pub fn cpus(&self) -> usize {
        self.cpus
    }

    pub fn memory(&self) -> Option<Memory> {
        self.memory
    }

    pub fn gpu(&self) -> Option<&Gpu> {
        self.gpu.as_ref()
    }

    pub fn disk(&self) -> Option<&Disk> {
        self.disk.as_ref()
    }

    pub fn tools(&self) -> &[Tool] {
        &self.tools
    }

    pub fn tool(&self, name: &str) -> Option<&Tool> {
        self.tools.iter().find(|tool| tool.name == name)
    }
}

/// A titled list of lines of a [`Report`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    title: String,
    lines: Vec<String>,
    alert: bool,
}

impl Section {
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Whether the lines are problems.
    pub fn is_alert(&self) -> bool {
        self.alert
    }
}

/// The profile, the values worked out from it and the problems it shows, in one language.
#[derive(Debug, Clone, Copy)]
pub struct Report<'a> {
    machine: &'a Machine,
    tuning: &'a Tuning,
    lang: Lang,
}

impl<'a> Report<'a> {
    pub fn new(machine: &'a Machine, tuning: &'a Tuning, lang: Lang) -> Self {
        Self {
            machine,
            tuning,
            lang,
        }
    }

    pub fn lang(&self) -> Lang {
        self.lang
    }

    /// The profile, the settings it gives, and the problems when there are some.
    pub fn sections(&self) -> Vec<Section> {
        let lang = self.lang;
        let mut sections = vec![
            Section {
                title: lang.pick("Machine détectée", "Detected machine").to_owned(),
                lines: self.profile(),
                alert: false,
            },
            Section {
                title: lang.pick("Valeurs résolues", "Resolved values").to_owned(),
                lines: self.settings(),
                alert: false,
            },
        ];
        let problems = self.problems();
        if !problems.is_empty() {
            sections.push(Section {
                title: lang.pick("Problèmes", "Problems").to_owned(),
                lines: problems,
                alert: true,
            });
        }
        sections
    }

    /// What is wrong: a tool tmrw needs that is missing, a sandbox that cannot run, a disk or a
    /// memory under its threshold.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = self.tool_problems();
        problems.extend(self.disk_alert());
        problems.extend(self.memory_alert());
        problems
    }

    /// The warning for a disk that is low for the journal, when it is.
    pub fn disk_alert(&self) -> Option<String> {
        let disk = self.machine.disk()?;
        let threshold = self.tuning.disk_alert_mb();
        (disk.free_mb() < threshold).then(|| {
            self.lang.pick(
                format!(
                    "Disque presque plein : {} libres sur {}, sous le seuil de {} ; le journal \
                     risque de ne plus pouvoir écrire.",
                    size(disk.free_mb(), self.lang),
                    disk.path().display(),
                    size(threshold, self.lang),
                ),
                format!(
                    "Disk nearly full: {} free on {}, under the threshold of {}; the journal may \
                     stop being written.",
                    size(disk.free_mb(), self.lang),
                    disk.path().display(),
                    size(threshold, self.lang),
                ),
            )
        })
    }

    fn memory_alert(&self) -> Option<String> {
        let memory = self.machine.memory()?;
        let reserve = self.tuning.memory_reserve_mb();
        (memory.available_mb() < reserve).then(|| {
            self.lang.pick(
                format!(
                    "Mémoire disponible ({}) sous la réserve ({}) : les sous-agents tourneront un \
                     par un.",
                    size(memory.available_mb(), self.lang),
                    size(reserve, self.lang),
                ),
                format!(
                    "Available memory ({}) is under the reserve ({}): subagents will run one at a \
                     time.",
                    size(memory.available_mb(), self.lang),
                    size(reserve, self.lang),
                ),
            )
        })
    }

    fn tool_problems(&self) -> Vec<String> {
        let lang = self.lang;
        self.machine
            .tools()
            .iter()
            .filter(|tool| tool.role() == Role::Required && !tool.is_installed())
            .map(|tool| match tool.name() {
                "bwrap" => lang
                    .pick(
                        "bwrap est introuvable : le bac à sable est indisponible, les commandes \
                         qui demandent un confinement sont refusées.",
                        "bwrap is not installed: the sandbox is unavailable, and commands that \
                         need confinement are refused.",
                    )
                    .to_owned(),
                name => lang.pick(
                    format!("{name} est introuvable dans le PATH."),
                    format!("{name} is not on the PATH."),
                ),
            })
            .collect()
    }

    fn profile(&self) -> Vec<String> {
        let (lang, machine) = (self.lang, self.machine);
        let mut lines = vec![lang.pick(
            format!("Processeur : {} cœurs", machine.cpus()),
            format!("CPU: {} cores", machine.cpus()),
        )];
        lines.push(match machine.memory() {
            Some(memory) => lang.pick(
                format!(
                    "Mémoire : {} dont {} disponibles",
                    size(memory.total_mb(), lang),
                    size(memory.available_mb(), lang)
                ),
                format!(
                    "Memory: {} of which {} available",
                    size(memory.total_mb(), lang),
                    size(memory.available_mb(), lang)
                ),
            ),
            None => lang
                .pick("Mémoire : inconnue", "Memory: unknown")
                .to_owned(),
        });
        lines.push(match machine.gpu() {
            Some(gpu) => {
                let vram = gpu.vram_mb().map_or_else(
                    || lang.pick("VRAM inconnue", "VRAM unknown").to_owned(),
                    |mb| format!("{} VRAM", size(mb, lang)),
                );
                format!("GPU: {}, {vram}", gpu.name())
            }
            None => lang
                .pick("GPU : aucun détecté", "GPU: none detected")
                .to_owned(),
        });
        lines.push(match machine.disk() {
            Some(disk) => lang.pick(
                format!(
                    "Disque des données ({}) : {} libres sur {}",
                    disk.path().display(),
                    size(disk.free_mb(), lang),
                    size(disk.total_mb(), lang)
                ),
                format!(
                    "Data disk ({}): {} free of {}",
                    disk.path().display(),
                    size(disk.free_mb(), lang),
                    size(disk.total_mb(), lang)
                ),
            ),
            None => lang
                .pick("Disque des données : inconnu", "Data disk: unknown")
                .to_owned(),
        });
        lines.extend(machine.tools().iter().map(|tool| {
            let state = match (tool.is_installed(), tool.version()) {
                (true, Some(version)) => version.to_owned(),
                (true, None) => lang.pick("présent", "present").to_owned(),
                (false, _) => lang.pick("absent", "missing").to_owned(),
            };
            format!("{}: {state}", tool.name())
        }));
        lines
    }

    fn settings(&self) -> Vec<String> {
        let (lang, tuning) = (self.lang, self.tuning);
        let model = tuning.local_model().map_or_else(
            || {
                lang.pick("aucun (mémoire insuffisante)", "none (not enough memory)")
                    .to_owned()
            },
            str::to_owned,
        );
        vec![
            lang.pick(
                format!("Sous-agents simultanés : {}", tuning.subagents()),
                format!("Concurrent subagents: {}", tuning.subagents()),
            ),
            lang.pick(
                format!("Threads de travail : {}", tuning.workers()),
                format!("Worker threads: {}", tuning.workers()),
            ),
            lang.pick(
                format!(
                    "Réserve mémoire : {}",
                    size(tuning.memory_reserve_mb(), lang)
                ),
                format!("Memory reserve: {}", size(tuning.memory_reserve_mb(), lang)),
            ),
            lang.pick(
                format!("Modèle local recommandé : {model}"),
                format!("Recommended local model: {model}"),
            ),
            lang.pick(
                format!("Alerte disque : {}", size(tuning.disk_alert_mb(), lang)),
                format!("Disk alert: {}", size(tuning.disk_alert_mb(), lang)),
            ),
        ]
    }

    /// The report as lines of text, for a terminal.
    pub fn render(&self) -> String {
        let mut text = String::new();
        for section in self.sections() {
            text.push_str(section.title());
            text.push('\n');
            for line in section.lines() {
                text.push_str("  ");
                text.push_str(line);
                text.push('\n');
            }
        }
        text
    }
}

/// A size in megabytes as a person reads it: gibibytes from 1024.
fn size(mb: u64, lang: Lang) -> String {
    if mb >= 1024 {
        let gib = mb as f64 / 1024.0;
        match lang {
            Lang::Fr => format!("{gib:.1} Gio").replace('.', ","),
            Lang::En => format!("{gib:.1} GiB"),
        }
    } else {
        lang.pick(format!("{mb} Mo"), format!("{mb} MB"))
    }
}

/// Whether the person has been welcomed: a marker file in the data directory.
#[derive(Debug, Clone)]
pub struct FirstRun {
    marker: PathBuf,
}

impl FirstRun {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            marker: data_dir.join("welcome"),
        }
    }

    /// True until [`Self::done`] has been called.
    pub fn is_due(&self) -> bool {
        !self.marker.exists()
    }

    /// Notes that the welcome has been shown.
    ///
    /// # Errors
    /// The marker cannot be written.
    pub fn done(&self) -> io::Result<()> {
        if let Some(dir) = self.marker.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(&self.marker, "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> Machine {
        Machine::new(
            8,
            Some(Memory::new(16_000, 9_000)),
            Some(Gpu::new("RTX 3060", Some(12_288))),
            Some(Disk::new(PathBuf::from("/data/tmrw"), 500_000, 40_000)),
            vec![
                Tool::found("git", Role::Required, Some("2.43.0".into())),
                Tool::missing("bwrap", Role::Required),
                Tool::found("rg", Role::Optional, None),
                Tool::missing("docker", Role::Optional),
            ],
        )
    }

    #[test]
    fn the_report_tells_the_profile_the_values_and_the_problems() {
        let machine = sample();
        let tuning = Tuning::automatic(&machine);

        let text = Report::new(&machine, &tuning, Lang::En).render();

        assert!(text.contains("CPU: 8 cores"), "{text}");
        assert!(text.contains("Memory: 15.6 GiB of which 8.8 GiB available"));
        assert!(text.contains("GPU: RTX 3060, 12.0 GiB VRAM"));
        assert!(text.contains("git: 2.43.0"));
        assert!(text.contains("rg: present"));
        assert!(text.contains("docker: missing"));
        assert!(text.contains("Concurrent subagents: 4"));
        let problems = text.split("Problems\n").nth(1).expect("a problems section");
        assert!(problems.contains("bwrap is not installed"), "{problems}");
        assert!(
            !problems.contains("docker"),
            "an optional tool is no problem"
        );
        assert!(!problems.contains("Disk"), "40000 MB is plenty");
    }

    #[test]
    fn a_machine_with_nothing_wrong_has_no_problems_section() {
        let machine = Machine::new(4, None, None, None, vec![]);
        let tuning = Tuning::automatic(&machine);

        let report = Report::new(&machine, &tuning, Lang::Fr);

        assert!(report.problems().is_empty());
        assert!(report.sections().iter().all(|section| !section.is_alert()));
        assert!(report.render().contains("Mémoire : inconnue"));
    }

    #[test]
    fn a_low_disk_and_a_low_memory_are_problems_in_the_language_asked() {
        let machine = Machine::new(
            4,
            Some(Memory::new(8_000, 500)),
            None,
            Some(Disk::new(PathBuf::from("/d"), 100_000, 300)),
            vec![],
        );
        let tuning = Tuning::automatic(&machine);

        let problems = Report::new(&machine, &tuning, Lang::Fr).problems();

        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].starts_with("Disque presque plein : 300 Mo libres sur /d"));
        assert!(problems[1].starts_with("Mémoire disponible (500 Mo) sous la réserve"));
    }

    #[test]
    fn the_welcome_is_due_until_it_is_marked_done() {
        let dir = tempfile::tempdir().unwrap();
        let first = FirstRun::new(&dir.path().join("data"));
        assert!(first.is_due());

        first.done().unwrap();

        assert!(!first.is_due());
        assert!(!FirstRun::new(&dir.path().join("data")).is_due());
    }
}
