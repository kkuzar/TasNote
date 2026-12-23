//! The "Stone" look (docs/design/ui.md): dark (default) and light, installed as
//! gpui-component themes, so every component picks the tokens up.

use gpui::{App, Hsla, rgb};
use gpui_component::{ActiveTheme as _, Theme, ThemeConfig};
use serde_json::{Value, json};
use std::rc::Rc;

pub const TITLE_STRIP_HEIGHT: f32 = 40.;
pub const STATUS_BAR_HEIGHT: f32 = 28.;
pub const SHELF_WIDTH: f32 = 264.;
pub const DETAILS_WIDTH: f32 = 288.;
pub const PAGE_LINE_HEIGHT: f32 = 22.;

/// The tokens of one Stone theme, in the order of the table in ui.md.
struct Stone {
    ground: &'static str,
    chrome: &'static str,
    drawer: &'static str,
    raised: &'static str,
    line: &'static str,
    selected: &'static str,
    text: &'static str,
    muted: &'static str,
    faint: u32,
    accent: &'static str,
    hit: &'static str,
    ok: &'static str,
    error: &'static str,
    keyword: &'static str,
    function: &'static str,
    kind: &'static str,
    string: &'static str,
    comment: &'static str,
}

const DARK: Stone = Stone {
    ground: "#161718",
    chrome: "#121314",
    drawer: "#131415",
    raised: "#1B1C1E",
    line: "#25272A",
    selected: "#24262A",
    text: "#E7E4DD",
    muted: "#A29E95",
    faint: 0x85817A,
    accent: "#E2A84B",
    hit: "#4A3A1C",
    ok: "#8FC08A",
    error: "#E89A8E",
    keyword: "#CDA2D9",
    function: "#8EC1E8",
    kind: "#E8C27A",
    string: "#9CCB91",
    comment: "#8A867E",
};

const LIGHT: Stone = Stone {
    ground: "#FAF8F3",
    chrome: "#EFECE5",
    drawer: "#F3F1EA",
    raised: "#FFFFFF",
    line: "#DEDAD0",
    selected: "#E7E3D9",
    text: "#23211E",
    muted: "#59554E",
    faint: 0x6F6B63,
    accent: "#94600F",
    hit: "#F6E2B4",
    ok: "#2F7D32",
    error: "#B23B2A",
    keyword: "#7B3FA0",
    function: "#1F6391",
    kind: "#855700",
    string: "#2F6B2A",
    comment: "#6F6B63",
};

fn config(t: &Stone, mode: &str, ui_font: Option<&str>, mono_font: Option<&str>) -> Value {
    let mut theme = json!({
        "name": format!("Stone {mode}"),
        "mode": mode,
        "mono_font.size": 13,
        "colors": {
            "background": t.ground,
            "foreground": t.text,
            "border": t.line,
            "input.border": t.line,
            "muted.background": t.raised,
            "muted.foreground": t.muted,
            "popover.background": t.raised,
            "popover.foreground": t.text,
            "accent.background": t.selected,
            "accent.foreground": t.text,
            "secondary.background": t.selected,
            "secondary.foreground": t.text,
            "primary.background": t.accent,
            "primary.foreground": t.ground,
            "caret": t.accent,
            "ring": t.accent,
            "link": t.accent,
            "selection.background": t.hit,
            "title_bar.background": t.chrome,
            "title_bar.border": t.line,
            "status_bar.background": t.chrome,
            "status_bar.border": t.line,
            "sidebar.background": t.drawer,
            "sidebar.foreground": t.text,
            "sidebar.border": t.line,
            "list.background": t.drawer,
            "list.active.background": t.selected,
            "list.hover.background": t.selected,
            "success.background": t.ok,
            "danger.background": t.error,
            "warning.background": t.accent,
        },
        "highlight": {
            "editor.background": t.ground,
            "editor.foreground": t.text,
            "editor.active_line.background": t.raised,
            "editor.line_number": format!("#{:06X}", t.faint),
            "editor.active_line_number": t.text,
            "syntax": {
                "keyword": { "color": t.keyword },
                "function": { "color": t.function },
                "type": { "color": t.kind },
                "constructor": { "color": t.kind },
                "string": { "color": t.string },
                "comment": { "color": t.comment, "font_style": "italic" },
                "comment.doc": { "color": t.comment, "font_style": "italic" },
                "title": { "color": t.accent, "font_weight": 600 },
                "link_text": { "color": t.accent },
                "emphasis": { "font_style": "italic" },
                "emphasis.strong": { "font_weight": 700 },
            }
        }
    });
    if let Some(font) = ui_font {
        theme["font.family"] = font.into();
    }
    if let Some(font) = mono_font {
        theme["mono_font.family"] = font.into();
    }
    theme
}

fn parse(value: Value) -> Option<Rc<ThemeConfig>> {
    serde_json::from_value(value).ok().map(Rc::new)
}

/// Makes Stone the dark and the light theme. Call once, before the first `Theme::change`.
pub fn install(cx: &mut App) {
    let fonts = cx.text_system().all_font_names();
    let installed = |name: &'static str| fonts.iter().any(|f| f == name).then_some(name);
    let (ui, mono) = (installed("Inter"), installed("JetBrains Mono"));
    let dark = parse(config(&DARK, "dark", ui, mono));
    let light = parse(config(&LIGHT, "light", ui, mono));
    let theme = Theme::global_mut(cx);
    if let (Some(dark), Some(light)) = (dark, light) {
        theme.dark_theme = dark;
        theme.light_theme = light;
    }
}

/// The `faint` token (line numbers, hints); gpui-component has no role for it.
pub fn faint(cx: &App) -> Hsla {
    let dark = cx.theme().is_dark();
    rgb(if dark { DARK.faint } else { LIGHT.faint }).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_themes_parse() {
        assert!(parse(config(&DARK, "dark", Some("Inter"), None)).is_some());
        assert!(parse(config(&LIGHT, "light", None, Some("JetBrains Mono"))).is_some());
    }
}
