//! Dictation (`/voice`, push-to-talk). A recorder of the machine (`arecord`, else `pw-record`)
//! writes a WAV while the key is held, or between two taps; at the end the WAV goes to the
//! standard input of `voice.command` (for example `whisper-cli`), whose standard output is the
//! text for the input. Nothing audio is compiled in, and any engine will do.

use std::fs::File;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use serde_json::Value;

/// How the key records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Records while the key is held.
    #[default]
    Hold,
    /// One tap starts, the next stops.
    Tap,
}

/// The settings `voiceEnabled` and `voice` (`mode`, `autoSubmit`, `command`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceSettings {
    pub enabled: bool,
    pub mode: Mode,
    pub auto_submit: bool,
    /// The shell command that reads the WAV on its input and prints the text.
    pub command: Option<String>,
}

impl VoiceSettings {
    #[must_use]
    pub fn from_settings(enabled: Option<&Value>, voice: Option<&Value>) -> Self {
        let field = |key: &str| voice.and_then(|voice| voice.get(key));
        Self {
            enabled: enabled.and_then(Value::as_bool).unwrap_or(false),
            mode: match field("mode").and_then(Value::as_str) {
                Some("tap") => Mode::Tap,
                _ => Mode::Hold,
            },
            auto_submit: field("autoSubmit")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            command: field("command")
                .and_then(Value::as_str)
                .filter(|command| !command.trim().is_empty())
                .map(str::to_owned),
        }
    }
}

/// The transcription to run once the recording is over.
#[derive(Debug)]
pub(crate) struct Job {
    wav: PathBuf,
    command: String,
}

impl Job {
    /// Runs the command on the WAV and returns the text; the WAV is deleted either way.
    pub(crate) fn run(self) -> Result<String, String> {
        let output = File::open(&self.wav)
            .map_err(|error| error.to_string())
            .and_then(|wav| {
                Command::new("sh")
                    .args(["-c", &self.command])
                    .stdin(Stdio::from(wav))
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .map_err(|error| error.to_string())
            });
        let _ = std::fs::remove_file(&self.wav);
        let output = output?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let line = stderr.lines().rev().find(|line| !line.trim().is_empty());
            return Err(format!(
                "voice.command failed: {}",
                line.unwrap_or("no message")
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

#[derive(Debug)]
struct Recording {
    child: Child,
    wav: PathBuf,
}

/// The state of the dictation: off, ready, recording or waiting for the text.
#[derive(Debug, Default)]
pub(crate) struct Voice {
    settings: VoiceSettings,
    recording: Option<Recording>,
    transcribing: bool,
}

impl Voice {
    pub(crate) fn new(settings: VoiceSettings) -> Self {
        Self {
            settings,
            recording: None,
            transcribing: false,
        }
    }

    pub(crate) fn settings(&self) -> &VoiceSettings {
        &self.settings
    }

    pub(crate) fn enabled(&self) -> bool {
        self.settings.enabled
    }

    pub(crate) fn is_recording(&self) -> bool {
        self.recording.is_some()
    }

    pub(crate) fn is_transcribing(&self) -> bool {
        self.transcribing
    }

    /// The key is held and ends the recording when released.
    pub(crate) fn holding(&self) -> bool {
        self.is_recording() && self.settings.mode == Mode::Hold
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.settings.enabled = enabled;
        if !enabled {
            self.cancel();
        }
    }

    pub(crate) fn finished(&mut self) {
        self.transcribing = false;
    }

    /// Starts the recorder.
    pub(crate) fn start(&mut self) -> Result<(), String> {
        if self.settings.command.is_none() {
            return Err(
                "Set voice.command (it reads the WAV on its input and prints the text, \
                        for example whisper-cli) in tmrw.jsonc."
                    .to_owned(),
            );
        }
        let wav = std::env::temp_dir().join(format!("tmrw-voice-{}.wav", std::process::id()));
        let attempts: [(&str, Vec<&str>); 2] = [
            (
                "arecord",
                vec!["-q", "-t", "wav", "-f", "S16_LE", "-r", "16000", "-c", "1"],
            ),
            ("pw-record", vec!["--rate", "16000", "--channels", "1"]),
        ];
        for (program, args) in attempts {
            match Command::new(program)
                .args(args)
                .arg(&wav)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => {
                    self.recording = Some(Recording { child, wav });
                    return Ok(());
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{program}: {error}")),
            }
        }
        Err("No recorder: install arecord (alsa-utils) or pw-record (pipewire).".to_owned())
    }

    /// Ends the recording and returns the transcription to run.
    pub(crate) fn stop(&mut self) -> Option<Job> {
        let mut recording = self.recording.take()?;
        // SIGINT lets the recorder finish the header of the WAV.
        let _ = Command::new("kill")
            .args(["-INT", &recording.child.id().to_string()])
            .status();
        let _ = recording.child.wait();
        let command = self.settings.command.clone()?;
        let empty = std::fs::metadata(&recording.wav).is_ok_and(|meta| meta.len() <= 44);
        if empty {
            let _ = std::fs::remove_file(&recording.wav);
            return None;
        }
        self.transcribing = true;
        Some(Job {
            wav: recording.wav,
            command,
        })
    }

    /// Drops the recording without transcribing it.
    pub(crate) fn cancel(&mut self) {
        if let Some(mut recording) = self.recording.take() {
            let _ = recording.child.kill();
            let _ = recording.child.wait();
            let _ = std::fs::remove_file(&recording.wav);
        }
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.cancel();
    }
}
