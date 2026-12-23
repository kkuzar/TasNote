//! The StatusBar: ModeChip, position, LockChip, EncodingChip and the Notice on the left;
//! TaskMeter, SyncState and IndexState on the right. Also the NoticeLog behind the Notice.

use crate::app::TasApp;
use crate::command_bar::thousands;
use crate::editor::{LineEnding, ModeChip};
use crate::{sync_ui, theme};
use gpui::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use std::collections::VecDeque;
use std::rc::Rc;
use tas_workspace::IndexState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// A one-line message. It informs and never asks (asking is the PromptStrip's job).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub level: Level,
    pub text: String,
}

const NOTICE_LOG_CAP: usize = 100;

/// Earlier Notices, newest last.
#[derive(Debug, Default)]
pub struct NoticeLog(VecDeque<Notice>);

impl NoticeLog {
    pub fn push(&mut self, level: Level, text: impl Into<String>) {
        if self.0.len() == NOTICE_LOG_CAP {
            self.0.pop_front();
        }
        self.0.push_back(Notice {
            level,
            // One line: an error chain may carry newlines.
            text: text.into().replace('\n', " "),
        });
    }

    pub fn latest(&self) -> Option<&Notice> {
        self.0.back()
    }

    pub fn newest_first(&self) -> impl Iterator<Item = &Notice> {
        self.0.iter().rev()
    }
}

/// Stops the long task of a TaskMeter.
pub type Cancel = Rc<dyn Fn(&mut TasApp, &mut Window, &mut Context<TasApp>)>;

/// The one progress-and-cancel pattern for long tasks.
pub struct TaskMeter {
    /// Names the task, so that its end removes the right meter.
    pub id: &'static str,
    pub label: String,
    /// 0..1; `None` when the task cannot tell.
    pub progress: Option<f32>,
    /// `None` when the task cannot be stopped.
    pub cancel: Option<Cancel>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncState {
    #[default]
    Off,
    /// Set up, not run since the Space opened.
    Ready,
    Syncing,
    UpToDate,
    /// The passphrase is missing.
    Locked,
    Error,
    Conflicts(usize),
}

impl SyncState {
    pub fn label(self) -> String {
        match self {
            Self::Off => "Sync off".into(),
            Self::Ready => "Not synced yet".into(),
            Self::Syncing => "Syncing…".into(),
            Self::UpToDate => "Up to date".into(),
            Self::Locked => "Sync locked".into(),
            Self::Error => "Sync error".into(),
            Self::Conflicts(1) => "1 conflict".into(),
            Self::Conflicts(n) => format!("{n} conflicts"),
        }
    }
}

/// Files done of the estimated total, 0..1.
pub fn index_progress(done: usize, total: usize) -> Option<f32> {
    (total > 0).then(|| (done as f32 / total as f32).min(1.))
}

/// What Esc stops: the first task the user started. Indexing runs by itself and goes on.
pub fn escape_cancel(meters: &[TaskMeter]) -> Option<Cancel> {
    meters
        .iter()
        .filter(|m| m.id != "index")
        .find_map(|m| m.cancel.clone())
}

/// The IndexState text. While it is not Ready, results are partial.
pub fn index_label(state: &IndexState) -> String {
    match state {
        IndexState::Building {
            done_files,
            total_files_estimate,
        } => match index_progress(*done_files, *total_files_estimate) {
            Some(p) => format!("Building {:.0}%", p * 100.),
            None => "Building".into(),
        },
        IndexState::Ready { files, lines } => format!(
            "Index ready ({} files · {} lines)",
            thousands(*files),
            thousands(*lines)
        ),
        IndexState::Stale { .. } => "Index stale".into(),
        IndexState::Paused => "Index paused".into(),
        IndexState::Error(_) => "Index error".into(),
        IndexState::Off => "Index off".into(),
    }
}

/// "512 B", "3.2 KB", "100.0 GB".
pub fn size_label(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.;
    let mut unit = 0;
    while size >= 1024. && unit < UNITS.len() - 1 {
        size /= 1024.;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

fn level_color(level: Level, cx: &Context<TasApp>) -> Hsla {
    match level {
        Level::Info => cx.theme().muted_foreground,
        Level::Warning => cx.theme().warning,
        Level::Error => cx.theme().danger,
    }
}

fn dot(color: Hsla) -> impl IntoElement {
    div().size(px(6.)).rounded_full().bg(color)
}

fn chip(
    id: &'static str,
    label: impl Into<gpui::SharedString>,
    cx: &Context<TasApp>,
) -> AnyElement {
    div()
        .id(id)
        .flex_none()
        .px_1p5()
        .rounded_sm()
        .bg(cx.theme().secondary)
        .text_color(cx.theme().foreground)
        .child(label.into())
        .into_any_element()
}

fn mode_chip(mode: ModeChip, live_ok: bool, cx: &mut Context<TasApp>) -> AnyElement {
    let label = match mode {
        ModeChip::Text => "Text",
        ModeChip::Bytes => "Bytes",
        ModeChip::Live => "Live",
    };
    let chip = div().id("mode-chip-box").child(match mode {
        // Amber: typing overwrites.
        ModeChip::Bytes => div()
            .px_1p5()
            .rounded_sm()
            .bg(cx.theme().primary)
            .text_color(cx.theme().primary_foreground)
            .child(label)
            .into_any_element(),
        _ => chip("mode-chip", label, cx),
    });
    chip.when(live_ok, |this| {
        this.cursor_pointer()
            .on_click(cx.listener(|this, _, window, cx| this.toggle_live(window, cx)))
    })
    .into_any_element()
}

pub fn render(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let entry = app.active_entry();
    let bytes = app.bytes_status(cx).or_else(|| app.big_status(cx));
    let position = entry.filter(|_| bytes.is_none()).map(|e| {
        let (line, column) = e.page.caret(cx);
        let size = size_label(e.page.len(cx) as u64);
        (line, column, size, e.kind.language.clone())
    });
    let mode = entry.map(|e| (e.mode, e.kind.doc_format.is_some()));
    let encoding = entry.map(|e| e.encoding);
    let locked = app.lock_chip();
    let notice = app.notices.latest().cloned();
    let muted = cx.theme().muted_foreground;
    let faint = theme::faint(cx);

    let left = h_flex()
        .flex_1()
        .min_w_0()
        .gap_3()
        .children(mode.map(|(mode, live_ok)| mode_chip(mode, live_ok, cx)))
        .children(locked.map(|label| {
            div()
                .flex_none()
                .text_color(cx.theme().warning)
                .child(label)
        }))
        .children(bytes.map(|parts| {
            h_flex()
                .flex_none()
                .gap_3()
                .children(parts.into_iter().map(|p| div().child(p)))
        }))
        .children(position.map(|(line, column, size, language)| {
            h_flex()
                .flex_none()
                .gap_3()
                .child(language)
                .child(format!("Ln {}, Col {}", line + 1, column + 1))
                .children(encoding.map(|e| {
                    div()
                        .when(e.ending == LineEnding::Mixed, |this| {
                            this.text_color(cx.theme().warning)
                        })
                        .child(e.label())
                }))
                .child(size)
        }))
        .children(notice.map(|n| {
            div()
                .id("notice")
                .flex_1()
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .text_color(level_color(n.level, cx))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.log_open = !this.log_open;
                    cx.notify();
                }))
                .child(n.text)
        }));

    let big_meters = app.big_meters(cx);
    let meters = app.meters.iter().chain(&big_meters).map(|meter| {
        let cancel = meter.cancel.clone();
        h_flex()
            .gap_1p5()
            .child(meter.label.clone())
            .child(
                div()
                    .w(px(80.))
                    .h(px(3.))
                    .rounded_full()
                    .bg(cx.theme().secondary)
                    .child(
                        // Indeterminate: a short fixed bar.
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(cx.theme().primary)
                            .w(relative(meter.progress.unwrap_or(0.3).clamp(0., 1.))),
                    ),
            )
            .children(cancel.map(|cancel| {
                div()
                    .id(meter.id)
                    .cursor_pointer()
                    .child("×")
                    .on_click(cx.listener(move |this, _, window, cx| cancel(this, window, cx)))
            }))
    });

    let sync_color = match app.sync_state {
        SyncState::Off | SyncState::Ready => faint,
        SyncState::Syncing | SyncState::Locked | SyncState::Conflicts(_) => cx.theme().warning,
        SyncState::UpToDate => cx.theme().success,
        SyncState::Error => cx.theme().danger,
    };
    let index_color = match app.index_state {
        IndexState::Off => faint,
        IndexState::Ready { .. } => cx.theme().success,
        IndexState::Error(_) => cx.theme().danger,
        _ => cx.theme().warning,
    };
    let right = h_flex()
        .flex_none()
        .gap_3()
        .children(meters.collect::<Vec<_>>())
        .when(app.ws.is_some(), |this| {
            this.child(
                h_flex()
                    .id("sync-state")
                    .gap_1p5()
                    .cursor_pointer()
                    .child(dot(sync_color))
                    .child(app.sync_state.label())
                    .on_click(
                        cx.listener(|this, _, window, cx| sync_ui::sync_now(this, window, cx)),
                    ),
            )
            .child(
                h_flex()
                    .id("index-state")
                    .gap_1p5()
                    .child(dot(index_color))
                    .child(index_label(&app.index_state))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.index_menu = !this.index_menu;
                        cx.notify();
                    })),
            )
        });

    h_flex()
        .h(px(theme::STATUS_BAR_HEIGHT))
        .flex_none()
        .px_3()
        .gap_3()
        .border_t_1()
        .border_color(cx.theme().status_bar_border)
        .bg(cx.theme().status_bar)
        .text_size(px(12.))
        .text_color(muted)
        .child(left)
        .child(right)
        .into_any_element()
}

/// The entries of the index menu: what makes sense in this state.
fn index_menu_entries(state: &IndexState) -> &'static [&'static str] {
    match state {
        IndexState::Building { .. } => &["Pause", "Rebuild"],
        IndexState::Paused => &["Resume", "Rebuild"],
        _ => &["Rebuild"],
    }
}

/// Pause, Resume and Rebuild, above the IndexState; a click outside closes it.
pub fn render_index_menu(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let hover = cx.theme().list_hover;
    let error = match &app.index_state {
        IndexState::Error(error) => Some(error.clone()),
        _ => None,
    };
    let entries: Vec<_> = index_menu_entries(&app.index_state)
        .iter()
        .map(|&label| {
            div()
                .id(label)
                .px_3()
                .py_1()
                .cursor_pointer()
                .hover(|s| s.bg(hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.index_menu = false;
                    match label {
                        "Pause" => this.pause_indexing(true, window, cx),
                        "Resume" => this.pause_indexing(false, window, cx),
                        _ => this.reindex(window, cx),
                    }
                    cx.notify();
                }))
                .child(label)
        })
        .collect();
    div()
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.index_menu = false;
                cx.notify();
            }),
        )
        .child(
            v_flex()
                .absolute()
                .right(px(8.))
                .bottom(px(theme::STATUS_BAR_HEIGHT + 4.))
                .w(px(180.))
                .py_1()
                .bg(cx.theme().popover)
                .border_1()
                .border_color(cx.theme().border)
                .rounded_md()
                .shadow_lg()
                .text_size(px(12.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(error.map(|e| div().px_3().py_1().text_color(cx.theme().danger).child(e)))
                .children(entries),
        )
        .into_any_element()
}

/// The NoticeLog list above the StatusBar; a click outside closes it.
pub fn render_log(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let rows: Vec<_> = app
        .notices
        .newest_first()
        .map(|n| {
            div()
                .px_3()
                .py_1()
                .text_color(level_color(n.level, cx))
                .child(n.text.clone())
        })
        .collect();
    div()
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.log_open = false;
                cx.notify();
            }),
        )
        .child(
            v_flex()
                .id("notice-log")
                .absolute()
                .left(px(8.))
                .bottom(px(theme::STATUS_BAR_HEIGHT + 4.))
                .w(px(520.))
                .max_h(px(320.))
                .overflow_y_scroll()
                .py_1()
                .bg(cx.theme().popover)
                .border_1()
                .border_color(cx.theme().border)
                .rounded_md()
                .shadow_lg()
                .text_size(px(12.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(rows),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_log_is_capped_and_one_line() {
        let mut log = NoticeLog::default();
        for i in 0..NOTICE_LOG_CAP + 5 {
            log.push(Level::Info, format!("{i}"));
        }
        assert_eq!(log.newest_first().count(), NOTICE_LOG_CAP);
        assert_eq!(log.newest_first().last().unwrap().text, "5");
        log.push(Level::Error, "a\nb");
        assert_eq!(log.latest().unwrap().text, "a b");
    }

    #[test]
    fn escape_leaves_indexing_alone() {
        let meter = |id, stops: bool| TaskMeter {
            id,
            label: String::new(),
            progress: None,
            cancel: stops.then(|| {
                Rc::new(|_: &mut TasApp, _: &mut Window, _: &mut Context<TasApp>| {}) as Cancel
            }),
        };
        assert!(escape_cancel(&[meter("index", true)]).is_none());
        assert!(escape_cancel(&[meter("index", true), meter("search", true)]).is_some());
        assert!(escape_cancel(&[meter("save", false)]).is_none());
    }

    #[test]
    fn sizes_and_states() {
        assert_eq!(size_label(512), "512 B");
        assert_eq!(size_label(3 * 1024 + 205), "3.2 KB");
        assert_eq!(size_label(100 << 30), "100.0 GB");
        assert_eq!(SyncState::Conflicts(2).label(), "2 conflicts");
        let building = IndexState::Building {
            done_files: 42,
            total_files_estimate: 100,
        };
        assert_eq!(index_label(&building), "Building 42%");
        assert_eq!(index_progress(5, 0), None);
        let ready = IndexState::Ready {
            files: 1234,
            lines: 56789,
        };
        assert_eq!(
            index_label(&ready),
            "Index ready (1,234 files · 56,789 lines)"
        );
        assert_eq!(index_menu_entries(&ready), ["Rebuild"]);
        assert_eq!(index_menu_entries(&building), ["Pause", "Rebuild"]);
        assert_eq!(
            index_menu_entries(&IndexState::Paused),
            ["Resume", "Rebuild"]
        );
    }
}
