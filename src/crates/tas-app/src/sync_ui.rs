//! Sync settings dialog, "Sync Now", automatic sync and the keychain.
//!
//! The destination lives in `.tasnote/config.toml` (through `Workspace::set_config`). The access
//! key, the secret and the passphrase live in one macOS Keychain item: service `TasNote`,
//! account = the folder path.

use crate::app::TasApp;
use gpui::{
    AppContext as _, Context, Entity, ParentElement as _, PathPromptOptions, Styled as _,
    WeakEntity, Window, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_component::input::{Input, InputState};
use gpui_component::notification::Notification;
use gpui_component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use tas_workspace::{BackendConfig, Config, Credentials, SyncSummary};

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

/// Starts a sync, or opens the settings when the destination or the passphrase is missing.
pub fn sync_now(app: &mut TasApp, window: &mut Window, cx: &mut Context<TasApp>) {
    let Some(root) = app.root().map(Path::to_path_buf) else {
        return;
    };
    app.bg(
        window,
        cx,
        move |ws| {
            if ws.config().sync.is_none() {
                return false;
            }
            let secrets = keychain::load(&root);
            if secrets.passphrase.is_empty() {
                return false;
            }
            let credentials = Credentials {
                access_key_id: secrets.access_key_id,
                secret_access_key: secrets.secret_access_key,
            };
            ws.sync_now(credentials, secrets.passphrase);
            true
        },
        |this, started, window, cx| {
            if !started {
                open_settings(this, window, cx);
            }
        },
    )
    .detach();
}

pub fn sync_finished(
    result: Result<SyncSummary, String>,
    window: &mut Window,
    cx: &mut Context<TasApp>,
) {
    let note = match result {
        Ok(s) if s.conflicts.is_empty() => {
            Notification::success(format!("Synced: {} up, {} down", s.uploaded, s.downloaded))
        }
        Ok(s) => Notification::warning(format!(
            "Synced with {} conflict(s): {}",
            s.conflicts.len(),
            s.conflicts.join(", ")
        )),
        Err(err) => Notification::error(format!("Sync failed: {err}")),
    };
    window.push_notification(note.title("Sync"), cx);
}

/// Restarts the automatic sync timer from `sync_interval_minutes` (0 = off).
pub fn schedule_auto_sync(app: &mut TasApp, window: &mut Window, cx: &mut Context<TasApp>) {
    app.bg(
        window,
        cx,
        |ws| ws.config(),
        |this, config, window, cx| {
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

/// The text fields of the dialog.
struct Fields {
    bucket: Entity<InputState>,
    region: Entity<InputState>,
    endpoint: Entity<InputState>,
    prefix: Entity<InputState>,
    folder: Entity<InputState>,
    access_key: Entity<InputState>,
    secret: Entity<InputState>,
    passphrase: Entity<InputState>,
    interval: Entity<InputState>,
}

impl Fields {
    fn backend(&self, s3: bool, cx: &gpui::App) -> BackendConfig {
        let value = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        if s3 {
            BackendConfig::S3 {
                bucket: value(&self.bucket),
                region: value(&self.region),
                endpoint: value(&self.endpoint),
                prefix: value(&self.prefix),
            }
        } else {
            BackendConfig::Fs {
                root: value(&self.folder),
            }
        }
    }

    fn secrets(&self, cx: &gpui::App) -> Secrets {
        let value = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        Secrets {
            access_key_id: value(&self.access_key),
            secret_access_key: value(&self.secret),
            passphrase: self.passphrase.read(cx).value().to_string(),
        }
    }
}

/// Loads the config and the secrets in the background, then shows the dialog.
pub fn open_settings(app: &mut TasApp, window: &mut Window, cx: &mut Context<TasApp>) {
    let Some(root) = app.root().map(Path::to_path_buf) else {
        return;
    };
    let keychain_root = root.clone();
    app.bg(
        window,
        cx,
        move |ws| (ws.config(), keychain::load(&keychain_root)),
        move |_, (config, secrets), window, cx| show_dialog(root, config, secrets, window, cx),
    )
    .detach();
}

fn show_dialog(
    root: PathBuf,
    config: Config,
    secrets: Secrets,
    window: &mut Window,
    cx: &mut Context<TasApp>,
) {
    let (s3, bucket, region, endpoint, prefix, folder) = match &config.sync {
        Some(BackendConfig::S3 {
            bucket,
            region,
            endpoint,
            prefix,
        }) => (
            true,
            bucket.clone(),
            region.clone(),
            endpoint.clone(),
            prefix.clone(),
            String::new(),
        ),
        Some(BackendConfig::Fs { root }) => (
            false,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            root.clone(),
        ),
        None => (
            true,
            String::new(),
            "auto".into(),
            String::new(),
            String::new(),
            String::new(),
        ),
    };
    let mut field = |value: String, placeholder: &'static str, masked: bool| {
        cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .masked(masked)
                .default_value(value)
        })
    };
    let fields = Rc::new(Fields {
        bucket: field(bucket, "my-bucket", false),
        region: field(region, "us-east-1 or auto", false),
        endpoint: field(
            endpoint,
            "empty for AWS; https://<account>.r2.cloudflarestorage.com",
            false,
        ),
        prefix: field(prefix, "vaults/notes", false),
        folder: field(folder, "", false),
        access_key: field(secrets.access_key_id, "access key id", false),
        secret: field(secrets.secret_access_key, "secret access key", true),
        passphrase: field(secrets.passphrase, "vault passphrase", true),
        interval: field(
            config.sync_interval_minutes.to_string(),
            "0 = only on request",
            false,
        ),
    });
    let s3 = Rc::new(Cell::new(s3));
    let app = cx.weak_entity();
    window.open_dialog(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        let row = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .gap_1()
                .child(div().text_xs().text_color(muted).child(label))
                .child(Input::new(input).small())
        };
        let kind_button = |id: &'static str, label: &'static str, is_s3: bool| {
            let selected = s3.get() == is_s3;
            let s3 = s3.clone();
            let button = Button::new(id)
                .small()
                .label(label)
                .on_click(move |_, window, _| {
                    s3.set(is_s3);
                    window.refresh();
                });
            if selected {
                button.primary()
            } else {
                button.ghost()
            }
        };
        let f = &fields;
        let destination =
            if s3.get() {
                v_flex()
                    .gap_2()
                    .child(row("Bucket", &f.bucket))
                    .child(row("Region", &f.region))
                    .child(row(
                        "Endpoint (S3-compatible, e.g. Cloudflare R2)",
                        &f.endpoint,
                    ))
                    .child(row("Prefix", &f.prefix))
                    .child(row("Access key id (stored in the Keychain)", &f.access_key))
                    .child(row("Secret access key (stored in the Keychain)", &f.secret))
            } else {
                let folder = f.folder.read(cx).value();
                let (input, app) = (f.folder.clone(), app.clone());
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child("Folder"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("choose-folder")
                                    .small()
                                    .label("Choose…")
                                    .on_click(move |_, window, cx| {
                                        choose_folder(input.clone(), app.clone(), window, cx)
                                    }),
                            )
                            .child(div().min_w_0().truncate().text_sm().child(
                                if folder.is_empty() {
                                    "No folder chosen".into()
                                } else {
                                    folder
                                },
                            )),
                    )
            };
        let (fields, s3, root, app) = (fields.clone(), s3.clone(), root.clone(), app.clone());
        let base = config.clone();
        dialog
            .title("Sync Settings")
            .w(gpui::px(520.))
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(kind_button("kind-s3", "S3 / R2", true))
                            .child(kind_button("kind-fs", "Folder", false)),
                    )
                    .child(destination)
                    .child(row(
                        "Passphrase (encrypts everything; stored in the Keychain)",
                        &f.passphrase,
                    ))
                    .child(row("Automatic sync every N minutes", &f.interval)),
            )
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|b| b.ghost().label("Cancel")))
                    .child(DialogAction::new().child(Button::new("save").primary().label("Save"))),
            )
            .on_ok(move |_, window, cx| {
                let config = Config {
                    sync: Some(fields.backend(s3.get(), cx)),
                    sync_interval_minutes: fields
                        .interval
                        .read(cx)
                        .value()
                        .trim()
                        .parse()
                        .unwrap_or(0),
                    ..base.clone()
                };
                let secrets = fields.secrets(cx);
                let root = root.clone();
                app.update(cx, |app, cx| {
                    save_settings(app, root, config, secrets, window, cx)
                })
                .ok();
                true
            })
    });
}

/// The folder panel of the dialog. Picking also stores the bookmark the sandbox needs.
fn choose_folder(
    input: Entity<InputState>,
    app: WeakEntity<TasApp>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Choose".into()),
    });
    window
        .spawn(cx, async move |cx| {
            if let Ok(Ok(Some(mut paths))) = paths.await
                && let Some(path) = paths.pop()
            {
                cx.update(|window, cx| {
                    let text = path.to_string_lossy().into_owned();
                    input.update(cx, |input, cx| input.set_value(text, window, cx));
                    app.update(cx, |app, cx| app.remember_sync_folder(&path, cx))
                        .ok();
                    window.refresh();
                })
                .ok();
            }
        })
        .detach();
}

fn save_settings(
    app: &mut TasApp,
    root: PathBuf,
    config: Config,
    secrets: Secrets,
    window: &mut Window,
    cx: &mut Context<TasApp>,
) {
    app.bg(
        window,
        cx,
        move |ws| {
            ws.set_config(config)?;
            keychain::store(&root, &secrets)
        },
        |this, saved, window, cx| match saved {
            Ok(()) => {
                window.push_notification(Notification::success("Sync settings saved"), cx);
                schedule_auto_sync(this, window, cx);
            }
            Err(err) => this.notify_error(
                format!("Cannot save the sync settings: {err:#}"),
                window,
                cx,
            ),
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
}
