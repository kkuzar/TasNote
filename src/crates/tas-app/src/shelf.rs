//! The Shelf (left drawer, ⌘1) and its ShelfViews: Files, Search and, in a Vault, Tags.
//! Also the list pieces that the Details drawer shares.

use crate::app::TasApp;
use crate::{SpaceKind, theme};
use gpui::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollStrategy, StatefulInteractiveElement as _, Styled as _, Task, UniformListScrollHandle,
    div, prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::input::{Input, InputState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use std::collections::HashSet;
use tas_workspace::{Location, TaskHit, TreeEntry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShelfView {
    Files,
    Search,
    Tags,
}

impl ShelfView {
    /// The ShelfViews of a Space. (Git comes later.)
    pub fn of(space: SpaceKind) -> &'static [(Self, &'static str)] {
        match space {
            SpaceKind::Vault => &[
                (Self::Files, "Files"),
                (Self::Search, "Search"),
                (Self::Tags, "Tags"),
            ],
            _ => &[(Self::Files, "Files"), (Self::Search, "Search")],
        }
    }
}

pub struct Shelf {
    pub open: bool,
    pub view: ShelfView,
    pub tree: Vec<TreeEntry>,
    pub expanded: HashSet<String>,
    /// The file or folder a Path segment asked for.
    pub revealed: Option<String>,
    pub scroll: UniformListScrollHandle,
    pub search: Entity<InputState>,
    pub hits: Vec<Location>,
    pub search_task: Task<()>,
    pub tags: Vec<(String, usize)>,
    pub tasks: Vec<TaskHit>,
}

impl Shelf {
    pub fn new(search: Entity<InputState>) -> Self {
        Self {
            open: false,
            view: ShelfView::Files,
            tree: Vec::new(),
            expanded: HashSet::new(),
            revealed: None,
            scroll: UniformListScrollHandle::default(),
            search,
            hits: Vec::new(),
            search_task: Task::ready(()),
            tags: Vec::new(),
            tasks: Vec::new(),
        }
    }

    /// Forgets the data of the last Space.
    pub fn reset(&mut self) {
        self.view = ShelfView::Files;
        self.tree.clear();
        self.expanded.clear();
        self.revealed = None;
        self.hits.clear();
        self.tags.clear();
        self.tasks.clear();
    }

    /// Expands the folders down to `path` (itself too, if it is a folder).
    pub fn expand_to(&mut self, path: &str, is_dir: bool) {
        for (ix, _) in path.match_indices('/') {
            self.expanded.insert(path[..ix].to_owned());
        }
        if is_dir {
            self.expanded.insert(path.to_owned());
        }
        self.revealed = Some(path.to_owned());
    }

    /// Scrolls the Files view to the revealed row.
    pub fn scroll_to_revealed(&self) {
        let found = self
            .revealed
            .as_ref()
            .and_then(|p| self.tree.iter().position(|e| &e.path == p));
        if let Some(ix) = found {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
    }
}

/// A drawer's view switch: small text, one segment active.
pub fn segmented<V: Copy + PartialEq + 'static>(
    views: &'static [(V, &'static str)],
    active: V,
    select: fn(&mut TasApp, V, &mut gpui::Window, &mut Context<TasApp>),
    cx: &mut Context<TasApp>,
) -> AnyElement {
    let selected = cx.theme().list_active;
    let muted = cx.theme().muted_foreground;
    let foreground = cx.theme().foreground;
    h_flex()
        .flex_none()
        .px_2()
        .py_1p5()
        .gap_0p5()
        .border_b_1()
        .border_color(cx.theme().border)
        .children(views.iter().map(|&(view, label)| {
            div()
                .id(label)
                .px_2()
                .py_0p5()
                .rounded_sm()
                .text_size(px(12.))
                .cursor_pointer()
                .when(view == active, |this| {
                    this.bg(selected).text_color(foreground)
                })
                .when(view != active, |this| this.text_color(muted))
                .on_click(cx.listener(move |this, _, window, cx| select(this, view, window, cx)))
                .child(label)
        }))
        .into_any_element()
}

/// One row of a result list that opens a line of a file.
pub struct Row {
    pub label: String,
    pub detail: String,
    pub indent: usize,
    /// Target file; `None` means the current document.
    pub path: Option<String>,
    pub line: u32,
}

impl Row {
    pub fn from_location(l: &Location) -> Self {
        Self {
            label: format!("{}:{}", l.path, l.line + 1),
            detail: l.preview.clone(),
            indent: 0,
            path: Some(l.path.clone()),
            line: l.line,
        }
    }

    pub fn from_task(t: &TaskHit) -> Self {
        Self {
            label: format!("{} {}", if t.done { "☑" } else { "☐" }, t.text),
            detail: t.location.path.clone(),
            indent: 0,
            path: Some(t.location.path.clone()),
            line: t.location.line,
        }
    }
}

pub fn rows(
    id: &'static str,
    rows: impl IntoIterator<Item = Row>,
    current: Option<&str>,
    cx: &mut Context<TasApp>,
) -> Vec<AnyElement> {
    let hover = cx.theme().list_hover;
    let muted = cx.theme().muted_foreground;
    rows.into_iter()
        .enumerate()
        .filter_map(|(ix, row)| {
            let path = row.path.or_else(|| current.map(str::to_owned))?;
            let line = row.line;
            Some(
                v_flex()
                    .id((id, ix))
                    .flex_none()
                    .px_3()
                    .py_0p5()
                    .pl(px(12. + 12. * row.indent as f32))
                    .cursor_pointer()
                    .hover(|s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_file(&path, Some(line), window, cx)
                    }))
                    .child(div().text_size(px(13.)).truncate().child(row.label))
                    .when(!row.detail.is_empty(), |this| {
                        this.child(
                            div()
                                .text_size(px(12.))
                                .truncate()
                                .text_color(muted)
                                .child(row.detail),
                        )
                    })
                    .into_any_element(),
            )
        })
        .collect()
}

/// A scrolling list, or `empty` as a hint.
pub fn list(
    id: &'static str,
    children: Vec<AnyElement>,
    empty: &'static str,
    cx: &Context<TasApp>,
) -> AnyElement {
    if children.is_empty() {
        return hint(empty, cx);
    }
    v_flex()
        .id(id)
        .size_full()
        .py_1()
        .overflow_y_scroll()
        .children(children)
        .into_any_element()
}

pub fn hint(text: &'static str, cx: &Context<TasApp>) -> AnyElement {
    div()
        .p_3()
        .text_size(px(12.))
        .text_color(theme::faint(cx))
        .child(text)
        .into_any_element()
}

fn files(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let entries = app.shelf.tree.clone();
    let current = app.active_entry().map(|e| e.path.clone());
    let revealed = app.shelf.revealed.clone();
    let expanded = app.shelf.expanded.clone();
    if entries.is_empty() {
        return hint("No files", cx);
    }
    uniform_list(
        "tree",
        entries.len(),
        cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
            let theme = cx.theme().clone();
            range
                .map(|ix| {
                    let entry = &entries[ix];
                    let selected = current.as_deref() == Some(entry.path.as_str())
                        || revealed.as_deref() == Some(entry.path.as_str());
                    let icon = match (entry.is_dir, expanded.contains(&entry.path)) {
                        (true, true) => "▾",
                        (true, false) => "▸",
                        (false, _) => " ",
                    };
                    let path = entry.path.clone();
                    let is_dir = entry.is_dir;
                    h_flex()
                        .id(("entry", ix))
                        .w_full()
                        .h(px(24.))
                        .pl(px(10. + 14. * entry.depth as f32))
                        .gap_1()
                        .text_size(px(13.))
                        .cursor_pointer()
                        .when(selected, |this| this.bg(theme.list_active))
                        .hover(|s| s.bg(theme.list_hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if is_dir {
                                this.toggle_folder(&path, window, cx);
                            } else {
                                this.open_file(&path, None, window, cx);
                            }
                        }))
                        .child(
                            div()
                                .w(px(10.))
                                .text_color(theme.muted_foreground)
                                .child(icon),
                        )
                        .child(div().truncate().child(entry.name.clone()))
                })
                .collect()
        }),
    )
    .track_scroll(&app.shelf.scroll)
    .size_full()
    .into_any_element()
}

fn search(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let hits = rows(
        "hit",
        app.shelf.hits.iter().map(Row::from_location),
        None,
        cx,
    );
    let empty = if app.shelf.search.read(cx).value().trim().is_empty() {
        "Search in notes and code"
    } else {
        "No results"
    };
    v_flex()
        .size_full()
        .child(div().p_2().child(Input::new(&app.shelf.search).small()))
        .when(app.index_state.is_partial(), |this| {
            this.child(
                div()
                    .px_3()
                    .text_size(px(12.))
                    .text_color(cx.theme().warning)
                    .child("partial results"),
            )
        })
        .child(
            div()
                .flex_1()
                .min_h_0()
                .child(list("hits", hits, empty, cx)),
        )
        .into_any_element()
}

fn tags(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let hover = cx.theme().list_hover;
    let muted = cx.theme().muted_foreground;
    let mut children: Vec<AnyElement> = app
        .shelf
        .tags
        .iter()
        .enumerate()
        .map(|(ix, (tag, count))| {
            let query = format!("#{tag}");
            h_flex()
                .id(("tag", ix))
                .flex_none()
                .px_3()
                .py_0p5()
                .justify_between()
                .text_size(px(13.))
                .cursor_pointer()
                .hover(|s| s.bg(hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.search_for(query.clone(), window, cx)
                }))
                .child(format!("#{tag}"))
                .child(div().text_color(muted).child(count.to_string()))
                .into_any_element()
        })
        .collect();
    let tasks = rows("task", app.shelf.tasks.iter().map(Row::from_task), None, cx);
    if !tasks.is_empty() {
        children.push(
            div()
                .flex_none()
                .px_3()
                .pt_3()
                .text_size(px(12.))
                .text_color(muted)
                .child("Open tasks")
                .into_any_element(),
        );
        children.extend(tasks);
    }
    list("tags", children, "No tags", cx)
}

pub fn render(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let switch = segmented(
        ShelfView::of(app.space),
        app.shelf.view,
        TasApp::set_shelf_view,
        cx,
    );
    let view = match app.shelf.view {
        ShelfView::Files => files(app, cx),
        ShelfView::Search => search(app, cx),
        ShelfView::Tags => tags(app, cx),
    };
    v_flex()
        .w(px(theme::SHELF_WIDTH))
        .h_full()
        .flex_none()
        .bg(cx.theme().sidebar)
        .border_r_1()
        .border_color(cx.theme().border)
        .child(switch)
        .child(div().flex_1().min_h_0().child(view))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_by_space() {
        assert_eq!(ShelfView::of(SpaceKind::Vault).len(), 3);
        assert_eq!(ShelfView::of(SpaceKind::Folder).len(), 2);
    }
}
