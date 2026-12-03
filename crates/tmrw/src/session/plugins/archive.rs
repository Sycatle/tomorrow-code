//! The session-only plugins that come as a `.zip`: a `--plugin-dir` that names an archive, and
//! the archives `--plugin-url` fetches. Each is unpacked once into a folder named by its
//! content, which then loads as a `--plugin-dir` folder does.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// A plugin archive: its bytes and the name of the folder it unpacks into.
pub(crate) struct PluginArchive {
    bytes: Vec<u8>,
    stem: String,
}

impl PluginArchive {
    /// Whether `path` names a `.zip`.
    pub(super) fn names(path: &Path) -> bool {
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
    }

    /// The archive at `path`.
    pub(super) fn read(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
        Ok(Self {
            bytes,
            stem: Self::stem_of(path.file_stem().and_then(|stem| stem.to_str())),
        })
    }

    /// The archives of `urls`, fetched for this session; one that cannot be fetched is said in
    /// `warnings`, as Claude Code says it.
    pub(crate) async fn fetch(urls: &[String], warnings: &mut Vec<String>) -> Vec<PathBuf> {
        let mut folders = Vec::new();
        if urls.is_empty() {
            return folders;
        }
        let client = reqwest::Client::new();
        for url in urls {
            let fetched = match Self::download(&client, url).await {
                Ok(archive) => archive.unpack(),
                Err(error) => Err(error),
            };
            match fetched {
                Ok(folder) => folders.push(folder),
                Err(error) => warnings.push(format!("--plugin-url: {error}")),
            }
        }
        folders
    }

    async fn download(client: &reqwest::Client, url: &str) -> Result<Self, String> {
        let failed =
            |detail: String| format!("Failed to download plugin archive from {url}: {detail}");
        let response = client.get(url).send().await.map_err(|error| {
            match error.is_connect() {
                true => format!(
                    "Could not connect to {url}. Check your network connection and that the archive URL is correct. Technical details: {error}"
                ),
                false if error.is_timeout() => format!(
                    "Timed out downloading plugin archive from {url}. The server may be slow or unreachable. Technical details: {error}"
                ),
                false => failed(error.to_string()),
            }
        })?;
        let status = response.status();
        if !status.is_success() {
            return Err(failed(format!("HTTP {status}")));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|error| failed(error.to_string()))?;
        let name = url
            .split(['?', '#'])
            .next()
            .and_then(|path| path.rsplit('/').next())
            .and_then(|last| last.strip_suffix(".zip").or(Some(last)));
        Ok(Self {
            bytes: bytes.to_vec(),
            stem: Self::stem_of(name),
        })
    }

    fn stem_of(name: Option<&str>) -> String {
        name.filter(|name| {
            !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\'])
        })
        .unwrap_or("plugin")
        .to_owned()
    }

    /// Unpacks the archive, once for each content, under the temporary folder: the folder it
    /// gives is a plugin, or a folder of plugins.
    pub(super) fn unpack(&self) -> Result<PathBuf, String> {
        let digest = Sha256::digest(&self.bytes);
        let key = digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let base = std::env::temp_dir().join("tmrw-plugin-archives").join(key);
        let folder = base.join(&self.stem);
        if folder.is_dir() {
            return Ok(folder);
        }
        let mut zip = zip::ZipArchive::new(Cursor::new(&self.bytes))
            .map_err(|error| format!("not a .zip archive: {error}"))?;
        let staging = tempfile::Builder::new()
            .prefix(".unpacking-")
            .tempdir_in({
                std::fs::create_dir_all(&base).map_err(|error| error.to_string())?;
                &base
            })
            .map_err(|error| error.to_string())?;
        zip.extract(staging.path())
            .map_err(|error| format!("cannot unpack the archive: {error}"))?;
        match std::fs::rename(staging.keep(), &folder) {
            Ok(()) => Ok(folder),
            Err(_) if folder.is_dir() => Ok(folder),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The folder `path` names, a `.zip` unpacked.
    pub(super) fn folder_of(path: &Path) -> Result<PathBuf, String> {
        Self::read(path)?.unpack()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn a_zip_unpacks_into_a_folder_named_by_its_stem() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        writer
            .start_file(
                ".claude-plugin/plugin.json",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer
            .write_all(format!(r#"{{"name":"demo-{}"}}"#, std::process::id()).as_bytes())
            .unwrap();
        writer.finish().unwrap();
        assert!(PluginArchive::names(&path));
        let folder = PluginArchive::folder_of(&path).unwrap();
        assert!(folder.ends_with("demo"));
        assert!(folder.join(".claude-plugin/plugin.json").is_file());
    }
}
