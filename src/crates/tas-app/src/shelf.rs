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
use std::collections::{HashMap, HashSet};
use tas_workspace::{DirEntry, Location, TaskHit, Workspace};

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

/// The listed children of each folder of the Files view; `""` is the root.
pub type Dirs = HashMap<String, Vec<DirEntry>>;

/// One row of the Files view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub entry: DirEntry,
    pub depth: usize,
}

/// Lists the root and the expanded folders, and nothing else. A folder that is gone lists
/// as nothing.
pub fn load_dirs(ws: &Workspace, expanded: &HashSet<String>) -> Dirs {
    std::iter::once("")
        .chain(expanded.iter().map(String::as_str))
        .filter_map(|dir| Some((dir.to_owned(), ws.list_dir(dir).ok()?)))
        .collect()
}

/// The rows: the root's children, and below each expanded folder its own.
pub fn flatten(dirs: &Dirs, expanded: &HashSet<String>) -> Vec<Node> {
    fn walk(dirs: &Dirs, expanded: &HashSet<String>, dir: &str, depth: usize, out: &mut Vec<Node>) {
        for entry in dirs.get(dir).into_iter().flatten() {
            out.push(Node {
                entry: entry.clone(),
                depth,
            });
            if entry.is_dir && expanded.contains(&entry.path) {
                walk(dirs, expanded, &entry.path, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dirs, expanded, "", 0, &mut out);
    out
}

pub struct Shelf {
    pub open: bool,
    pub view: ShelfView,
    pub dirs: Dirs,
    /// [`flatten`] of `dirs`.
    pub tree: Vec<Node>,
    /// The running listing; a newer one replaces it.
    pub tree_task: Task<()>,
    /// Scroll to `revealed` when the next listing arrives.
    pub scroll_pending: bool,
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
            dirs: Dirs::new(),
            tree: Vec::new(),
            tree_task: Task::ready(()),
            scroll_pending: false,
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
        self.dirs.clear();
        self.tree.clear();
        self.tree_task = Task::ready(());
        self.scroll_pending = false;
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

    /// Takes a new listing.
    pub fn set_dirs(&mut self, dirs: Dirs) {
        self.dirs = dirs;
        self.rebuild();
        if std::mem::take(&mut self.scroll_pending) {
            self.scroll_to_revealed();
        }
    }

    /// Makes the rows again from what is listed.
    pub fn rebuild(&mut self) {
        self.tree = flatten(&self.dirs, &self.expanded);
    }

    /// Scrolls the Files view to the revealed row.
    fn scroll_to_revealed(&self) {
        let found = self
            .revealed
            .as_ref()
            .and_then(|p| self.tree.iter().position(|n| &n.entry.path == p));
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

/// Virtualized: only the rows on screen are built, so a folder of 100,000 files scrolls.
fn files(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    if app.shelf.tree.is_empty() {
        return hint("No files", cx);
    }
    uniform_list(
        "tree",
        app.shelf.tree.len(),
        cx.processor(
            move |app: &mut TasApp, range: std::ops::Range<usize>, _, cx| {
                let theme = cx.theme().clone();
                let current = app.active_entry().map(|e| e.path.as_str());
                let revealed = app.shelf.revealed.as_deref();
                range
                    .filter_map(|ix| Some((ix, app.shelf.tree.get(ix)?)))
                    .map(|(ix, node)| {
                        let entry = &node.entry;
                        let selected = current == Some(entry.path.as_str())
                            || revealed == Some(entry.path.as_str());
                        let open = app.shelf.expanded.contains(&entry.path);
                        let icon = match (entry.is_dir && entry.has_children, open) {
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
                            .pl(px(10. + 14. * node.depth as f32))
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
            },
        ),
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
    fn rows_are_the_expanded_listings_only() {
        let entry = |path: &str, is_dir| DirEntry {
            path: path.into(),
            name: path.rsplit('/').next().unwrap().into(),
            is_dir,
            has_children: is_dir,
        };
        let dirs = Dirs::from([
            ("".into(), vec![entry("src", true), entry("a.md", false)]),
            ("src".into(), vec![entry("src/m", true)]),
            ("src/m".into(), vec![entry("src/m/x.rs", false)]),
        ]);
        let paths = |open: &[&str]| -> Vec<(String, usize)> {
            let expanded = open.iter().map(|s| (*s).to_owned()).collect();
            flatten(&dirs, &expanded)
                .into_iter()
                .map(|n| (n.entry.path, n.depth))
                .collect()
        };
        assert_eq!(paths(&[]), [("src".into(), 0), ("a.md".into(), 0)]);
        // A listed folder under a closed one stays hidden.
        assert_eq!(paths(&["src/m"]).len(), 2);
        assert_eq!(
            paths(&["src", "src/m"]),
            [
                ("src".into(), 0),
                ("src/m".into(), 1),
                ("src/m/x.rs".into(), 2),
                ("a.md".into(), 0)
            ]
        );
    }

    #[test]
    fn views_by_space() {
        assert_eq!(ShelfView::of(SpaceKind::Vault).len(), 3);
        assert_eq!(ShelfView::of(SpaceKind::Folder).len(), 2);
    }
}
