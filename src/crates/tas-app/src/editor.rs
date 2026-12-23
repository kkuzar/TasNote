//! Open files: one tab per file, each a gpui-component code editor with tree-sitter highlight.

use crate::app::TasApp;
use crate::save::{self, DiskHash};
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Editor, EditorState};
use gpui_component::{ActiveTheme as _, h_flex};
use tas_workspace::{FileKind, Workspace};

pub struct Tab {
    /// Path relative to the root.
    pub path: String,
    pub kind: FileKind,
    pub editor: Entity<EditorState>,
    pub dirty: bool,
    /// Counts edits, so a save that finishes after a newer edit keeps the tab dirty.
    pub version: u64,
    pub disk_hash: DiskHash,
    /// The file on disk differs from `disk_hash` while the tab has unsaved edits.
    pub changed_on_disk: bool,
    _subscription: Subscription,
}

impl Tab {
    pub fn new(path: String, text: &str, window: &mut Window, cx: &mut Context<TasApp>) -> Self {
        let kind = Workspace::file_kind(&path);
        let prose = kind.doc_format.is_some();
        let language = kind.language.clone();
        let disk_hash = DiskHash::new(save::hash(text).into());
        let text = text.to_owned();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .soft_wrap(prose)
                .default_value(text)
        });
        let watched = path.clone();
        let subscription = cx.subscribe_in(&editor, window, move |this, _, event, window, cx| {
            this.on_editor_event(&watched, event, window, cx)
        });
        Self {
            path,
            kind,
            editor,
            dirty: false,
            version: 0,
            disk_hash,
            changed_on_disk: false,
            _subscription: subscription,
        }
    }

    pub fn title(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

pub fn render_editor(tab: &Tab) -> impl IntoElement {
    Editor::new(&tab.editor).bordered(false).h_full()
}

pub fn render_tab_bar(app: &TasApp, cx: &mut Context<TasApp>) -> impl IntoElement {
    let theme = cx.theme();
    h_flex()
        .id("tabs")
        .h(px(32.))
        .flex_none()
        .overflow_x_scroll()
        .bg(theme.tab_bar)
        .border_b_1()
        .border_color(theme.border)
        .children(app.tabs.iter().enumerate().map(|(ix, tab)| {
            let active = app.active == Some(ix);
            h_flex()
                .id(("tab", ix))
                .h_full()
                .px_3()
                .gap_2()
                .text_sm()
                .border_r_1()
                .border_color(theme.border)
                .when(active, |this| {
                    this.bg(theme.tab_active)
                        .text_color(theme.tab_active_foreground)
                })
                .when(!active, |this| this.text_color(theme.tab_foreground))
                .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
                .when(tab.changed_on_disk, |this| {
                    this.child(div().text_color(theme.warning).child("⚠ changed on disk"))
                })
                .child(tab.title().to_owned())
                .child(
                    div()
                        .id(("close", ix))
                        .w(px(14.))
                        .text_color(theme.muted_foreground)
                        .hover(|s| s.text_color(theme.foreground))
                        .child(if tab.dirty { "●" } else { "×" })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(ix, window, cx)
                        })),
                )
        }))
}

/// The tab to show after closing tab `closed`, with `remaining` tabs left.
pub fn next_active(active: Option<usize>, closed: usize, remaining: usize) -> Option<usize> {
    if remaining == 0 {
        return None;
    }
    let active = active.unwrap_or(0);
    Some(if active > closed { active - 1 } else { active }.min(remaining - 1))
}

/// The identifier (`[A-Za-z0-9_]`, not starting with a digit) at byte `offset`, if any.
pub fn word_at(text: &str, offset: usize) -> Option<String> {
    let is_ident = |c: char| c == '_' || c.is_alphanumeric();
    let offset = offset.min(text.len());
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_ident(c))
        .last()
        .map_or(offset, |(i, _)| i);
    let end = text[offset..]
        .char_indices()
        .find(|&(_, c)| !is_ident(c))
        .map_or(text.len(), |(i, _)| offset + i);
    let word = &text[start..end];
    (!word.is_empty() && !word.starts_with(|c: char| c.is_ascii_digit())).then(|| word.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_under_cursor() {
        let text = "let total = sum_all(x1);";
        assert_eq!(word_at(text, 0).as_deref(), Some("let"));
        assert_eq!(word_at(text, 6).as_deref(), Some("total"));
        assert_eq!(word_at(text, 9).as_deref(), Some("total"));
        assert_eq!(word_at(text, 15).as_deref(), Some("sum_all"));
        assert_eq!(word_at(text, 20).as_deref(), Some("x1"));
        assert_eq!(word_at(text, 11), None);
        assert_eq!(word_at("a 42", 3), None);
        assert_eq!(word_at("été", 2).as_deref(), Some("été"));
        assert_eq!(word_at("x", 99).as_deref(), Some("x"));
    }

    #[test]
    fn active_tab_after_close() {
        assert_eq!(next_active(Some(0), 0, 0), None);
        assert_eq!(next_active(Some(2), 2, 2), Some(1));
        assert_eq!(next_active(Some(2), 0, 2), Some(1));
        assert_eq!(next_active(Some(0), 1, 2), Some(0));
        assert_eq!(next_active(Some(1), 1, 3), Some(1));
    }
}
