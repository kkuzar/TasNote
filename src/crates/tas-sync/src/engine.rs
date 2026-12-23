//! Backend access, chunking, manifest and the sync algorithm.
use crate::crypto::{KEYS_PATH, Keys};
use crate::*;
use fastcdc::v2020::StreamCDC;
use opendal::{ErrorKind, Operator, layers, services};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::time::{Duration, SystemTime};

mod files;
#[cfg(test)]
mod tests;

use files::*;

const CHUNK_MIN: usize = 16 * 1024;
const CHUNK_AVG: usize = 64 * 1024;
const CHUNK_MAX: usize = 256 * 1024;

#[cfg(test)]
thread_local! {
    /// Runs once, between a finished download and the check before its rename.
    static BEFORE_REPLACE: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
}

/// What one device knows about one path.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Entry {
    chunks: Vec<String>,
    size: u64,
    mtime_ms: i64,
    /// blake3 of the plaintext; empty for a tombstone.
    hash: String,
    deleted: bool,
    /// Lamport counter of the path: a change gets the highest seen version + 1.
    version: u64,
    /// Device that made this version.
    device: String,
}

impl Entry {
    fn same_content(&self, other: &Entry) -> bool {
        self.deleted == other.deleted && self.hash == other.hash
    }
    fn rank(&self) -> (u64, i64, &str) {
        (self.version, self.mtime_ms, &self.device)
    }
}

type Files = BTreeMap<String, Entry>;

/// `.tasnote/sync-state.json`: every path as it was at the last sync.
#[derive(Default, Serialize, Deserialize)]
struct State {
    vault: String,
    files: Files,
    /// Local only, never in a manifest: the stamp of each file that holds the content in `files`.
    /// A path without one is hashed again.
    #[serde(default)]
    stats: BTreeMap<String, Stamp>,
}

enum Action {
    /// Local and remote content agree.
    Adopt(Entry),
    Upload,
    Tombstone,
    Download(Entry),
    Trash(Entry),
    Conflict(Entry),
    Keep,
}

/// Three-way decision for one path. `base` is the state at the last sync.
fn decide(local: Option<&Local>, base: Option<&Entry>, remote: Option<&Entry>) -> Action {
    let local_changed = match (local, base) {
        (Some(l), Some(b)) => b.deleted || l.hash != b.hash,
        (Some(_), None) => true,
        (None, b) => b.is_some_and(|b| !b.deleted),
    };
    let Some(r) = remote else {
        return match (local, local_changed) {
            (Some(_), _) => Action::Upload, // also restores a manifest that the bucket lost
            (None, true) => Action::Tombstone,
            (None, false) => Action::Keep,
        };
    };
    if local.map_or(r.deleted, |l| !r.deleted && l.hash == r.hash) {
        return Action::Adopt(r.clone());
    }
    let remote_changed = base.is_none_or(|b| !r.same_content(b) && r.version >= b.version);
    // Two devices made the same version at the same time: neither saw the other one.
    let concurrent = remote_changed && base.is_some_and(|b| r.version == b.version);
    match (local_changed || concurrent, remote_changed) {
        (false, false) => Action::Keep,
        (true, false) if local.is_some() => Action::Upload,
        (true, false) => Action::Tombstone,
        (false, true) if r.deleted => Action::Trash(r.clone()),
        (false, true) => Action::Download(r.clone()),
        (true, true) => match local {
            Some(_) if r.deleted => Action::Upload,
            Some(_) => Action::Conflict(r.clone()),
            None => Action::Download(r.clone()),
        },
    }
}

pub(crate) struct Engine {
    rt: tokio::runtime::Runtime,
    op: Operator,
    keys: Keys,
}

impl Engine {
    pub(crate) fn connect(
        backend: &BackendConfig,
        credentials: &Credentials,
        passphrase: &str,
    ) -> Result<Self, SyncError> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let op = operator(backend, credentials)?;
        let existing = rt.block_on(get(&op, KEYS_PATH))?;
        let keys = match existing {
            Some(bytes) => Keys::open(passphrase, &bytes)?,
            None => {
                let (keys, bytes) = Keys::create(passphrase)?;
                let exclusive = op.info().capability().write_with_if_not_exists();
                let written = rt.block_on(async {
                    op.write_with(KEYS_PATH, bytes)
                        .if_not_exists(exclusive)
                        .await
                });
                match written {
                    Ok(_) => keys,
                    // Another device created the vault between our read and our write.
                    Err(e)
                        if matches!(
                            e.kind(),
                            ErrorKind::ConditionNotMatch | ErrorKind::AlreadyExists
                        ) =>
                    {
                        let bytes = rt.block_on(get(&op, KEYS_PATH))?;
                        Keys::open(passphrase, &bytes.ok_or_else(|| storage(e))?)?
                    }
                    Err(e) => return Err(storage(e)),
                }
            }
        };
        Ok(Engine { rt, op, keys })
    }

    pub(crate) fn sync(&self, root: &Path, options: &SyncOptions) -> Result<SyncReport, SyncError> {
        // A missing root must never look like "every file was deleted".
        if !root.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "vault folder not found").into());
        }
        let device = sanitize(&options.device);
        let skip = Skip::new(&options.exclude);
        let state = load_state(root)?
            .filter(|s| s.vault == self.keys.vault_id)
            .unwrap_or_default();

        let manifests = self.manifests()?;
        let mut known: HashSet<String> = HashSet::new();
        let mut remote = Files::new();
        for (path, entry) in manifests.values().flatten() {
            known.extend(entry.chunks.iter().cloned());
            if !valid_path(path) {
                return Err(SyncError::Corrupt("unsafe path in a manifest".into()));
            }
            if remote.get(path).is_none_or(|e| entry.rank() > e.rank()) {
                remote.insert(path.clone(), entry.clone());
            }
        }
        let local = scan(root, &skip, &state.files, &state.stats)?;

        let paths: BTreeSet<&String> = local
            .keys()
            .chain(state.files.keys())
            .chain(remote.keys())
            .filter(|p| !skip.path(p))
            .collect();
        let mut plan: Vec<(&String, Action)> = paths
            .into_iter()
            .map(|p| (p, decide(local.get(p), state.files.get(p), remote.get(p))))
            .collect();
        // Removals first: a case-only rename or a folder that became a file needs the old one gone.
        plan.sort_by_key(|(_, a)| !matches!(a, Action::Trash(_)));

        let mut next = state.files.clone();
        let mut report = SyncReport::default();
        for (path, action) in plan {
            let (here, abs) = (local.get(path), root.join(path));
            let seen = state.files.get(path).map_or(0, |e| e.version);
            let version = seen.max(remote.get(path).map_or(0, |e| e.version)) + 1;
            match action {
                Action::Keep => {}
                Action::Adopt(mut entry) => {
                    entry.mtime_ms = here.map_or(entry.mtime_ms, |l| l.mtime_ms);
                    next.insert(path.clone(), entry);
                }
                Action::Upload => {
                    let entry = self.upload(&abs, &mut known, version, &device)?;
                    next.insert(path.clone(), entry);
                    report.uploaded.push(path.clone());
                }
                Action::Tombstone => {
                    let entry = Entry {
                        deleted: true,
                        mtime_ms: millis(SystemTime::now()),
                        version,
                        device: device.clone(),
                        ..Entry::default()
                    };
                    next.insert(path.clone(), entry);
                }
                // The file actions skip a path that changed after the scan, or that the scan
                // did not list (excluded, symlink, other letter case). The next run sees it again.
                Action::Trash(entry) => {
                    if untouched(root, path, here) {
                        trash(root, path)?;
                        next.insert(path.clone(), entry);
                        report.deleted_local.push(path.clone());
                    }
                }
                Action::Download(mut entry) => {
                    // Checked here to save the transfer, and by `download` before the rename.
                    if untouched(root, path, here)
                        && let Some(mtime_ms) = self.download(root, path, &entry, here)?
                    {
                        entry.mtime_ms = mtime_ms;
                        next.insert(path.clone(), entry);
                        report.downloaded.push(path.clone());
                    }
                }
                Action::Conflict(theirs) => {
                    let taken = |p: &str| {
                        remote
                            .get(p)
                            .or(next.get(p))
                            .is_some_and(|e| !e.deleted && e.hash != theirs.hash)
                    };
                    let (copy, exists) = conflict_path(root, path, &theirs, taken)?;
                    if !exists {
                        // A file appeared under that name: leave the path for the next run.
                        let Some(mtime_ms) = self.download(root, &copy, &theirs, None)? else {
                            continue;
                        };
                        let previous = next.get(&copy).into_iter().chain(remote.get(&copy));
                        let entry = Entry {
                            mtime_ms,
                            version: previous.map(|e| e.version).max().unwrap_or(0) + 1,
                            device: device.clone(),
                            ..theirs.clone()
                        };
                        next.insert(copy.clone(), entry);
                        report.conflicts.push(copy);
                    }
                    let entry = self.upload(&abs, &mut known, version, &device)?;
                    next.insert(path.clone(), entry);
                    report.uploaded.push(path.clone());
                }
            }
        }

        // Objects are all stored before the manifest names them; the state comes last.
        let empty = Files::new();
        if manifests.get(&device).unwrap_or(&empty) != &next {
            let key = format!("manifest/{device}.bin");
            let sealed = self.keys.seal(&key, &to_json(&next)?)?;
            self.put(&key, sealed)?;
        }
        // Downloaded files get no stamp: the next run hashes them once.
        let stats = local
            .iter()
            .filter(|(path, l)| next.get(*path).is_some_and(|e| e.hash == l.hash))
            .filter_map(|(path, l)| Some((path.clone(), l.stamp?)))
            .collect();
        let state = State {
            vault: self.keys.vault_id.clone(),
            files: next,
            stats,
        };
        write_atomic(root, &root.join(STATE_PATH), &to_json(&state)?)?;
        Ok(report)
    }

    fn manifests(&self) -> Result<BTreeMap<String, Files>, SyncError> {
        let listed = self
            .rt
            .block_on(async { self.op.list("manifest/").await })
            .map_err(storage)?;
        let mut out = BTreeMap::new();
        for item in listed {
            let key = item.path();
            let Some(device) = key
                .strip_prefix("manifest/")
                .and_then(|n| n.strip_suffix(".bin"))
            else {
                continue;
            };
            let plain = self.keys.unseal(key, &self.fetch(key)?)?;
            let files =
                serde_json::from_slice(&plain).map_err(|_| SyncError::Corrupt(key.to_string()))?;
            out.insert(device.to_string(), files);
        }
        Ok(out)
    }

    /// Chunks `file` and stores the chunks that the bucket does not have.
    fn upload(
        &self,
        file: &Path,
        known: &mut HashSet<String>,
        version: u64,
        device: &str,
    ) -> Result<Entry, SyncError> {
        let source = File::open(file)?;
        let mtime_ms = millis(source.metadata()?.modified()?);
        let mut entry = Entry {
            mtime_ms,
            version,
            device: device.to_string(),
            ..Entry::default()
        };
        let mut hasher = blake3::Hasher::new();
        for chunk in StreamCDC::new(source, CHUNK_MIN, CHUNK_AVG, CHUNK_MAX) {
            let data = chunk.map_err(io::Error::from)?.data;
            hasher.update(&data);
            entry.size += data.len() as u64;
            let id = self.keys.chunk_id(&data);
            if !known.contains(&id) {
                let key = object_key(&id);
                self.put(&key, self.keys.seal(&key, &data)?)?;
                known.insert(id.clone());
            }
            entry.chunks.push(id);
        }
        entry.hash = hasher.finalize().to_hex().to_string();
        Ok(entry)
    }

    /// Writes `entry` to `root/rel` through a temporary file. Returns the new modification time,
    /// or `None` if `rel` is no longer what the scan `seen` and was left alone.
    fn download(
        &self,
        root: &Path,
        rel: &str,
        entry: &Entry,
        seen: Option<&Local>,
    ) -> Result<Option<i64>, SyncError> {
        let target = root.join(rel);
        let tmp = temp_path(root)?;
        let result = (|| {
            let mut out = File::create(&tmp)?;
            let mut hasher = blake3::Hasher::new();
            for id in &entry.chunks {
                let key = object_key(id);
                let data = self.keys.unseal(&key, &self.fetch(&key)?)?;
                if self.keys.chunk_id(&data) != *id {
                    return Err(SyncError::Corrupt(key));
                }
                hasher.update(&data);
                out.write_all(&data)?;
            }
            if hasher.finalize().to_hex().as_str() != entry.hash {
                return Err(SyncError::Corrupt("file content does not match".into()));
            }
            out.sync_all()?;
            if let Ok(old) = fs::metadata(&target) {
                out.set_permissions(old.permissions())?;
            }
            let mtime = millis(out.metadata()?.modified()?);
            #[cfg(test)]
            if let Some(hook) = BEFORE_REPLACE.take() {
                hook(&target);
            }
            // The transfer takes time: the user may have saved in the meantime.
            if !untouched(root, rel, seen) {
                return Ok(None);
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(&tmp, &target)?;
            Ok(Some(mtime))
        })();
        if !matches!(result, Ok(Some(_))) {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// Reads an object that a manifest or a listing says exists.
    fn fetch(&self, key: &str) -> Result<Vec<u8>, SyncError> {
        self.rt
            .block_on(get(&self.op, key))?
            .ok_or_else(|| SyncError::Corrupt(format!("missing object {key}")))
    }

    fn put(&self, key: &str, data: Vec<u8>) -> Result<(), SyncError> {
        self.rt
            .block_on(async { self.op.write(key, data).await })
            .map_err(storage)?;
        Ok(())
    }
}

async fn get(op: &Operator, key: &str) -> Result<Option<Vec<u8>>, SyncError> {
    match op.read(key).await {
        Ok(buffer) => Ok(Some(buffer.to_vec())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(storage(e)),
    }
}

fn operator(backend: &BackendConfig, credentials: &Credentials) -> Result<Operator, SyncError> {
    opendal::install_default();
    let op = match backend {
        BackendConfig::Fs { root } => {
            // Writes go through a temporary folder, so that readers never see half an object.
            let tmp = Path::new(root).join(".tmp");
            let builder = services::Fs::default()
                .root(root)
                .atomic_write_dir(&tmp.to_string_lossy());
            Operator::new(builder).map_err(storage)?
        }
        BackendConfig::S3 {
            bucket,
            region,
            endpoint,
            prefix,
        } => {
            if credentials.access_key_id.is_empty() || credentials.secret_access_key.is_empty() {
                return Err(SyncError::Storage("S3 credentials are missing".into()));
            }
            let mut builder = services::S3::default()
                .bucket(bucket)
                .region(region)
                .root(prefix)
                .access_key_id(&credentials.access_key_id)
                .secret_access_key(&credentials.secret_access_key)
                .disable_config_load()
                .disable_ec2_metadata();
            if !endpoint.is_empty() {
                builder = builder.endpoint(endpoint);
            } else if !bucket.contains('.') {
                // A dot in the bucket name breaks the TLS certificate of virtual-host style.
                builder = builder.enable_virtual_host_style();
            }
            Operator::new(builder).map_err(storage)?
        }
    };
    Ok(op
        .layer(layers::TimeoutLayer::new().with_io_timeout(Duration::from_secs(60)))
        .layer(layers::RetryLayer::new().with_jitter()))
}

fn object_key(id: &str) -> String {
    format!("objects/{id}")
}

fn storage(e: opendal::Error) -> SyncError {
    SyncError::Storage(e.to_string())
}

fn to_json<T: Serialize>(value: &T) -> Result<Vec<u8>, SyncError> {
    Ok(serde_json::to_vec(value).map_err(io::Error::from)?)
}

fn load_state(root: &Path) -> Result<Option<State>, SyncError> {
    match fs::read(root.join(STATE_PATH)) {
        // A damaged state is dropped: without a base, differences become conflicts, not losses.
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
