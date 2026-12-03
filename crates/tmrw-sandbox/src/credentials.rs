//! `sandbox.credentials`: credential files and variables the commands cannot read. A `deny`
//! entry hides the file or unsets the variable; a `mask` entry shows the commands a sentinel of
//! the same length in place of each secret (the whole value, or the spans `extract` captures),
//! and the proxy puts the real value back in the requests to the hosts of `injectHosts` (by
//! default, every host the network rules let through), inside the TLS tunnels it terminates.

use std::path::{Path, PathBuf};

use regex::bytes::Regex;

/// What an entry does to its credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialMode {
    /// The file is unreadable, the variable unset.
    Deny,
    /// The commands see a sentinel, the proxy swaps it for the real value on egress.
    Mask,
}

/// What a `mask` entry whose `extract` matches nothing comes to (`onExtractNoMatch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnNoMatch {
    /// A warning, and the credential stays readable as it is.
    #[default]
    Warn,
    /// The credential is denied.
    Deny,
    /// Every command fails until the entry is fixed.
    Error,
}

/// A file or a variable of `sandbox.credentials`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialTarget {
    File(PathBuf),
    Var(String),
}

/// One entry of `credentials.files` or `credentials.envVars`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialEntry {
    target: CredentialTarget,
    mode: CredentialMode,
    extract: Option<String>,
    on_no_match: OnNoMatch,
    mask_duplicates: bool,
    inject_hosts: Option<Vec<String>>,
}

impl CredentialEntry {
    pub fn new(target: CredentialTarget, mode: CredentialMode) -> Self {
        Self {
            target,
            mode,
            extract: None,
            on_no_match: OnNoMatch::Warn,
            mask_duplicates: false,
            inject_hosts: None,
        }
    }

    /// The regex whose first group is the credential: the rest of the value stays.
    pub fn extract(self, pattern: Option<String>) -> Self {
        Self {
            extract: pattern,
            ..self
        }
    }

    pub fn on_no_match(self, on_no_match: OnNoMatch) -> Self {
        Self {
            on_no_match,
            ..self
        }
    }

    /// The captured values are masked wherever else they appear verbatim.
    pub fn mask_duplicates(self, mask_duplicates: bool) -> Self {
        Self {
            mask_duplicates,
            ..self
        }
    }

    /// The hosts the real value goes to; `None` is every host the network rules allow.
    pub fn inject_hosts(self, hosts: Option<Vec<String>>) -> Self {
        Self {
            inject_hosts: hosts,
            ..self
        }
    }

    pub fn target(&self) -> &CredentialTarget {
        &self.target
    }

    pub fn mode(&self) -> CredentialMode {
        self.mode
    }

    fn name(&self) -> String {
        match &self.target {
            CredentialTarget::File(path) => path.display().to_string(),
            CredentialTarget::Var(name) => name.clone(),
        }
    }
}

/// The whole `sandbox.credentials` block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Credentials {
    entries: Vec<CredentialEntry>,
    allow_plaintext_inject: bool,
}

impl Credentials {
    pub fn new(entries: Vec<CredentialEntry>, allow_plaintext_inject: bool) -> Self {
        Self {
            entries,
            allow_plaintext_inject,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A secret the proxy puts back: its sentinel, of the same length, and where it may go.
#[derive(Debug, Clone)]
pub(crate) struct Secret {
    pub sentinel: Vec<u8>,
    pub real: Vec<u8>,
    pub hosts: Option<Vec<String>>,
}

/// What the credentials come to for the commands of one sandbox.
#[derive(Debug, Default)]
pub(crate) struct Prepared {
    /// Each credential file and the sentinel copy mounted over it.
    pub masked_files: Vec<(PathBuf, PathBuf)>,
    pub denied_files: Vec<PathBuf>,
    pub set_vars: Vec<(String, String)>,
    pub removed_vars: Vec<String>,
    pub secrets: Vec<Secret>,
    pub notes: Vec<String>,
    /// An `onExtractNoMatch: "error"` that matched nothing: every command fails with it.
    pub failure: Option<String>,
    pub plaintext: bool,
}

impl Prepared {
    /// Reads the credentials, writes the sentinel copies into `dir` and tells what cannot be
    /// applied. `terminates` says whether the proxy can read the tunnels.
    pub fn new(credentials: &Credentials, dir: &Path, terminates: bool) -> Self {
        let mut prepared = Self {
            plaintext: credentials.allow_plaintext_inject,
            ..Self::default()
        };
        let copies = dir.join("credentials");
        let mut masked = Vec::new();
        let mut empty_hosts = Vec::new();
        for (index, entry) in credentials.entries.iter().enumerate() {
            match &entry.target {
                CredentialTarget::File(path) => prepared.file(entry, path, &copies, index),
                CredentialTarget::Var(name) => prepared.var(entry, name),
            }
            if entry.mode == CredentialMode::Mask {
                match entry.inject_hosts.as_ref().is_some_and(Vec::is_empty) {
                    true => empty_hosts.push(entry.name()),
                    false => masked.push(entry.name()),
                }
            }
        }
        if !empty_hosts.is_empty() {
            prepared.notes.push(format!(
                "sandbox.credentials mask entries ({}) have an empty injectHosts \u{2014} \
                 sandboxed commands see only a sentinel and the proxy never substitutes the real \
                 credential, so tools needing these will fail to authenticate; set injectHosts \
                 or remove the entry",
                empty_hosts.join(", ")
            ));
        }
        if !masked.is_empty() && !terminates && !prepared.plaintext {
            prepared.notes.push(format!(
                "sandbox.credentials mask entries ({}) are configured but TLS termination is \
                 unavailable \u{2014} sandboxed commands see only a sentinel value and the proxy \
                 cannot substitute the real credential on egress, so tools needing these will \
                 fail to authenticate. Enable sandbox.network.tlsTerminate, or remove the mask \
                 entries",
                masked.join(", ")
            ));
        }
        prepared
    }

    fn file(&mut self, entry: &CredentialEntry, path: &Path, copies: &Path, index: usize) {
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if entry.mode == CredentialMode::Deny {
            self.denied_files.push(path.to_path_buf());
            return;
        }
        if meta.is_dir() {
            self.notes.push(format!(
                "sandbox.credentials.files `{}`: Credential mode \"mask\" applies to a single \
                 file, not a directory. List the specific credential file(s), or use \"deny\" for \
                 the directory. It is denied meanwhile",
                path.display()
            ));
            self.denied_files.push(path.to_path_buf());
            return;
        }
        // A fifo or a socket cannot be copied: its reader would wait on the real one.
        let content = match meta.is_file() {
            true => std::fs::read(path).ok(),
            false => None,
        };
        let Some(content) = content else {
            self.notes.push(format!(
                "sandbox.credentials.files `{}` is not a regular file that can be read, so it \
                 cannot be masked; it is denied",
                path.display()
            ));
            self.denied_files.push(path.to_path_buf());
            return;
        };
        let Some(masked) = self.mask(entry, &content) else {
            match entry.on_no_match {
                OnNoMatch::Warn => self.notes.push(format!(
                    "sandbox.credentials.files `{}`: extract matched nothing, the file is left \
                     readable",
                    path.display()
                )),
                OnNoMatch::Deny => self.denied_files.push(path.to_path_buf()),
                OnNoMatch::Error => self.fail(&entry.name()),
            }
            return;
        };
        let name = path
            .file_name()
            .map_or("credential".into(), |name| name.to_string_lossy());
        let copy = copies.join(format!("{index}-{name}"));
        let written = std::fs::create_dir_all(copies).and_then(|()| std::fs::write(&copy, masked));
        match written {
            Ok(()) => self.masked_files.push((path.to_path_buf(), copy)),
            Err(error) => {
                self.notes.push(format!(
                    "sandbox.credentials.files `{}`: cannot write its sentinel copy ({error}); \
                     it is denied",
                    path.display()
                ));
                self.denied_files.push(path.to_path_buf());
            }
        }
    }

    fn var(&mut self, entry: &CredentialEntry, name: &str) {
        let Some(value) = std::env::var_os(name) else {
            return;
        };
        if entry.mode == CredentialMode::Deny {
            self.removed_vars.push(name.to_owned());
            return;
        }
        let value = value.to_string_lossy().into_owned();
        match self.mask(entry, value.as_bytes()) {
            Some(masked) => self
                .set_vars
                .push((name.to_owned(), String::from_utf8_lossy(&masked).into_owned())),
            None => match entry.on_no_match {
                OnNoMatch::Warn => self.notes.push(format!(
                    "sandbox.credentials.envVars `{name}`: extract matched nothing, the variable \
                     passes through unmasked"
                )),
                OnNoMatch::Deny => self.removed_vars.push(name.to_owned()),
                OnNoMatch::Error => self.fail(name),
            },
        }
    }

    fn fail(&mut self, name: &str) {
        self.failure.get_or_insert_with(|| {
            format!(
                "sandbox.credentials `{name}`: extract matched nothing and onExtractNoMatch is \
                 \"error\"; no command runs until the entry is fixed"
            )
        });
    }

    /// `value` with each secret replaced by its sentinel, or `None` when `extract` finds none.
    fn mask(&mut self, entry: &CredentialEntry, value: &[u8]) -> Option<Vec<u8>> {
        let Some(pattern) = &entry.extract else {
            return Some(self.sentinel(entry, value));
        };
        let regex = match Regex::new(pattern) {
            Ok(regex) => regex,
            Err(error) => {
                self.notes.push(format!(
                    "sandbox.credentials `{}`: extract is not a valid regex ({error})",
                    entry.name()
                ));
                return None;
            }
        };
        let spans: Vec<_> = regex
            .captures_iter(value)
            .filter_map(|captures| captures.get(1))
            .filter(|group| !group.is_empty())
            .map(|group| group.range())
            .collect();
        if spans.is_empty() {
            return None;
        }
        let mut masked = value.to_vec();
        let mut found = Vec::new();
        for span in spans {
            let real = value[span.clone()].to_vec();
            let sentinel = self.sentinel(entry, &real);
            masked[span].copy_from_slice(&sentinel);
            found.push((real, sentinel));
        }
        if entry.mask_duplicates {
            for (real, sentinel) in &found {
                replace_all(&mut masked, real, sentinel);
            }
        }
        Some(masked)
    }

    /// A sentinel as long as `real`, kept for the proxy: the same secret gets the same one.
    fn sentinel(&mut self, entry: &CredentialEntry, real: &[u8]) -> Vec<u8> {
        if let Some(known) = self.secrets.iter().find(|secret| secret.real == real) {
            return known.sentinel.clone();
        }
        let sentinel = random_alnum(real.len());
        self.secrets.push(Secret {
            sentinel: sentinel.clone(),
            real: real.to_vec(),
            hosts: entry.inject_hosts.clone(),
        });
        sentinel
    }
}

const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

fn random_alnum(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    if getrandom::fill(&mut bytes).is_err() {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos());
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = (seed >> (index % 64)) as u8 ^ index as u8;
        }
    }
    bytes
        .into_iter()
        .map(|byte| ALNUM[usize::from(byte) % ALNUM.len()])
        .collect()
}

/// Replaces in place every occurrence of `from` by `to`, of the same length.
pub(crate) fn replace_all(haystack: &mut [u8], from: &[u8], to: &[u8]) {
    if from.is_empty() || from.len() != to.len() || haystack.len() < from.len() {
        return;
    }
    let mut at = 0;
    while at + from.len() <= haystack.len() {
        if &haystack[at..at + from.len()] == from {
            haystack[at..at + from.len()].copy_from_slice(to);
            at += from.len();
        } else {
            at += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_masks_the_captured_span_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("netrc");
        std::fs::write(&file, "machine x password hunter2hunter2 # hunter2hunter2").unwrap();
        let entry = CredentialEntry::new(CredentialTarget::File(file.clone()), CredentialMode::Mask)
            .extract(Some(r"password (\S+)".into()))
            .mask_duplicates(true);
        let prepared = Prepared::new(&Credentials::new(vec![entry], false), dir.path(), true);
        let (real, copy) = &prepared.masked_files[0];
        assert_eq!(real, &file);
        let masked = std::fs::read_to_string(copy).unwrap();
        assert!(masked.starts_with("machine x password "));
        assert!(!masked.contains("hunter2"), "{masked}");
        assert_eq!(masked.len(), 50);
        assert_eq!(prepared.secrets.len(), 1);
    }
}
