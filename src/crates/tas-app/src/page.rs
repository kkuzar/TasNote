//! The Page: the PromptStrip, then the current document or the StartPage.

use crate::app::{Recent, TasApp};
use crate::editor::ModeChip;
use crate::{NewVault, OpenFile, OpenFolder, preview, theme};
use futures::channel::oneshot;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

/// One choice at the top of the Page, 1–3 buttons. It takes the place of a dialog.
pub struct PromptStrip {
    pub message: String,
    pub detail: String,
    pub buttons: &'static [&'static str],
    /// The document the question is about.
    pub path: Option<String>,
    /// No typing in `path` until it is answered.
    pub locks: bool,
    /// Gets the index of the chosen button. Dropped (cancelled) when another strip replaces it.
    pub answer: oneshot::Sender<usize>,
}

fn prompt_strip(prompt: &PromptStrip, cx: &mut Context<TasApp>) -> AnyElement {
    let buttons: Vec<_> = prompt
        .buttons
        .iter()
        .enumerate()
        .map(|(ix, &label)| {
            let button = Button::new(label)
                .small()
                .label(label)
                .on_click(cx.listener(move |this, _, window, cx| this.answer(ix, window, cx)));
            if ix == 0 {
                button.primary()
            } else {
                button.ghost()
            }
        })
        .collect();
    h_flex()
        .flex_none()
        .px_3()
        .py_2()
        .gap_3()
        .bg(cx.theme().popover)
        .border_b_1()
        .border_color(cx.theme().border)
        .text_size(px(13.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(prompt.message.clone())
                .when(!prompt.detail.is_empty(), |this| {
                    this.child(
                        div()
                            .text_size(px(12.))
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(prompt.detail.clone()),
                    )
                }),
        )
        .children(buttons)
        .into_any_element()
}

/// The StartPage: the Page when the Stack is empty.
fn start_page(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let faint = theme::faint(cx);
    let hover = cx.theme().list_hover;
    let button = |id: &'static str, label: &'static str| Button::new(id).label(label);
    let recent: Vec<_> = app
        .recent()
        .iter()
        .enumerate()
        .map(|(ix, recent): (usize, &Recent)| {
            let item = recent.clone();
            let name = recent.path.file_name().map_or_else(
                || recent.path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            h_flex()
                .id(("recent", ix))
                .w_full()
                .px_2()
                .py_1()
                .gap_3()
                .rounded_sm()
                .cursor_pointer()
                .hover(|s| s.bg(hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_recent(item.clone(), window, cx)
                }))
                .child(div().flex_none().child(name))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(faint)
                        .child(recent.path.display().to_string()),
                )
        })
        .collect();
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_4()
        .text_size(px(13.))
        .child(div().text_size(px(22.)).child("TasNote"))
        .child(div().text_color(muted).child(if app.opening {
            "Opening…"
        } else {
            "Notes and code in one place."
        }))
        .child(
            h_flex()
                .gap_2()
                .child(button("start-open-file", "Open File…").on_click(
                    cx.listener(|this, _, window, cx| this.on_open_file(&OpenFile, window, cx)),
                ))
                .child(
                    button("start-open-folder", "Open Folder…")
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_open_folder(&OpenFolder, window, cx)
                        })),
                )
                .child(button("start-new-vault", "New Vault…").on_click(
                    cx.listener(|this, _, window, cx| this.on_new_vault(&NewVault, window, cx)),
                )),
        )
        .when(!recent.is_empty(), |this| {
            this.child(
                v_flex()
                    .w(px(520.))
                    .gap_0p5()
                    .child(div().px_2().text_color(muted).child("Recent"))
                    .children(recent),
            )
        })
        .into_any_element()
}

pub fn render(app: &TasApp, window: &mut Window, cx: &mut Context<TasApp>) -> AnyElement {
    let content = match app.active_entry() {
        None => start_page(app, cx),
        Some(entry) => match entry.mode {
            ModeChip::Text | ModeChip::Bytes => entry.page.element(app.locked() || entry.read_only),
            ModeChip::Live => preview::render(app, window, cx),
        },
    };
    v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .children(app.prompt.as_ref().map(|p| prompt_strip(p, cx)))
        .child(div().flex_1().min_h_0().child(content))
        .into_any_element()
}
