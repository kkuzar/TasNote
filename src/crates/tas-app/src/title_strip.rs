//! The TitleStrip: SpaceChip, Path of the current document, Stack counter and the toggles of
//! the Shelf and Details drawers.

use crate::app::TasApp;
use crate::{ToggleDetails, ToggleShelf, stack, theme};
use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, Styled as _, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Selectable as _, Sizable as _, TitleBar, h_flex};

/// The parts of a Path, each with the path up to it: `a/b.md` → `("a", "a")`, `("b.md", "a/b.md")`.
pub fn segments(path: &str) -> Vec<(&str, &str)> {
    let mut start = 0;
    path.split('/')
        .map(|name| {
            let end = start + name.len();
            start = end + 1;
            (name, &path[..end])
        })
        .collect()
}

fn space_chip(app: &TasApp, cx: &mut Context<TasApp>) -> Option<AnyElement> {
    let (name, kind) = app.space_chip()?;
    Some(
        h_flex()
            .flex_none()
            .gap_1p5()
            .px_2()
            .py_0p5()
            .rounded_md()
            .bg(cx.theme().secondary)
            .child(name)
            .child(div().text_color(theme::faint(cx)).child(kind.label()))
            .into_any_element(),
    )
}

fn path(app: &TasApp, cx: &mut Context<TasApp>) -> Option<AnyElement> {
    let entry = app.active_entry()?;
    let parts = segments(&entry.path);
    let last = parts.len().saturating_sub(1);
    let faint = theme::faint(cx);
    let buttons: Vec<_> = parts
        .into_iter()
        .enumerate()
        .map(|(ix, (name, upto))| {
            let upto = upto.to_owned();
            h_flex()
                .flex_none()
                .when(ix > 0, |this| {
                    this.child(div().text_color(faint).child("/"))
                })
                .child(
                    Button::new(("path", ix))
                        .ghost()
                        .xsmall()
                        .label(name.to_owned())
                        .when(ix < last, |this| {
                            this.text_color(cx.theme().muted_foreground)
                        })
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.reveal(&upto, window, cx)),
                        ),
                )
        })
        .collect();
    let dirty = entry.dirty;
    Some(
        h_flex()
            .min_w_0()
            .overflow_hidden()
            .children(buttons)
            .when(dirty, |this| {
                // The unsaved dot.
                this.child(
                    div()
                        .flex_none()
                        .ml_1()
                        .size(px(7.))
                        .rounded_full()
                        .bg(cx.theme().primary),
                )
            })
            .into_any_element(),
    )
}

fn stack_counter(app: &TasApp, cx: &mut Context<TasApp>) -> Option<AnyElement> {
    let active = app.active?;
    let len = app.entries.len();
    let arrow = |id: &'static str, label: &'static str, on: bool| {
        Button::new(id)
            .ghost()
            .xsmall()
            .label(label)
            .when(!on, |this| this.opacity(0.4))
    };
    Some(
        h_flex()
            .flex_none()
            .gap_0p5()
            .child(arrow("stack-newer", "‹", active + 1 < len).on_click(
                cx.listener(move |this, _, window, cx| this.activate(active + 1, window, cx)),
            ))
            .child(stack::counter(active, len))
            .child(arrow("stack-older", "›", active > 0).on_click(cx.listener(
                move |this, _, window, cx| this.activate(active.saturating_sub(1), window, cx),
            )))
            .into_any_element(),
    )
}

pub fn render(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let toggle = |id: &'static str, label: &'static str, open: bool| {
        Button::new(id).ghost().xsmall().label(label).selected(open)
    };
    let left = h_flex()
        .flex_1()
        .min_w_0()
        .gap_3()
        .children(space_chip(app, cx))
        .children(path(app, cx));
    let right = h_flex()
        .flex_none()
        .gap_3()
        .children(stack_counter(app, cx))
        .child(toggle("shelf-toggle", "Shelf", app.shelf.open).on_click(
            cx.listener(|this, _, window, cx| this.on_toggle_shelf(&ToggleShelf, window, cx)),
        ))
        .child(
            toggle("details-toggle", "Details", app.details.open).on_click(cx.listener(
                |this, _, window, cx| this.on_toggle_details(&ToggleDetails, window, cx),
            )),
        );
    TitleBar::new()
        .h(px(theme::TITLE_STRIP_HEIGHT))
        .bg(cx.theme().title_bar)
        .child(
            h_flex()
                .size_full()
                .pr_3()
                .gap_3()
                .text_size(px(12.))
                .child(left)
                .child(right),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_segments() {
        assert_eq!(segments("a.md"), [("a.md", "a.md")]);
        assert_eq!(
            segments("x/é/c.rs"),
            [("x", "x"), ("é", "x/é"), ("c.rs", "x/é/c.rs")]
        );
    }
}
