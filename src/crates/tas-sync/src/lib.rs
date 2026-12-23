//! End-to-end encrypted sync of a folder to object storage (docs/plan/gpui-editor-plan.md, section 6).
//!
//! The bucket holds only ciphertext:
//! `<prefix>/keys.json` (vault key wrapped by an Argon2id passphrase key),
//! `<prefix>/manifest/<device>.bin` (encrypted map path → file entry of that device),
//! `<prefix>/objects/<keyed-hash>` (encrypted FastCDC chunks, content-addressed).
//! v0.1 merge rule: newest modification wins; when both sides changed since the last sync,
//! the remote copy is written next to the local one as `name (conflict <device>).ext`.
//! Sync never deletes a local file without moving it to `.tasnote/trash/`.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Where the vault syncs to. Secrets are not stored here: the app keeps them in the keychain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum BackendConfig {
    /// S3 or an S3-compatible endpoint (Cloudflare R2, MinIO, LocalStack).
    S3 {
        bucket: String,
        region: String,
        /// Empty for AWS; `https://<account>.r2.cloudflarestorage.com` for R2.
        #[serde(default)]
        endpoint: String,
        /// Key prefix inside the bucket, e.g. `vaults/<vault-id>`.
        #[serde(default)]
        prefix: String,
    },
    /// A local folder (tests, iCloud Drive, a mounted network drive).
    Fs { root: String },
}

/// Credentials for [`BackendConfig::S3`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("access_key_id", &self.access_key_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("wrong passphrase")]
    WrongPassphrase,
    #[error("storage: {0}")]
    Storage(String),
    #[error("data in the bucket is damaged or was changed: {0}")]
    Corrupt(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub uploaded: Vec<String>,
    pub downloaded: Vec<String>,
    pub deleted_local: Vec<String>,
    pub conflicts: Vec<String>,
}

/// Options of one sync run.
#[derive(Clone, Debug)]
pub struct SyncOptions {
    /// Stable id of this device (stored in `.tasnote/device`).
    pub device: String,
    /// Gitignore-style patterns of paths (relative, `/`) to skip, in addition to `.git/`, `.tasnote/`, `target/`, `node_modules/`.
    pub exclude: Vec<String>,
}

/// One connection to a vault in a bucket. Create with [`Vault::connect`].
pub struct Vault {
    inner: engine::Engine,
}

impl Vault {
    /// Connects to the vault in `backend`. If the bucket has no `keys.json`, creates a new vault key
    /// wrapped with `passphrase`. Otherwise unwraps it, or fails with [`SyncError::WrongPassphrase`].
    pub fn connect(
        backend: &BackendConfig,
        credentials: &Credentials,
        passphrase: &str,
    ) -> Result<Self, SyncError> {
        engine::Engine::connect(backend, credentials, passphrase).map(|inner| Self { inner })
    }

    /// Two-way sync of `root` with the bucket. State of the last sync lives in `root/.tasnote/sync-state.json`.
    pub fn sync(&self, root: &Path, options: &SyncOptions) -> Result<SyncReport, SyncError> {
        self.inner.sync(root, options)
    }
}

mod crypto;
mod engine;
