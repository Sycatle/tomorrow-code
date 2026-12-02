//! The values of the `auto` settings, worked out from the machine profile at each start. A value
//! that the person set by hand is taken as it is: the machine only fills in what was left to it.

use serde_json::Value;

use crate::machine::Machine;

/// A subagent's share of the memory: a model call and the tools it runs, builds included.
const SUBAGENT_MB: u64 = 1024;
/// The subagents Claude Code 2.1.330 runs at once (`CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS`).
const CLAUDE_CODE_SUBAGENTS: usize = 20;
const MIN_RESERVE_MB: u64 = 1024;
const MAX_RESERVE_MB: u64 = 4096;
const MIN_DISK_ALERT_MB: u64 = 1024;
const MAX_DISK_ALERT_MB: u64 = 5120;

/// Ollama models by the memory they need to run, from the biggest. Quantized 4 bits builds, with
/// room for the context.
const LOCAL_MODELS: [(u64, &str); 4] = [
    (28_000, "qwen2.5-coder:32b"),
    (14_000, "qwen2.5-coder:14b"),
    (8_000, "qwen2.5-coder:7b"),
    (4_000, "qwen2.5-coder:3b"),
];

/// What the settings that can be `auto` are worth on this machine, with what was set by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tuning {
    workers: usize,
    subagents: usize,
    memory_reserve_mb: u64,
    local_model: Option<String>,
    disk_alert_mb: u64,
}

impl Tuning {
    /// Every value left to the machine.
    pub fn automatic(machine: &Machine) -> Self {
        Self::resolve(machine, |_| None)
    }

    /// `by_hand` gives the value that the person set for a key, or `None` when it is `auto`.
    pub fn resolve(machine: &Machine, by_hand: impl Fn(&str) -> Option<Value>) -> Self {
        let number = |key: &str| by_hand(key).and_then(|value| value.as_u64());
        let workers = number("workers")
            .map_or_else(|| machine.cpus().clamp(2, 4), |workers| workers as usize);
        let memory_reserve_mb = number("memory_reserve_mb").unwrap_or_else(|| {
            machine.memory().map_or(MIN_RESERVE_MB, |memory| {
                (memory.total_mb() / 10).clamp(MIN_RESERVE_MB, MAX_RESERVE_MB)
            })
        });
        let subagents = number("subagents").map_or_else(
            || Self::subagents_for(machine, memory_reserve_mb),
            |subagents| subagents as usize,
        );
        let local_model = match by_hand("local_model") {
            Some(Value::String(model)) => Some(model),
            _ => Self::local_model_for(machine, memory_reserve_mb).map(str::to_owned),
        };
        let disk_alert_mb = number("disk_alert_mb").unwrap_or_else(|| {
            machine.disk().map_or(MIN_DISK_ALERT_MB, |disk| {
                (disk.total_mb() / 20).clamp(MIN_DISK_ALERT_MB, MAX_DISK_ALERT_MB)
            })
        });
        Self {
            workers,
            subagents,
            memory_reserve_mb,
            local_model,
            disk_alert_mb,
        }
    }

    /// Claude Code's 20, or as many as the memory beyond the reserve holds; at least one. A
    /// subagent mostly waits for its model: the cores do not bound it.
    fn subagents_for(machine: &Machine, reserve_mb: u64) -> usize {
        let by_memory = machine.memory().map_or(usize::MAX, |memory| {
            let room = memory.available_mb().saturating_sub(reserve_mb);
            usize::try_from(room / SUBAGENT_MB).unwrap_or(usize::MAX)
        });
        CLAUDE_CODE_SUBAGENTS.min(by_memory).max(1)
    }

    /// The biggest model that fits in the VRAM, or without a GPU in the memory available beyond
    /// the reserve.
    fn local_model_for(machine: &Machine, reserve_mb: u64) -> Option<&'static str> {
        let budget = match machine.gpu().and_then(|gpu| gpu.vram_mb()) {
            Some(vram) => vram,
            None => machine.memory()?.available_mb().saturating_sub(reserve_mb),
        };
        LOCAL_MODELS
            .iter()
            .find(|(needs, _)| budget >= *needs)
            .map(|(_, model)| *model)
    }

    /// Threads of the runtime.
    pub fn workers(&self) -> usize {
        self.workers
    }

    /// Subagents that run at once in a session.
    pub fn subagents(&self) -> usize {
        self.subagents
    }

    pub fn memory_reserve_mb(&self) -> u64 {
        self.memory_reserve_mb
    }

    /// `None` when the machine has too little memory for any of them.
    pub fn local_model(&self) -> Option<&str> {
        self.local_model.as_deref()
    }

    pub fn disk_alert_mb(&self) -> u64 {
        self.disk_alert_mb
    }

    /// The value of the setting `key`, for the keys that can be `auto`; `null` for a local model
    /// that no model fits.
    pub fn value(&self, key: &str) -> Option<Value> {
        Some(match key {
            "workers" => Value::from(self.workers),
            "subagents" => Value::from(self.subagents),
            "memory_reserve_mb" => Value::from(self.memory_reserve_mb),
            "local_model" => self.local_model.as_deref().map_or(Value::Null, Value::from),
            "disk_alert_mb" => Value::from(self.disk_alert_mb),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::machine::{Disk, Gpu, Memory};
    use crate::schema::Schema;

    fn machine(cpus: usize, total_mb: u64, available_mb: u64, gpu: Option<Gpu>) -> Machine {
        Machine::new(
            cpus,
            Some(Memory::new(total_mb, available_mb)),
            gpu,
            Some(Disk::new(PathBuf::from("/d"), 200_000, 100_000)),
            vec![],
        )
    }

    #[test]
    fn auto_follows_the_cores_and_the_memory_beyond_the_reserve() {
        let roomy = Tuning::automatic(&machine(8, 16_000, 9_000, None));
        assert_eq!(roomy.workers(), 4);
        assert_eq!(roomy.memory_reserve_mb(), 1600);
        assert_eq!(
            roomy.subagents(),
            7,
            "7400 MB beyond the reserve hold seven"
        );

        let tight = Tuning::automatic(&machine(16, 8_000, 3_000, None));
        assert_eq!(tight.memory_reserve_mb(), 1024);
        assert_eq!(tight.subagents(), 1, "1976 MB beyond the reserve hold one");

        let small = Tuning::automatic(&machine(1, 2_000, 100, None));
        assert_eq!((small.workers(), small.subagents()), (2, 1));

        let big = Tuning::automatic(&machine(64, 256_000, 200_000, None));
        assert_eq!((big.workers(), big.subagents()), (4, 20), "Claude Code's");
        assert_eq!(big.memory_reserve_mb(), 4096);
        assert_eq!(big.disk_alert_mb(), 5120);
    }

    #[test]
    fn a_value_set_by_hand_always_wins_and_the_others_stay_auto() {
        let machine = machine(8, 16_000, 9_000, None);
        let by_hand = |key: &str| match key {
            "subagents" => Some(json!(2)),
            "workers" => Some(json!(1)),
            "local_model" => Some(json!("llama3.2:1b")),
            "memory_reserve_mb" => Some(json!(6000)),
            _ => None,
        };

        let tuning = Tuning::resolve(&machine, by_hand);

        assert_eq!(tuning.subagents(), 2);
        assert_eq!(tuning.workers(), 1);
        assert_eq!(tuning.local_model(), Some("llama3.2:1b"));
        assert_eq!(tuning.memory_reserve_mb(), 6000);
        assert_eq!(tuning.disk_alert_mb(), 5120, "the disk alert stayed auto");

        // The reserve set by hand feeds what is still auto: 9000 - 6000 = 3000 holds two.
        let auto_subagents = Tuning::resolve(&machine, |key| {
            (key == "memory_reserve_mb").then(|| json!(6000))
        });
        assert_eq!(auto_subagents.subagents(), 2);
    }

    #[test]
    fn the_local_model_follows_the_vram_or_else_the_free_memory() {
        let with_gpu = |vram| Some(Gpu::new("g", Some(vram)));
        let model = |gpu, available| {
            Tuning::automatic(&machine(8, 64_000, available, gpu))
                .local_model()
                .map(str::to_owned)
        };

        assert_eq!(
            model(with_gpu(24_576), 1_000).as_deref(),
            Some("qwen2.5-coder:14b"),
            "the VRAM counts, not the free RAM"
        );
        assert_eq!(
            model(with_gpu(49_152), 1_000).as_deref(),
            Some("qwen2.5-coder:32b")
        );
        assert_eq!(
            model(with_gpu(2_048), 60_000),
            None,
            "a small GPU is not bypassed"
        );
        // Without a GPU, what is free beyond the 4096 MB reserve of a 64 GB machine counts.
        assert_eq!(model(None, 13_000).as_deref(), Some("qwen2.5-coder:7b"));
        assert_eq!(model(None, 8_500).as_deref(), Some("qwen2.5-coder:3b"));
        assert_eq!(model(None, 7_000), None);
    }

    #[test]
    fn the_values_are_given_by_key_and_every_key_is_an_auto_setting_of_the_schema() {
        let tuning = Tuning::automatic(&machine(8, 16_000, 9_000, None));

        for key in [
            "workers",
            "subagents",
            "memory_reserve_mb",
            "local_model",
            "disk_alert_mb",
        ] {
            assert!(tuning.value(key).is_some(), "{key}");
            let setting = Schema::builtin().get(key).expect(key);
            assert!(setting.kind().can_be_auto(), "{key}");
        }
        assert_eq!(tuning.value("account"), None);
        assert_eq!(tuning.value("subagents"), Some(json!(7)));
    }
}
