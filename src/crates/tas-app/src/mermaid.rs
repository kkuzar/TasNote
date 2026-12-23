//! Mermaid diagrams: mermaid.js renders SVG in a hidden WKWebView; GPUI draws the SVG.
//!
//! The web view is created on the first diagram, never at start-up. Each SVG is cached in
//! memory and in `~/Library/Caches/TasNote/mermaid/<blake3(version, theme, source)>.svg`, so a
//! diagram seen before needs no web view. Labels are SVG text (`htmlLabels: false`): GPUI's SVG
//! renderer cannot draw `foreignObject`.
#![allow(unsafe_code)]

use crate::preview::code_block;
use futures::channel::oneshot;
use gpui::{
    AnyElement, App, AsyncApp, Global, Image, ImageFormat, IntoElement, ObjectFit,
    ParentElement as _, Styled as _, StyledImage as _, Window, div, img, px,
};
use gpui_component::{Theme, v_flex};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// The bundled mermaid.js (platform/macos/Resources/mermaid.min.js).
const MERMAID_VERSION: &str = "11.17.2";

#[derive(Clone)]
enum Diagram {
    Pending,
    /// The SVG and its size in pixels.
    Ready(Arc<Image>, (f32, f32)),
    Failed(String),
}

#[derive(Default)]
struct Diagrams(HashMap<String, Diagram>);

impl Global for Diagrams {}

/// The element for a mermaid block; starts a render when the diagram is not known yet.
pub fn render(source: &str, dark: bool, theme: &Theme, _: &mut Window, cx: &mut App) -> AnyElement {
    let mermaid_theme = if dark { "dark" } else { "default" };
    let key = cache_key(source, mermaid_theme);
    let known = cx.default_global::<Diagrams>().0.get(&key).cloned();
    match known {
        Some(Diagram::Ready(image, (width, height))) => img(image)
            .w(px(width))
            .h(px(height))
            .max_w_full()
            .flex_none()
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        Some(Diagram::Pending) => note("Rendering diagram…", theme),
        Some(Diagram::Failed(error)) => v_flex()
            .gap_1()
            .child(code_block(source, theme))
            .child(
                div()
                    .text_xs()
                    .text_color(theme.danger)
                    .child(format!("Mermaid: {error}")),
            )
            .into_any_element(),
        None => {
            cx.global_mut::<Diagrams>()
                .0
                .insert(key.clone(), Diagram::Pending);
            let source = source.to_owned();
            cx.spawn(async move |cx| {
                let result = load(&key, source, mermaid_theme, cx).await;
                cx.update(|cx| {
                    let diagram = match result {
                        Ok(svg) => {
                            let size = svg_size(&svg).unwrap_or((640., 360.));
                            Diagram::Ready(Arc::new(Image::from_bytes(ImageFormat::Svg, svg)), size)
                        }
                        Err(error) => Diagram::Failed(error),
                    };
                    cx.global_mut::<Diagrams>().0.insert(key, diagram);
                    cx.refresh_windows();
                });
            })
            .detach();
            note("Rendering diagram…", theme)
        }
    }
}

fn note(text: &'static str, theme: &Theme) -> AnyElement {
    div()
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(text)
        .into_any_element()
}

/// `width` and `height` of the root `<svg>` element (set by [`script_body`]).
pub fn svg_size(svg: &[u8]) -> Option<(f32, f32)> {
    let text = std::str::from_utf8(svg).ok()?;
    let start = text.find("<svg")?;
    let tag = &text[start..start + text[start..].find('>')?];
    let attr = |name: &str| -> Option<f32> {
        let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
        tag[at..at + tag[at..].find('"')?].parse().ok()
    };
    Some((attr("width")?, attr("height")?))
}

pub fn cache_key(source: &str, theme: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in [MERMAID_VERSION, theme, source] {
        hasher.update(part.as_bytes());
        hasher.update(&[0]);
    }
    hasher.finalize().to_hex().to_string()
}

fn cache_file(key: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(format!("Library/Caches/TasNote/mermaid/{key}.svg")))
}

/// The SVG bytes from the disk cache, else from mermaid.js (then written to the cache).
async fn load(
    key: &str,
    source: String,
    theme: &'static str,
    cx: &mut AsyncApp,
) -> Result<Vec<u8>, String> {
    let file = cache_file(key);
    let cached = {
        let file = file.clone();
        cx.background_executor()
            .spawn(async move { file.and_then(|f| std::fs::read(f).ok()) })
            .await
    };
    if let Some(svg) = cached {
        return Ok(svg);
    }
    let svg = render_svg(&source, theme, cx).await?.into_bytes();
    if let Some(file) = file {
        let bytes = svg.clone();
        cx.background_executor()
            .spawn(async move {
                if let Some(dir) = file.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(file, bytes)
            })
            .detach();
    }
    Ok(svg)
}

/// The JavaScript function body run with `callAsyncJavaScript`. It never throws: the reply is
/// `SVG:<svg>`, `ERR:<message>` or `WAIT` while mermaid.js is not loaded yet.
pub fn script_body(source: &str, theme: &str) -> String {
    let source = serde_json::to_string(source).unwrap_or_default();
    let theme = serde_json::to_string(theme).unwrap_or_default();
    format!(
        r#"try {{
  if (typeof mermaid === 'undefined') return 'WAIT';
  mermaid.initialize({{startOnLoad: false, htmlLabels: false, flowchart: {{htmlLabels: false}}, securityLevel: 'strict', theme: {theme}}});
  const id = 'm' + Math.random().toString(36).slice(2);
  const {{svg}} = await mermaid.render(id, {source});
  const root = new DOMParser().parseFromString(svg, 'image/svg+xml').documentElement;
  const box = root.viewBox.baseVal;
  if (box && box.width > 0) {{
    root.setAttribute('width', Math.ceil(box.width));
    root.setAttribute('height', Math.ceil(box.height));
  }}
  root.removeAttribute('style');
  return 'SVG:' + new XMLSerializer().serializeToString(root);
}} catch (e) {{
  document.querySelectorAll('[id^="dm"]').forEach(n => n.remove());
  return 'ERR:' + ((e && e.message) || String(e));
}}"#
    )
}

/// Parses the reply of [`script_body`]: `Ok(Some(svg))`, `Ok(None)` for "not ready", or the error.
pub fn parse_reply(reply: &str) -> Result<Option<String>, String> {
    if let Some(svg) = reply.strip_prefix("SVG:") {
        Ok(Some(svg.to_owned()))
    } else if reply == "WAIT" {
        Ok(None)
    } else {
        Err(reply
            .strip_prefix("ERR:")
            .unwrap_or(reply)
            .trim()
            .to_owned())
    }
}

#[cfg(target_os = "macos")]
async fn render_svg(source: &str, theme: &str, cx: &mut AsyncApp) -> Result<String, String> {
    let script = if webview::exists() {
        None
    } else {
        Some(
            cx.background_executor()
                .spawn(async { std::fs::read_to_string(webview::script_path()) })
                .await
                .map_err(|e| format!("mermaid.min.js not found: {e}"))?,
        )
    };
    let body = script_body(source, theme);
    for _ in 0..100 {
        let reply = cx.update(|_| webview::call(script.as_deref(), &body))?;
        let reply = reply
            .await
            .map_err(|_| "the web view stopped".to_owned())??;
        if let Some(svg) = parse_reply(&reply)? {
            return Ok(svg);
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    Err("mermaid.js did not load".to_owned())
}

#[cfg(not(target_os = "macos"))]
async fn render_svg(_: &str, _: &str, _: &mut AsyncApp) -> Result<String, String> {
    Err("diagram preview unavailable on this platform".to_owned())
}

#[cfg(target_os = "macos")]
mod webview {
    use super::oneshot;
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, MainThreadOnly as _};
    use objc2_foundation::{NSError, NSPoint, NSRect, NSSize, NSString};
    use objc2_web_kit::{
        WKContentWorld, WKUserScript, WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration,
    };
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    type Reply = Result<String, String>;

    thread_local! {
        static VIEW: RefCell<Option<Retained<WKWebView>>> = const { RefCell::new(None) };
    }

    pub fn exists() -> bool {
        VIEW.with_borrow(Option::is_some)
    }

    /// `TasNote.app/Contents/Resources/mermaid.min.js`, or the repo copy in development.
    pub fn script_path() -> PathBuf {
        let bundled = std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.parent()?.join("Resources/mermaid.min.js")));
        bundled.filter(|p| p.is_file()).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../platform/macos/Resources/mermaid.min.js")
        })
    }

    /// Runs `body` with `callAsyncJavaScript`; creates the web view with `script` first if needed.
    pub fn call(script: Option<&str>, body: &str) -> Result<oneshot::Receiver<Reply>, String> {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        VIEW.with_borrow_mut(|slot| {
            if slot.is_none() {
                *slot = Some(create(mtm, script.ok_or("mermaid.js is not loaded")?));
            }
            let view = slot.as_ref().ok_or("no web view")?;
            let (tx, rx) = oneshot::channel();
            let tx = Cell::new(Some(tx));
            let handler = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
                // SAFETY: WebKit passes a valid (or nil) object and error for the call's duration.
                let reply = unsafe { reply(result, error) };
                if let Some(tx) = tx.take() {
                    let _ = tx.send(reply);
                }
            });
            // SAFETY: called on the main thread with a live web view; the block is copied by WebKit.
            unsafe {
                view.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(body),
                    None,
                    None,
                    &WKContentWorld::pageWorld(mtm),
                    Some(&handler),
                );
            }
            Ok(rx)
        })
    }

    fn create(mtm: MainThreadMarker, script: &str) -> Retained<WKWebView> {
        // SAFETY: plain WebKit object construction on the main thread.
        unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            let user_script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm),
                &NSString::from_str(script),
                WKUserScriptInjectionTime::AtDocumentEnd,
                true,
            );
            config.userContentController().addUserScript(&user_script);
            let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(1200., 900.));
            let view =
                WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config);
            view.loadHTMLString_baseURL(
                &NSString::from_str("<!DOCTYPE html><html><body></body></html>"),
                None,
            );
            view
        }
    }

    /// # Safety
    /// `result` and `error` must be nil or valid objects.
    unsafe fn reply(result: *mut AnyObject, error: *mut NSError) -> Reply {
        // SAFETY: guaranteed by the caller.
        let (result, error) = unsafe { (result.as_ref(), error.as_ref()) };
        if let Some(error) = error {
            return Err(error.localizedDescription().to_string());
        }
        result
            .and_then(|r| r.downcast_ref::<NSString>())
            .map(NSString::to_string)
            .ok_or_else(|| "mermaid returned no text".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_depends_on_theme_and_source() {
        let a = cache_key("graph TD; A-->B", "dark");
        assert_eq!(a, cache_key("graph TD; A-->B", "dark"));
        assert_ne!(a, cache_key("graph TD; A-->B", "default"));
        assert_ne!(a, cache_key("graph TD; A-->C", "dark"));
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn script_embeds_source_as_json() {
        let body = script_body("graph TD\n  A[\"x\"]-->B", "dark");
        assert!(body.contains(r#""graph TD\n  A[\"x\"]-->B""#));
        assert!(body.contains(r#"theme: "dark""#));
        assert!(body.contains("htmlLabels: false"));
    }

    #[test]
    fn svg_root_size() {
        let svg = br#"<?xml?><svg xmlns="x" id="m1" width="762" class="flowchart" height="164.5"><g width="1"/></svg>"#;
        assert_eq!(svg_size(svg), Some((762., 164.5)));
        assert_eq!(svg_size(b"<svg viewBox='0 0 1 1'></svg>"), None);
    }

    #[test]
    fn replies() {
        assert_eq!(parse_reply("SVG:<svg/>"), Ok(Some("<svg/>".to_owned())));
        assert_eq!(parse_reply("WAIT"), Ok(None));
        assert_eq!(
            parse_reply("ERR: Parse error"),
            Err("Parse error".to_owned())
        );
    }
}
