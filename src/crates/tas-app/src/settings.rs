//! The SettingsWindow (⌘,): a left nav and the Vault › Sync page. The destination goes to
//! `.tasnote/config.toml`, the keys and the passphrase to the Keychain.

use crate::app::TasApp;
use crate::sync_ui::{self, Secrets};
use crate::{CloseDocument, Dismiss, theme};
use gpui::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, WeakEntity, Window,
    WindowBounds, WindowOptions, div, prelude::FluentBuilder as _, px, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::{
    ActiveTheme as _, Root, Selectable as _, Sizable as _, TitleBar, h_flex, v_flex,
};
use std::path::{Path, PathBuf};
use tas_workspace::{BackendConfig, Config, Credentials};

/// Where the Vault syncs to. S3 and R2 are both S3 to the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    S3,
    R2,
    Folder,
}

const R2_HOST: &str = "r2.cloudflarestorage.com";

impl Provider {
    pub fn of(backend: Option<&BackendConfig>) -> Self {
        match backend {
            Some(BackendConfig::S3 { endpoint, .. }) if endpoint.contains(R2_HOST) => Self::R2,
            Some(BackendConfig::Fs { .. }) => Self::Folder,
            _ => Self::S3,
        }
    }
}

/// "*.tmp, drafts/" as patterns: split at line breaks and at commas outside braces, so a
/// brace glob (`*.{png,jpg}`) stays one pattern.
fn skip_patterns(text: &str) -> Vec<String> {
    let (mut out, mut part, mut depth) = (Vec::new(), String::new(), 0usize);
    for c in text.chars().chain(['\n']) {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if c == '\n' || (c == ',' && depth == 0) {
            let pattern = part.trim();
            if !pattern.is_empty() {
                out.push(pattern.to_owned());
            }
            part.clear();
            if c == '\n' {
                depth = 0;
            }
        } else {
            part.push(c);
        }
    }
    out
}

/// What the Sync page sets. It goes on top of the config as it is at the save, so a change made
/// elsewhere since the window opened stays.
pub struct SyncEdit {
    sync: BackendConfig,
    interval: u32,
    skip: Vec<String>,
}

impl SyncEdit {
    pub fn apply(self, config: &mut Config) {
        config.sync = Some(self.sync);
        config.sync_interval_minutes = self.interval;
        config.sync_exclude = self.skip;
    }
}

/// Why the settings cannot be used yet.
fn problem(backend: &BackendConfig, passphrase: &str, again: &str) -> Option<&'static str> {
    match backend {
        BackendConfig::S3 { bucket, .. } if bucket.is_empty() => Some("Enter the bucket name."),
        BackendConfig::Fs { root } if root.is_empty() => Some("Choose a folder."),
        _ if passphrase.is_empty() => Some("Enter the passphrase."),
        _ if passphrase != again => Some("The two passphrases differ."),
        _ => None,
    }
}

struct Fields {
    bucket: Entity<InputState>,
    region: Entity<InputState>,
    endpoint: Entity<InputState>,
    prefix: Entity<InputState>,
    folder: Entity<InputState>,
    access_key: Entity<InputState>,
    secret: Entity<InputState>,
    passphrase: Entity<InputState>,
    again: Entity<InputState>,
    interval: Entity<InputState>,
    skip: Entity<InputState>,
}

/// The Vault whose settings are shown.
struct Target {
    root: PathBuf,
    fields: Fields,
}

pub struct SettingsWindow {
    app: WeakEntity<TasApp>,
    main: AnyWindowHandle,
    focus: FocusHandle,
    target: Option<Target>,
    provider: Provider,
    /// The inline result of Test connection or Save: `Ok` or what is wrong.
    result: Option<Result<SharedString, SharedString>>,
    testing: Task<()>,
}

/// Shows the SettingsWindow: the open one, or a new one.
pub fn open(app: &mut TasApp, window: &mut Window, cx: &mut Context<TasApp>) {
    if let Some(settings) = app.settings
        && settings
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }
    let root = app
        .ws
        .is_some()
        .then(|| app.root().map(Path::to_path_buf))
        .flatten();
    let Some(root) = root else {
        show(None, window, cx);
        return;
    };
    let keychain_root = root.clone();
    app.bg(
        window,
        cx,
        move |ws| (ws.config(), sync_ui::load_secrets(&keychain_root)),
        move |_, (config, secrets), window, cx| show(Some((root, config, secrets)), window, cx),
    )
    .detach();
}

fn show(loaded: Option<(PathBuf, Config, Secrets)>, window: &mut Window, cx: &mut Context<TasApp>) {
    let weak = cx.weak_entity();
    let main = window.window_handle();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(760.), px(720.)),
            cx,
        ))),
        ..TitleBar::window_options()
    };
    let opened = cx.open_window(options, move |window, cx| {
        window.set_window_title("Settings");
        let view = cx.new(|cx| SettingsWindow::new(weak, main, loaded, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    });
    cx.spawn(async move |this, cx| {
        let opened = opened.await;
        this.update(cx, |app, cx| match opened {
            Ok(handle) => app.settings = Some(handle),
            Err(err) => app.notify_error(format!("Cannot open Settings: {err:#}"), cx),
        })
        .ok();
    })
    .detach();
}

impl SettingsWindow {
    fn new(
        app: WeakEntity<TasApp>,
        main: AnyWindowHandle,
        loaded: Option<(PathBuf, Config, Secrets)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let provider = Provider::of(loaded.as_ref().and_then(|(_, c, _)| c.sync.as_ref()));
        let target = loaded.map(|(root, base, secrets)| {
            let (mut bucket, mut region, mut endpoint, mut prefix, mut folder) = Default::default();
            match base.sync.clone() {
                Some(BackendConfig::S3 {
                    bucket: b,
                    region: r,
                    endpoint: e,
                    prefix: p,
                }) => (bucket, region, endpoint, prefix) = (b, r, e, p),
                Some(BackendConfig::Fs { root }) => folder = root,
                None => region = String::from("auto"),
            }
            let mut field = |value: String, placeholder: &'static str, masked: bool| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .masked(masked)
                        .default_value(value)
                })
            };
            let fields = Fields {
                bucket: field(bucket, "my-bucket", false),
                region: field(region, "us-east-1", false),
                endpoint: field(endpoint, "", false),
                prefix: field(prefix, "vaults/notes", false),
                folder: field(folder, "", false),
                access_key: field(secrets.access_key_id, "access key id", false),
                secret: field(secrets.secret_access_key, "secret access key", true),
                passphrase: field(secrets.passphrase.clone(), "vault passphrase", true),
                again: field(secrets.passphrase, "the same passphrase again", true),
                interval: field(
                    base.sync_interval_minutes.to_string(),
                    "0 = only on request",
                    false,
                ),
                skip: field(
                    base.sync_exclude.join(", "),
                    "*.tmp, drafts/, private",
                    false,
                ),
            };
            Target { root, fields }
        });
        Self {
            app,
            main,
            focus,
            target,
            provider,
            result: None,
            testing: Task::ready(()),
        }
    }

    /// The config and secrets as typed.
    fn input(&self, cx: &App) -> Option<(BackendConfig, Secrets, String)> {
        let f = &self.target.as_ref()?.fields;
        let value = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let backend = match self.provider {
            Provider::Folder => BackendConfig::Fs {
                root: value(&f.folder),
            },
            provider => BackendConfig::S3 {
                bucket: value(&f.bucket),
                region: if provider == Provider::R2 {
                    "auto".into()
                } else {
                    value(&f.region)
                },
                endpoint: value(&f.endpoint),
                prefix: value(&f.prefix),
            },
        };
        let secrets = Secrets {
            access_key_id: value(&f.access_key),
            secret_access_key: value(&f.secret),
            passphrase: f.passphrase.read(cx).value().to_string(),
        };
        Some((backend, secrets, f.again.read(cx).value().to_string()))
    }

    /// The input, if it is complete; else the inline result says why not.
    fn checked(&mut self, cx: &mut Context<Self>) -> Option<(BackendConfig, Secrets)> {
        let (backend, secrets, again) = self.input(cx)?;
        let wrong = problem(&backend, &secrets.passphrase, &again).or_else(|| {
            let r2 = self.provider == Provider::R2;
            let has_endpoint = matches!(&backend, BackendConfig::S3 { endpoint, .. } if endpoint.contains(R2_HOST));
            (r2 && !has_endpoint).then_some("Enter the R2 endpoint of your account.")
        });
        if let Some(wrong) = wrong {
            self.result = Some(Err(wrong.into()));
            cx.notify();
            return None;
        }
        Some((backend, secrets))
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        let Some((backend, secrets)) = self.checked(cx) else {
            return;
        };
        self.result = Some(Ok("Testing…".into()));
        cx.notify();
        self.testing = cx.spawn(async move |this, cx| {
            let connected = cx
                .background_executor()
                .spawn(async move {
                    let credentials = Credentials {
                        access_key_id: secrets.access_key_id,
                        secret_access_key: secrets.secret_access_key,
                    };
                    // Creates the vault key on an empty destination, as a first sync would.
                    tas_sync::Vault::connect(&backend, &credentials, &secrets.passphrase)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |this, cx| {
                this.result = Some(match connected {
                    Ok(()) => Ok("Connected: the passphrase opens this destination.".into()),
                    Err(err) => Err(err.into()),
                });
                cx.notify();
            })
            .ok();
        });
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((backend, secrets)) = self.checked(cx) else {
            return;
        };
        let Some(target) = &self.target else {
            return;
        };
        let interval = target.fields.interval.read(cx).value().trim().parse();
        let edit = SyncEdit {
            sync: backend,
            interval: interval.unwrap_or(0),
            skip: skip_patterns(&target.fields.skip.read(cx).value()),
        };
        let (app, root) = (self.app.clone(), target.root.clone());
        let saved = self.main.update(cx, |_, window, cx| {
            app.update(cx, |app, cx| {
                // The window shows another Space by now: these settings are not for it.
                if app.root() != Some(root.as_path()) {
                    return false;
                }
                sync_ui::save_settings(app, root.clone(), edit, secrets, window, cx);
                true
            })
        });
        if matches!(saved, Ok(Ok(true))) {
            window.remove_window();
        } else {
            self.result = Some(Err("This vault is not open any more.".into()));
            cx.notify();
        }
    }

    /// The folder panel. Picking also stores the bookmark the sandbox needs.
    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = paths.await
                && let Some(path) = paths.pop()
            {
                this.update_in(cx, |this, window, cx| {
                    let text = path.to_string_lossy().into_owned();
                    if let Some(target) = &this.target {
                        target
                            .fields
                            .folder
                            .update(cx, |input, cx| input.set_value(text, window, cx));
                    }
                    this.app
                        .update(cx, |app, cx| app.remember_sync_folder(&path, cx))
                        .ok();
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn sync_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let note = |text: &'static str| div().text_size(px(12.)).text_color(muted).child(text);
        let Some(target) = &self.target else {
            return note("Open a folder or a vault to set up sync.").into_any_element();
        };
        let row = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .gap_1()
                .child(div().text_size(px(12.)).text_color(muted).child(label))
                .child(Input::new(input).small())
        };
        let providers = [
            (Provider::S3, "Amazon S3"),
            (Provider::R2, "Cloudflare R2"),
            (Provider::Folder, "Folder"),
        ]
        .map(|(provider, label)| {
            Button::new(label)
                .small()
                .ghost()
                .label(label)
                .selected(self.provider == provider)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.provider = provider;
                    this.result = None;
                    cx.notify();
                }))
        });
        let f = &target.fields;
        let destination = match self.provider {
            Provider::Folder => {
                let folder = f.folder.read(cx).value();
                v_flex().gap_1().child(note("Folder")).child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("choose-folder")
                                .small()
                                .label("Choose…")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.choose_folder(window, cx)
                                })),
                        )
                        .child(div().min_w_0().truncate().child(if folder.is_empty() {
                            "No folder chosen".into()
                        } else {
                            folder
                        })),
                )
            }
            provider => v_flex()
                .gap_2()
                .child(row("Bucket", &f.bucket))
                .when(provider == Provider::S3, |this| {
                    this.child(row("Region", &f.region))
                        .child(row("Endpoint (empty for AWS)", &f.endpoint))
                })
                .when(provider == Provider::R2, |this| {
                    this.child(row(
                        "Endpoint: https://<account id>.r2.cloudflarestorage.com",
                        &f.endpoint,
                    ))
                })
                .child(row("Prefix", &f.prefix))
                .child(row("Access key id", &f.access_key))
                .child(row("Secret access key", &f.secret))
                .child(note(
                    "The keys and the passphrase stay in the macOS Keychain.",
                )),
        };
        let result = self.result.clone().map(|result| {
            let (text, color) = match result {
                Ok(text) => (text, cx.theme().success),
                Err(text) => (text, cx.theme().danger),
            };
            div().text_size(px(12.)).text_color(color).child(text)
        });
        v_flex()
            .gap_3()
            .child(h_flex().gap_1().children(providers))
            .child(destination)
            .child(row("Passphrase (encrypts everything)", &f.passphrase))
            .child(row("Passphrase again", &f.again))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(cx.theme().warning)
                    .child("A lost passphrase cannot be recovered."),
            )
            .child(row("Automatic sync every N minutes", &f.interval))
            .child(row(
                "Skip these paths (globs, separated by commas)",
                &f.skip,
            ))
            .children(result)
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(
                        Button::new("test")
                            .small()
                            .label("Test connection")
                            .on_click(cx.listener(|this, _, _, cx| this.test(cx))),
                    )
                    .child(
                        Button::new("save")
                            .small()
                            .primary()
                            .label("Save")
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
            .into_any_element()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.sync_page(cx);
        let theme = cx.theme();
        let nav = v_flex()
            .w(px(180.))
            .h_full()
            .flex_none()
            .p_2()
            .gap_0p5()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(theme.muted_foreground)
                    .child("Vault"),
            )
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(theme.list_active)
                    .child("Sync"),
            );
        v_flex()
            .key_context("TasApp")
            .track_focus(&self.focus)
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.))
            .on_action(|_: &CloseDocument, window, _| window.remove_window())
            .on_action(|_: &Dismiss, window, _| window.remove_window())
            .child(
                TitleBar::new()
                    .h(px(theme::TITLE_STRIP_HEIGHT))
                    .bg(theme.title_bar)
                    .child(div().text_size(px(12.)).child("Settings")),
            )
            .child(
                h_flex().flex_1().min_h_0().child(nav).child(
                    div()
                        .id("settings-page")
                        .flex_1()
                        .h_full()
                        .overflow_y_scroll()
                        .p_4()
                        .child(page),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s3(bucket: &str, endpoint: &str) -> BackendConfig {
        BackendConfig::S3 {
            bucket: bucket.into(),
            region: "auto".into(),
            endpoint: endpoint.into(),
            prefix: String::new(),
        }
    }

    #[test]
    fn provider_of_the_stored_backend() {
        assert_eq!(Provider::of(None), Provider::S3);
        assert_eq!(Provider::of(Some(&s3("b", ""))), Provider::S3);
        let r2 = s3("b", "https://abc.r2.cloudflarestorage.com");
        assert_eq!(Provider::of(Some(&r2)), Provider::R2);
        let folder = BackendConfig::Fs { root: "/x".into() };
        assert_eq!(Provider::of(Some(&folder)), Provider::Folder);
    }

    #[test]
    fn skip_paths_split_at_commas_and_lines_but_not_in_braces() {
        assert_eq!(skip_patterns(" *.tmp, drafts/ ,,"), ["*.tmp", "drafts/"]);
        assert!(skip_patterns("  ").is_empty());
        assert_eq!(
            skip_patterns("*.{png,jpg}, src/{a,b}/x\nbuild/"),
            ["*.{png,jpg}", "src/{a,b}/x", "build/"]
        );
        // A brace left open ends at the line.
        assert_eq!(skip_patterns("a{b,c\nd,e"), ["a{b,c", "d", "e"]);
        let patterns = vec!["*.{png,jpg}".to_owned(), "drafts/".to_owned()];
        assert_eq!(skip_patterns(&patterns.join(", ")), patterns);
    }

    #[test]
    fn saving_sync_settings_keeps_the_rest_of_the_current_config() {
        let mut current = Config {
            external_editor: Some("zed".into()),
            sync_interval_minutes: 1,
            ..Config::default()
        };
        current.index.exclude = vec!["vendor/".into()];
        let edit = SyncEdit {
            sync: s3("b", ""),
            interval: 5,
            skip: vec!["*.tmp".into()],
        };
        let mut merged = current.clone();
        edit.apply(&mut merged);
        assert_eq!(merged.sync, Some(s3("b", "")));
        assert_eq!(merged.sync_interval_minutes, 5);
        assert_eq!(merged.sync_exclude, ["*.tmp"]);
        assert_eq!(merged.external_editor, current.external_editor);
        assert_eq!(merged.index, current.index);
    }

    #[test]
    fn settings_need_a_destination_and_matching_passphrases() {
        assert_eq!(
            problem(&s3("", ""), "p", "p"),
            Some("Enter the bucket name.")
        );
        let empty = BackendConfig::Fs {
            root: String::new(),
        };
        assert_eq!(problem(&empty, "p", "p"), Some("Choose a folder."));
        assert_eq!(problem(&s3("b", ""), "", ""), Some("Enter the passphrase."));
        assert_eq!(
            problem(&s3("b", ""), "p", "q"),
            Some("The two passphrases differ.")
        );
        assert_eq!(problem(&s3("b", ""), "p", "p"), None);
    }
}
