//! What one window shows: a Folder, a Vault or one File, and where its documents are read and
//! written.

use crate::app::{Ws, lock};
use std::path::{Path, PathBuf};

/// The kind on the SpaceChip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpaceKind {
    #[default]
    Folder,
    Vault,
    File,
}

impl SpaceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Folder => "Folder",
            Self::Vault => "Vault",
            Self::File => "File",
        }
    }
}

/// The documents of a Space. A single File has no Workspace: nothing next to it is indexed or
/// written.
#[derive(Clone)]
pub enum Store {
    Workspace(Ws),
    /// The folder of the single File.
    File(PathBuf),
}

impl Store {
    pub fn read(&self, rel: &str) -> anyhow::Result<String> {
        match self {
            Self::Workspace(ws) => lock(ws).read(rel),
            Self::File(dir) => Ok(std::fs::read_to_string(dir.join(rel))?),
        }
    }

    pub fn save(&self, rel: &str, text: &str) -> anyhow::Result<()> {
        match self {
            Self::Workspace(ws) => lock(ws).save(rel, text),
            Self::File(dir) => Ok(write_file(&dir.join(rel), text)?),
        }
    }

    pub fn exists(&self, rel: &str) -> bool {
        match self {
            Self::Workspace(ws) => lock(ws).abs(rel).exists(),
            Self::File(dir) => dir.join(rel).exists(),
        }
    }
}

/// Writes through a temporary file and a rename. The sandbox may allow only the file itself;
/// then it writes in place.
fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(".tas-tmp");
    let tmp = path.with_file_name(name);
    let swapped = std::fs::write(&tmp, text).and_then(|()| {
        if let Ok(meta) = std::fs::metadata(&path) {
            std::fs::set_permissions(&tmp, meta.permissions())?;
        }
        std::fs::rename(&tmp, &path)
    });
    match swapped {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                std::fs::write(&path, text)
            } else {
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_file_reads_and_saves_without_a_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::File(dir.path().to_path_buf());
        store.save("a.txt", "one").unwrap();
        store.save("a.txt", "two").unwrap();
        assert_eq!(store.read("a.txt").unwrap(), "two");
        assert!(store.exists("a.txt"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
