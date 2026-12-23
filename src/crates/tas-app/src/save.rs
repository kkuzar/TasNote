//! Saving without losing work: the check against a newer version on disk, and the question before
//! the unsaved documents go away. Quit and window close ask with a native prompt, because the
//! window may be hidden or about to go; everything else asks in the PromptStrip.

use crate::app::TasApp;
use futures::channel::oneshot;
use gpui::{AsyncWindowContext, Context, PromptLevel, Task, WeakEntity, Window};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Hash of the content a document last loaded or saved. Shared with the background save, so two saves
/// in a row do not look like a change made by someone else.
pub type DiskHash = Arc<Mutex<blake3::Hash>>;

pub fn hash(text: &str) -> blake3::Hash {
    blake3::hash(text.as_bytes())
}

/// True if writing `buffer` would destroy a version the document has not seen. `on_disk` is `None`
/// when the file is gone or cannot be read as text.
pub fn is_conflict(
    known: blake3::Hash,
    on_disk: Option<blake3::Hash>,
    buffer: blake3::Hash,
) -> bool {
    on_disk.is_none_or(|disk| disk != known && disk != buffer)
}

/// `dir/stem (conflict local).ext`; `n` > 1 adds a number, to keep older copies.
pub fn conflict_path(rel: &str, n: u32) -> String {
    let start = rel.rfind('/').map_or(0, |i| i + 1);
    let (dir, name) = rel.split_at(start);
    let dot = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
    let (stem, ext) = name.split_at(dot);
    let number = if n > 1 {
        format!(" {n}")
    } else {
        String::new()
    };
    format!("{dir}{stem} (conflict local{number}){ext}")
}

/// The question to ask before the documents go away; `None` if nothing is unsaved.
pub fn unsaved_message(dirty: &[String]) -> Option<String> {
    match dirty {
        [] => None,
        [path] => Some(format!("Save the changes to {path}?")),
        _ => Some(format!("Save the changes to {} files?", dirty.len())),
    }
}

/// What the user wants to do that closes all documents.
#[derive(Clone)]
pub enum Leave {
    Quit,
    CloseWindow,
    /// Another Folder, Vault or File.
    Open(PathBuf),
}

enum Written {
    Saved,
    Conflict,
}

impl TasApp {
    fn dirty_paths(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| e.dirty)
            .map(|e| e.path.clone())
            .collect()
    }

    /// Answer to the native close button: `false` keeps the window while the prompt is open.
    pub fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.dirty_paths().is_empty() {
            self.close_settings(cx);
            return true;
        }
        self.leave(Leave::CloseWindow, window, cx);
        false
    }

    /// Does `leave` at once, or after "Save All" or "Discard" if a document is unsaved.
    pub fn leave(&mut self, leave: Leave, window: &mut Window, cx: &mut Context<Self>) {
        if self.leaving {
            return;
        }
        let dirty = self.dirty_paths();
        let Some(message) = unsaved_message(&dirty) else {
            self.finish_leave(leave, window, cx);
            return;
        };
        const BUTTONS: &[&str] = &["Save All", "Discard", "Cancel"];
        let answer = if matches!(leave, Leave::Open(_)) {
            let detail = dirty.join(", ");
            self.ask(message, detail, BUTTONS, None, false, cx)
        } else {
            self.leaving = true;
            let native = window.prompt(
                PromptLevel::Warning,
                &message,
                Some(&dirty.join("\n")),
                BUTTONS,
                cx,
            );
            let (send, receive) = oneshot::channel();
            cx.spawn(async move |_, _| {
                if let Ok(choice) = native.await {
                    let _ = send.send(choice);
                } else {
                    let _ = send.send(2);
                }
            })
            .detach();
            receive
        };
        cx.spawn_in(window, async move |this, cx| {
            // An error: another PromptStrip replaced this one.
            let Ok(answer) = answer.await else { return };
            let mut saved = answer == 0;
            if saved {
                if this.update(cx, |this, _| this.leaving = true).is_err() {
                    return;
                }
                for path in &dirty {
                    let Ok(task) = this.update_in(cx, |this, window, cx| {
                        this.save_document(path.clone(), false, window, cx)
                    }) else {
                        return;
                    };
                    if !task.await {
                        saved = false;
                        break;
                    }
                }
            }
            this.update_in(cx, |this, window, cx| {
                this.leaving = false;
                // Discard only what the question named.
                let discard = answer == 1 && this.dirty_paths().iter().all(|p| dirty.contains(p));
                if discard {
                    this.finish_leave(leave, window, cx);
                } else if saved || answer == 1 {
                    // Asks again if something was typed in the meantime.
                    this.leave(leave, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn finish_leave(&mut self, leave: Leave, window: &mut Window, cx: &mut Context<Self>) {
        match leave {
            Leave::Quit => cx.quit(),
            Leave::CloseWindow => {
                self.close_settings(cx);
                window.remove_window();
            }
            Leave::Open(path) => self.open_path(path, window, cx),
        }
    }

    fn close_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(settings) = self.settings.take() {
            // Closed already: nothing to do.
            settings
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        }
    }

    pub fn save_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.active_entry().map(|e| e.path.clone()) {
            self.save_document(path, false, window, cx).detach();
        }
    }

    /// Saves the document of `path`. `false` if the user cancelled or the save failed.
    fn save_document(
        &mut self,
        path: String,
        overwrite: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if let Some(view) = self.byte_view(&path) {
            return self.save_bytes(path, view, window, cx);
        }
        if let Some(view) = self.big_page(&path) {
            return self.save_big(view, cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            save_flow(this, path, overwrite, cx).await == Some(true)
        })
    }

    /// Asks what to do with a dirty document whose file changed; typing waits for the answer.
    pub fn ask_changed_on_disk(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = self.ask_conflict(&path, cx);
        cx.spawn_in(window, async move |this, cx| {
            match answer.await.ok().and_then(choice) {
                Some(Choice::Reload) => {
                    reload(this, path, cx).await;
                }
                Some(Choice::KeepMine) => keep_mine(this, path, cx).await,
                Some(Choice::SaveAs) => {
                    keep_both(this, path, cx).await;
                }
                None => {}
            }
        })
        .detach();
    }

    fn ask_conflict(&mut self, path: &str, cx: &mut Context<Self>) -> oneshot::Receiver<usize> {
        self.ask(
            format!("{path} changed on disk"),
            "Another program or a sync changed or removed this file.".into(),
            CHANGED_ON_DISK,
            Some(path.to_owned()),
            true,
            cx,
        )
    }
}

/// `None` if the document, the Space or the window is gone.
async fn save_flow(
    this: WeakEntity<TasApp>,
    path: String,
    mut overwrite: bool,
    cx: &mut AsyncWindowContext,
) -> Option<bool> {
    loop {
        let (store, text, version, disk_hash) = this
            .update(cx, |this, cx| {
                let entry = &this.entries[this.entry_index(&path)?];
                Some((
                    this.store.clone()?,
                    entry.page.text(cx),
                    entry.version,
                    entry.disk_hash.clone(),
                ))
            })
            .ok()??;
        let written = {
            let rel = path.clone();
            cx.background_executor()
                .spawn(async move {
                    let mut known = disk_hash.lock().unwrap_or_else(PoisonError::into_inner);
                    let on_disk = store.read(&rel).ok().map(|t| hash(&t));
                    if !overwrite && is_conflict(*known, on_disk, hash(&text)) {
                        return Ok(Written::Conflict);
                    }
                    store.save(&rel, &text)?;
                    *known = hash(&text);
                    anyhow::Ok(Written::Saved)
                })
                .await
        };
        match written {
            Ok(Written::Saved) => {
                this.update(cx, |this, cx| {
                    if let Some(ix) = this.entry_index(&path) {
                        let entry = &mut this.entries[ix];
                        entry.dirty = entry.version != version;
                    }
                    cx.notify();
                })
                .ok()?;
                return Some(true);
            }
            Ok(Written::Conflict) => {
                let answer = this
                    .update_in(cx, |this, window, cx| {
                        // The question is about this document: show it.
                        if let Some(ix) = this.entry_index(&path) {
                            this.activate(ix, window, cx);
                        }
                        this.ask_conflict(&path, cx)
                    })
                    .ok()?
                    .await;
                match answer.ok().and_then(choice) {
                    Some(Choice::Reload) => return Some(reload(this, path, cx).await),
                    Some(Choice::KeepMine) => overwrite = true,
                    Some(Choice::SaveAs) => return Some(keep_both(this, path, cx).await),
                    None => return Some(false),
                }
            }
            Err(err) => {
                this.update(cx, |this, cx| {
                    this.notify_error(format!("Cannot save {path}: {err:#}"), cx)
                })
                .ok()?;
                return Some(false);
            }
        }
    }
}

/// The buttons of the changed-on-disk PromptStrip (docs/design/ui.md).
const CHANGED_ON_DISK: &[&str] = &["Reload", "Keep mine", "Save As"];

#[derive(Debug, PartialEq, Eq)]
enum Choice {
    /// The document shows the version on disk; the typed text is gone.
    Reload,
    /// The typed text stays and the next save writes over the version on disk.
    KeepMine,
    /// The typed text goes to a copy; the document shows the version on disk.
    SaveAs,
}

fn choice(button: usize) -> Option<Choice> {
    match *CHANGED_ON_DISK.get(button)? {
        "Reload" => Some(Choice::Reload),
        "Keep mine" => Some(Choice::KeepMine),
        _ => Some(Choice::SaveAs),
    }
}

/// Reload: the document takes the version on disk. `false` if it cannot be read.
async fn reload(this: WeakEntity<TasApp>, path: String, cx: &mut AsyncWindowContext) -> bool {
    let Ok(Some(store)) = this.update(cx, |this, _| this.store.clone()) else {
        return false;
    };
    let rel = path.clone();
    let disk = cx
        .background_executor()
        .spawn(async move { store.read(&rel) })
        .await;
    this.update_in(cx, |this, window, cx| {
        let disk = match disk {
            Ok(disk) => disk,
            Err(err) => {
                this.notify_error(format!("Cannot reload {path}: {err:#}"), cx);
                return false;
            }
        };
        let Some(ix) = this.entry_index(&path) else {
            return false;
        };
        let entry = &mut this.entries[ix];
        *entry
            .disk_hash
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = hash(&disk);
        entry.dirty = false;
        entry.encoding = crate::editor::EncodingChip::detect(&disk);
        entry.page.set_text(disk, window, cx);
        if this.active == Some(ix) {
            this.schedule_preview(Duration::ZERO, window, cx);
        }
        cx.notify();
        true
    })
    .unwrap_or(false)
}

/// Keep mine: the version on disk counts as seen, so the next save writes over it. A file that
/// is gone is asked about again at the save.
async fn keep_mine(this: WeakEntity<TasApp>, path: String, cx: &mut AsyncWindowContext) {
    let Ok(Some((store, disk_hash))) = this.update(cx, |this, _| {
        let entry = &this.entries[this.entry_index(&path)?];
        Some((this.store.clone()?, entry.disk_hash.clone()))
    }) else {
        return;
    };
    cx.background_executor()
        .spawn(async move {
            if let Ok(disk) = store.read(&path) {
                *disk_hash.lock().unwrap_or_else(PoisonError::into_inner) = hash(&disk);
            }
        })
        .await;
}

/// Keep both: the buffer goes to a copy, then the document shows the version on disk.
async fn keep_both(this: WeakEntity<TasApp>, path: String, cx: &mut AsyncWindowContext) -> bool {
    let Ok(Some((store, text, version))) = this.update(cx, |this, cx| {
        let entry = &this.entries[this.entry_index(&path)?];
        Some((this.store.clone()?, entry.page.text(cx), entry.version))
    }) else {
        return false;
    };
    let rel = path.clone();
    let kept = cx
        .background_executor()
        .spawn(async move {
            let mut n = 1;
            while store.exists(&conflict_path(&rel, n)) {
                n += 1;
            }
            let copy = conflict_path(&rel, n);
            store.save(&copy, &text)?;
            anyhow::Ok((copy, store.read(&rel).ok()))
        })
        .await;
    this.update_in(cx, |this, window, cx| {
        let (copy, disk) = match kept {
            Ok(kept) => kept,
            Err(err) => {
                this.notify_error(format!("Cannot keep a copy of {path}: {err:#}"), cx);
                return false;
            }
        };
        this.refresh_tree(window, cx);
        let Some(ix) = this.entry_index(&path) else {
            return false;
        };
        let entry = &mut this.entries[ix];
        // Typed since the copy was made: leave the buffer alone.
        if entry.version != version {
            return false;
        }
        entry.dirty = false;
        match disk {
            Some(disk) => {
                *entry
                    .disk_hash
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = hash(&disk);
                entry.page.set_text(disk, window, cx);
                if this.active == Some(ix) {
                    this.schedule_preview(Duration::ZERO, window, cx);
                }
            }
            // The file is gone: the copy takes its place.
            None => {
                this.remove_entry(&path, window, cx);
                this.open_file(&copy, None, window, cx);
            }
        }
        this.notify(
            crate::status_bar::Level::Info,
            format!("Your text is in {copy}"),
            cx,
        );
        true
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_file_names() {
        assert_eq!(conflict_path("a.md", 1), "a (conflict local).md");
        assert_eq!(
            conflict_path("x.y/b.tar.gz", 1),
            "x.y/b.tar (conflict local).gz"
        );
        assert_eq!(
            conflict_path("d/Makefile", 2),
            "d/Makefile (conflict local 2)"
        );
        assert_eq!(conflict_path(".env", 1), ".env (conflict local)");
    }

    #[test]
    fn save_conflicts_only_with_an_unseen_version() {
        let (seen, other, buffer) = (hash("seen"), hash("other"), hash("buffer"));
        assert!(!is_conflict(seen, Some(seen), buffer));
        assert!(!is_conflict(seen, Some(buffer), buffer));
        assert!(is_conflict(seen, Some(other), buffer));
        assert!(is_conflict(seen, None, buffer));
    }

    #[test]
    fn changed_on_disk_asks_reload_keep_mine_or_save_as() {
        assert_eq!(CHANGED_ON_DISK, ["Reload", "Keep mine", "Save As"]);
        assert_eq!(choice(0), Some(Choice::Reload));
        assert_eq!(choice(1), Some(Choice::KeepMine));
        assert_eq!(choice(2), Some(Choice::SaveAs));
        assert_eq!(choice(3), None);
    }

    #[test]
    fn prompt_only_with_unsaved_documents() {
        assert_eq!(unsaved_message(&[]), None);
        assert_eq!(
            unsaved_message(&["a.md".into()]).as_deref(),
            Some("Save the changes to a.md?")
        );
        assert_eq!(
            unsaved_message(&["a.md".into(), "b.md".into()]).as_deref(),
            Some("Save the changes to 2 files?")
        );
    }
}
