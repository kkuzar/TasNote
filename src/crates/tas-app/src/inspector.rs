//! The Inspector: the Details view that decodes the bytes at the caret of the ByteView.

use crate::app::TasApp;
use crate::byte_view::format_offset;
use crate::editor::PageContent;
use crate::shelf::hint;
use crate::theme;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

/// Bytes of the UTF-8 row at most.
const TEXT_BYTES: usize = 64;

/// The first `N` bytes in little-endian order.
fn take<const N: usize>(bytes: &[u8], big_endian: bool) -> Option<[u8; N]> {
    let mut out: [u8; N] = bytes.get(..N)?.try_into().ok()?;
    if big_endian {
        out.reverse();
    }
    Some(out)
}

/// Seconds since 1970 as "2026-12-23 10:00:00 UTC".
pub fn unix_time(seconds: u32) -> String {
    let (days, rest) = (i64::from(seconds / 86400), seconds % 86400);
    // The civil-from-days algorithm (Howard Hinnant), for dates after 1970.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

/// The UTF-8 text at the start of `bytes`, up to the first bad byte; control characters as "·".
fn utf8(bytes: &[u8]) -> Option<String> {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => std::str::from_utf8(&bytes[..err.valid_up_to()]).ok()?,
    };
    (!text.is_empty()).then(|| {
        text.chars()
            .map(|c| if c.is_control() { '·' } else { c })
            .collect()
    })
}

/// Name and value of every row. `bytes` start at the caret (or the selection); `selected` is the
/// length of the selection, which limits the text when it is more than one byte.
pub fn decode(bytes: &[u8], selected: usize, big_endian: bool) -> Vec<(&'static str, String)> {
    macro_rules! int {
        ($t:ty) => {
            take(bytes, big_endian).map(|b| <$t>::from_le_bytes(b).to_string())
        };
    }
    macro_rules! float {
        ($t:ty) => {
            take(bytes, big_endian).map(|b| {
                let v = <$t>::from_le_bytes(b);
                // Exponent form for the very large and very small.
                if v == 0. || (1e-6..1e15).contains(&f64::from(v).abs()) {
                    v.to_string()
                } else {
                    format!("{v:e}")
                }
            })
        };
    }
    let text_len = if selected > 1 { selected } else { TEXT_BYTES };
    let text = utf8(&bytes[..bytes.len().min(text_len).min(TEXT_BYTES)]);
    let rows = [
        ("u8", int!(u8)),
        ("i8", int!(i8)),
        ("u16", int!(u16)),
        ("i16", int!(i16)),
        ("u32", int!(u32)),
        ("i32", int!(i32)),
        ("u64", int!(u64)),
        ("i64", int!(i64)),
        ("f32", float!(f32)),
        ("f64", float!(f64)),
        ("UTF-8", text),
        (
            "Unix time",
            take(bytes, big_endian).map(|b| unix_time(u32::from_le_bytes(b))),
        ),
        (
            "Binary",
            bytes
                .first()
                .map(|b| format!("{:04b}_{:04b}", b >> 4, b & 0xF)),
        ),
    ];
    rows.into_iter()
        .map(|(name, value)| (name, value.unwrap_or_else(|| "—".into())))
        .collect()
}

pub fn render(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let Some(PageContent::Bytes(view)) = app.active_entry().map(|e| &e.page) else {
        return hint("The Inspector is for the Byte view (⇧⌘B)", cx);
    };
    if view.read(cx).stale {
        return hint("The file changed on disk: reload it first", cx);
    }
    let (rows, title, big_endian) = {
        let view = view.read(cx);
        let buf = view.buffer();
        let selection = view.caret.selection(buf.len());
        let bytes = buf.read(selection.start..selection.start + TEXT_BYTES as u64);
        let selected = (selection.end - selection.start) as usize;
        let mut title = format!("At {}", format_offset(selection.start, 8));
        if selected > 1 {
            title.push_str(&format!(" · {selected} bytes"));
        }
        (
            decode(&bytes, selected, view.big_endian),
            title,
            view.big_endian,
        )
    };
    let view = view.clone();
    let selected = cx.theme().list_active;
    let muted = cx.theme().muted_foreground;
    let order = |label: &'static str, value: bool| {
        let view = view.clone();
        div()
            .id(label)
            .px_2()
            .rounded_sm()
            .cursor_pointer()
            .when(value == big_endian, |this| this.bg(selected))
            .when(value != big_endian, |this| this.text_color(muted))
            .on_click(move |_, _, cx| {
                view.update(cx, |view, cx| {
                    view.big_endian = value;
                    cx.notify();
                });
            })
            .child(label)
    };
    let faint = theme::faint(cx);
    let mono = cx.theme().mono_font_family.clone();
    v_flex()
        .id("inspector")
        .size_full()
        .overflow_y_scroll()
        .py_1()
        .text_size(px(12.))
        .child(
            h_flex()
                .px_3()
                .py_1()
                .gap_1()
                .child(div().flex_1().text_color(muted).child(title))
                .child(order("LE", false))
                .child(order("BE", true)),
        )
        .children(rows.into_iter().map(|(name, value)| {
            h_flex()
                .px_3()
                .py_0p5()
                .gap_2()
                .items_start()
                .child(div().w(px(64.)).flex_none().text_color(faint).child(name))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(mono.clone())
                        .child(value),
                )
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(rows: &[(&str, String)], name: &str) -> String {
        rows.iter().find(|r| r.0 == name).unwrap().1.clone()
    }

    #[test]
    fn integers_in_both_byte_orders() {
        let bytes = [0xFE, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80];
        let le = decode(&bytes, 1, false);
        assert_eq!(value(&le, "u8"), "254");
        assert_eq!(value(&le, "i8"), "-2");
        assert_eq!(value(&le, "u16"), "65534");
        assert_eq!(value(&le, "i16"), "-2");
        assert_eq!(value(&le, "u32"), "65534");
        assert_eq!(value(&le, "u64"), "9223372036854841342");
        assert_eq!(value(&le, "i64"), "-9223372036854710274");
        assert_eq!(value(&le, "Binary"), "1111_1110");
        let be = decode(&bytes, 1, true);
        assert_eq!(value(&be, "u16"), "65279");
        assert_eq!(value(&be, "i32"), "-16842752");
        assert_eq!(value(&be, "u64"), "18374405004694913152");
    }

    #[test]
    fn floats_text_and_short_input() {
        let le = decode(&1.5f32.to_le_bytes(), 1, false);
        assert_eq!(value(&le, "f32"), "1.5");
        assert_eq!(value(&le, "f64"), "—");
        let be = decode(&(-2.25f64).to_be_bytes(), 1, true);
        assert_eq!(value(&be, "f64"), "-2.25");
        assert_eq!(value(&decode(&[0xFF; 4], 1, false), "f32"), "NaN");
        assert_eq!(value(&decode("né\n".as_bytes(), 1, false), "UTF-8"), "né·");
        assert_eq!(value(&decode(b"abcdef", 3, false), "UTF-8"), "abc");
        assert_eq!(value(&decode(b"ok\xFF", 1, false), "UTF-8"), "ok");
        assert_eq!(value(&decode(&[0xFF], 1, false), "UTF-8"), "—");
        let empty = decode(&[], 0, false);
        assert!(empty.iter().all(|r| r.1 == "—"));
    }

    #[test]
    fn unix_seconds_to_dates() {
        assert_eq!(unix_time(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(unix_time(951_782_400), "2000-02-29 00:00:00 UTC");
        assert_eq!(unix_time(1_700_000_000), "2023-11-14 22:13:20 UTC");
        assert_eq!(unix_time(u32::MAX), "2106-02-07 06:28:15 UTC");
    }
}
