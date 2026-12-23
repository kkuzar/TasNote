//! Saving without losing work: the check against a newer version on disk, and the prompt before
//! the unsaved tabs go away (Quit, Open Folder, window close).

use crate::app::{TasApp, lock};
use gpui::{AsyncWindowContext, Context, PromptLevel, Task, WeakEntity, Window};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Hash of the content a tab last loaded or saved. Shared with the background save, so two saves
/// in a row do not look like a change made by someone else.
pub type DiskHash = Arc<Mutex<blake3::Hash>>;

pub fn hash(text: &str) -> blake3::Hash {
    blake3::hash(text.as_bytes())
}

/// True if writing `buffer` would destroy a version the tab has not seen. `on_disk` is `None`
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

/// The question to ask before the tabs go away; `None` if nothing is unsaved.
pub fn unsaved_message(dirty: &[String]) -> Option<String> {
    match dirty {
        [] => None,
        [path] => Some(format!("Save the changes to {path}?")),
        _ => Some(format!("Save the changes to {} files?", dirty.len())),
    }
}

/// What the user wants to do that closes all tabs.
#[derive(Clone)]
pub enum Leave {
    Quit,
    CloseWindow,
    Open(PathBuf),
}

enum Written {
    Saved,
    Conflict,
}

impl TasApp {
    fn dirty_paths(&self) -> Vec<String> {
        self.tabs
            .iter()
            .filter(|t| t.dirty)
            .map(|t| t.path.clone())
            .collect()
    }

    /// Answer to the native close button: `false` keeps the window while the prompt is open.
    pub fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.dirty_paths().is_empty() {
            return true;
        }
        self.leave(Leave::CloseWindow, window, cx);
        false
    }

    /// Does `leave` at once, or after "Save All" or "Discard" if a tab is unsaved.
    pub fn leave(&mut self, leave: Leave, window: &mut Window, cx: &mut Context<Self>) {
        if self.leaving {
            return;
        }
        let dirty = self.dirty_paths();
        let Some(message) = unsaved_message(&dirty) else {
            self.finish_leave(leave, window, cx);
            return;
        };
        self.leaving = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some(&dirty.join("\n")),
            &["Save All", "Discard", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let mut saved = answer == Ok(0);
            if saved {
                for path in dirty {
                    let Ok(task) =
                        this.update_in(cx, |this, window, cx| this.save_tab(path, window, cx))
                    else {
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
                if answer == Ok(1) {
                    this.finish_leave(leave, window, cx);
                } else if saved {
                    // Asks again if something was typed while the files were saved.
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
            Leave::CloseWindow => window.remove_window(),
            Leave::Open(root) => self.open_root(root, window, cx),
        }
    }

    pub fn save_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.active_tab().map(|t| t.path.clone()) {
            self.save_tab(path, window, cx).detach();
        }
    }

    /// Saves the tab of `path`. `false` if the user cancelled or the save failed.
    fn save_tab(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        cx.spawn_in(window, async move |this, cx| {
            save_flow(this, path, cx).await == Some(true)
        })
    }
}

/// `None` if the tab, the workspace or the window is gone.
async fn save_flow(
    this: WeakEntity<TasApp>,
    path: String,
    cx: &mut AsyncWindowContext,
) -> Option<bool> {
    let (ws, text, version, disk_hash) = this
        .update(cx, |this, cx| {
            let tab = this.tabs.iter().find(|t| t.path == path)?;
            Some((
                this.ws.clone()?,
                tab.editor.read(cx).value().to_string(),
                tab.version,
                tab.disk_hash.clone(),
            ))
        })
        .ok()??;

    let mut overwrite = false;
    loop {
        let written = {
            let (ws, rel, text, disk_hash) =
                (ws.clone(), path.clone(), text.clone(), disk_hash.clone());
            cx.background_executor()
                .spawn(async move {
                    let ws = lock(&ws);
                    let mut known = disk_hash.lock().unwrap_or_else(PoisonError::into_inner);
                    let on_disk = ws.read(&rel).ok().map(|t| hash(&t));
                    if !overwrite && is_conflict(*known, on_disk, hash(&text)) {
                        return Ok(Written::Conflict);
                    }
                    ws.save(&rel, &text)?;
                    *known = hash(&text);
                    anyhow::Ok(Written::Saved)
                })
                .await
        };
        match written {
            Ok(Written::Saved) => {
                this.update(cx, |this, cx| {
                    if let Some(tab) = this.tabs.iter_mut().find(|t| t.path == path) {
                        tab.dirty = tab.version != version;
                        tab.changed_on_disk = false;
                    }
                    cx.notify();
                })
                .ok()?;
                return Some(true);
            }
            Ok(Written::Conflict) => {
                let answer = this
                    .update_in(cx, |_, window, cx| {
                        window.prompt(
                            PromptLevel::Warning,
                            &format!("{path} changed on disk"),
                            Some("Another program or a sync changed or removed this file."),
                            &["Overwrite", "Keep both", "Cancel"],
                            cx,
                        )
                    })
                    .ok()?
                    .await;
                match answer {
                    Ok(0) => overwrite = true,
                    Ok(1) => break,
                    _ => return Some(false),
                }
            }
            Err(err) => {
                this.update_in(cx, |this, window, cx| {
                    this.notify_error(format!("Cannot save {path}: {err:#}"), window, cx)
                })
                .ok()?;
                return Some(false);
            }
        }
    }

    // Keep both: the buffer goes to a copy, then the tab shows the version on disk.
    let rel = path.clone();
    let kept = cx
        .background_executor()
        .spawn(async move {
            let ws = lock(&ws);
            let mut n = 1;
            while ws.abs(&conflict_path(&rel, n)).exists() {
                n += 1;
            }
            let copy = conflict_path(&rel, n);
            ws.save(&copy, &text)?;
            anyhow::Ok((copy, ws.read(&rel).ok()))
        })
        .await;
    this.update_in(cx, |this, window, cx| {
        let (copy, disk) = match kept {
            Ok(kept) => kept,
            Err(err) => {
                this.notify_error(format!("Cannot keep a copy of {path}: {err:#}"), window, cx);
                return false;
            }
        };
        this.refresh_tree(window, cx);
        let Some(ix) = this.tabs.iter().position(|t| t.path == path) else {
            return false;
        };
        let tab = &mut this.tabs[ix];
        // Typed since the copy was made: leave the buffer alone.
        if tab.version != version {
            return false;
        }
        tab.dirty = false;
        tab.changed_on_disk = false;
        match disk {
            Some(disk) => {
                *tab.disk_hash.lock().unwrap_or_else(PoisonError::into_inner) = hash(&disk);
                tab.editor
                    .clone()
                    .update(cx, |e, cx| e.set_value(disk, window, cx));
                if this.active == Some(ix) {
                    this.schedule_preview(Duration::ZERO, window, cx);
                }
            }
            // The file is gone: the copy takes the place of the tab.
            None => {
                this.remove_tab(ix, window, cx);
                this.open_file(&copy, None, window, cx);
            }
        }
        cx.notify();
        true
    })
    .ok()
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
    fn prompt_only_with_unsaved_tabs() {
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
