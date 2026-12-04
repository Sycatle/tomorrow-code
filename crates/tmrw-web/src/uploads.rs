//! The files the web attaches to a new session (`POST /api/upload?name=`): kept in a folder of the
//! daemon under an id, which the start of the session names.

use std::path::PathBuf;

/// The most an attachment weighs.
pub const UPLOAD_MAX: usize = 20 << 20;

/// The folder of the attachments.
pub struct Uploads {
    dir: PathBuf,
}

impl Uploads {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Keeps `bytes` under a new id that ends with `name`, cleaned of what a file name cannot hold.
    pub fn keep(&self, name: &str, bytes: &[u8]) -> Result<String, String> {
        let clean: String = name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || "._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let clean = clean.trim_start_matches('.');
        let mut nonce = [0u8; 8];
        getrandom::fill(&mut nonce).map_err(|error| error.to_string())?;
        let hex: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
        let id = format!("{hex}-{}", if clean.is_empty() { "file" } else { clean });
        std::fs::create_dir_all(&self.dir).map_err(|error| error.to_string())?;
        std::fs::write(self.dir.join(&id), bytes).map_err(|error| error.to_string())?;
        Ok(id)
    }

    /// The file of `id`, if it was kept.
    pub fn path(&self, id: &str) -> Option<PathBuf> {
        let plain = !id.is_empty() && !id.contains(['/', '\\']) && !id.starts_with('.');
        let path = self.dir.join(id);
        (plain && path.is_file()).then_some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_file_is_found_by_its_id_and_nothing_else_is() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = Uploads::new(dir.path().join("uploads"));
        let id = uploads.keep("../capture d'écran.png", b"png").unwrap();
        assert!(
            id.ends_with("capture_d_écran.png") && !id.contains('/'),
            "{id}"
        );
        assert_eq!(std::fs::read(uploads.path(&id).unwrap()).unwrap(), b"png");
        assert!(uploads.path("../uploads").is_none());
        assert!(uploads.path("missing").is_none());
    }
}
