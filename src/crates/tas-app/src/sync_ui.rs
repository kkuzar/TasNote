//! "Sync Now", automatic sync, saving the sync settings and the keychain. The settings themselves
//! are in the SettingsWindow ([`crate::settings`]).
//!
//! The destination lives in `.tasnote/config.toml` (through `Workspace::set_config`). The access
//! key, the secret and the passphrase live in one macOS Keychain item: service `TasNote`,
//! account = the folder path.

use crate::app::TasApp;
use crate::settings;
use crate::status_bar::{Level, SyncState, TaskMeter};
use gpui::{Context, Window};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tas_workspace::{Credentials, SyncSummary};

pub const SERVICE: &str = "TasNote";

/// The secrets of one folder, stored as one JSON keychain item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Secrets {
    #[serde(default)]
    pub access_key_id: String,
    #[serde(default)]
    pub secret_access_key: String,
    #[serde(default)]
    pub passphrase: String,
}

/// Keychain account of a folder: its absolute path.
pub fn account(root: &Path) -> String {
    root.to_string_lossy().into_owned()
}

#[cfg(target_os = "macos")]
mod keychain {
    use super::*;
    use security_framework::passwords::{get_generic_password, set_generic_password};

    pub fn load(root: &Path) -> Secrets {
        get_generic_password(SERVICE, &account(root))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn store(root: &Path, secrets: &Secrets) -> anyhow::Result<()> {
        set_generic_password(SERVICE, &account(root), &serde_json::to_vec(secrets)?)?;
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod keychain {
    use super::*;

    pub fn load(_: &Path) -> Secrets {
        Secrets::default()
    }

    pub fn store(_: &Path, _: &Secrets) -> anyhow::Result<()> {
        anyhow::bail!("no keychain on this platform")
    }
}

pub use keychain::load as load_secrets;

enum Start {
    Started,
    NotSetUp,
    Locked,
}

/// Starts a sync, or opens the settings when the destination or the passphrase is missing.
pub fn sync_now(app: &mut TasApp, window: &mut Window, cx: &mut Context<TasApp>) {
    let Some(root) = app.root().map(Path::to_path_buf) else {
        return;
    };
    if app.sync_state == SyncState::Syncing {
        return;
    }
    app.bg(
        window,
        cx,
        move |ws| {
            if ws.config().sync.is_none() {
                return Start::NotSetUp;
            }
            let secrets = keychain::load(&root);
            if secrets.passphrase.is_empty() {
                return Start::Locked;
            }
            let credentials = Credentials {
                access_key_id: secrets.access_key_id,
                secret_access_key: secrets.secret_access_key,
            };
            ws.sync_now(credentials, secrets.passphrase);
            Start::Started
        },
        |this, started, window, cx| {
            match started {
                Start::Started => {
                    this.sync_state = SyncState::Syncing;
                    this.meters.retain(|m| m.id != "sync");
                    this.meters.push(TaskMeter {
                        id: "sync",
                        label: "Syncing".into(),
                        progress: None,
                        cancel: None,
                    });
                }
                Start::NotSetUp => settings::open(this, window, cx),
                Start::Locked => {
                    this.sync_state = SyncState::Locked;
                    settings::open(this, window, cx);
                }
            }
            cx.notify();
        },
    )
    .detach();
}

pub fn sync_finished(
    app: &mut TasApp,
    result: Result<SyncSummary, String>,
    cx: &mut Context<TasApp>,
) {
    app.meters.retain(|m| m.id != "sync");
    let (state, level, text) = outcome(result);
    app.sync_state = state;
    app.notify(level, text, cx);
}

fn outcome(result: Result<SyncSummary, String>) -> (SyncState, Level, String) {
    match result {
        Ok(s) if s.conflicts.is_empty() => (
            SyncState::UpToDate,
            Level::Info,
            format!("Synced: {} up, {} down", s.uploaded, s.downloaded),
        ),
        Ok(s) => (
            SyncState::Conflicts(s.conflicts.len()),
            Level::Warning,
            format!(
                "Synced with {} conflict(s): {}",
                s.conflicts.len(),
                s.conflicts.join(", ")
            ),
        ),
        Err(err) => (
            SyncState::Error,
            Level::Error,
            format!("Sync failed: {err}"),
        ),
    }
}

/// Shows whether sync is set up, and restarts the automatic sync timer from
/// `sync_interval_minutes` (0 = off).
pub fn refresh_sync(app: &mut TasApp, window: &mut Window, cx: &mut Context<TasApp>) {
    app.bg(
        window,
        cx,
        |ws| ws.config(),
        |this, config, window, cx| {
            if config.sync.is_none() {
                this.sync_state = SyncState::Off;
            } else if this.sync_state != SyncState::Syncing {
                this.sync_state = SyncState::Ready;
            }
            cx.notify();
            let minutes = u64::from(config.sync_interval_minutes);
            if config.sync.is_none() || minutes == 0 {
                this.auto_sync = gpui::Task::ready(());
                return;
            }
            this.auto_sync = cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_secs(minutes * 60))
                        .await;
                    if this.update_in(cx, sync_now).is_err() {
                        return;
                    }
                }
            });
        },
    )
    .detach();
}

/// Writes `edit` into the config as it is now, not into the copy the window opened with.
pub fn save_settings(
    app: &mut TasApp,
    root: PathBuf,
    edit: settings::SyncEdit,
    secrets: Secrets,
    window: &mut Window,
    cx: &mut Context<TasApp>,
) {
    app.bg(
        window,
        cx,
        move |ws| {
            let mut config = ws.config();
            edit.apply(&mut config);
            ws.set_config(config)?;
            keychain::store(&root, &secrets)
        },
        |this, saved, window, cx| match saved {
            Ok(()) => {
                this.notify(Level::Info, "Sync settings saved", cx);
                refresh_sync(this, window, cx);
            }
            Err(err) => this.notify_error(format!("Cannot save the sync settings: {err:#}"), cx),
        },
    )
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keychain_account_is_the_folder_path() {
        assert_eq!(account(Path::new("/Users/me/Notes")), "/Users/me/Notes");
        assert_eq!(SERVICE, "TasNote");
    }

    #[test]
    fn secrets_roundtrip_and_tolerate_missing_fields() {
        let secrets = Secrets {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            passphrase: "pw".into(),
        };
        let json = serde_json::to_vec(&secrets).unwrap();
        assert_eq!(serde_json::from_slice::<Secrets>(&json).unwrap(), secrets);
        let partial: Secrets = serde_json::from_str(r#"{"passphrase":"x"}"#).unwrap();
        assert_eq!(partial.passphrase, "x");
        assert!(partial.access_key_id.is_empty());
    }

    #[test]
    fn sync_results_become_state_and_notice() {
        let ok = outcome(Ok(SyncSummary::default()));
        assert_eq!((ok.0, ok.1), (SyncState::UpToDate, Level::Info));
        let conflicts = outcome(Ok(SyncSummary {
            conflicts: vec!["a.md".into()],
            ..SyncSummary::default()
        }));
        assert_eq!(conflicts.0, SyncState::Conflicts(1));
        assert_eq!(outcome(Err("boom".into())).2, "Sync failed: boom");
    }
}
