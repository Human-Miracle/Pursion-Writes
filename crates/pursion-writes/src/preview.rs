//! HTML preview (⌘R): the document rendered by `pursion_style::to_html`
//! inside a `WKWebView` that covers the editor in the same window.
//!
//! * The page uses `resources/preview.css` (same family, 64-character
//!   measure, light/dark via `prefers-color-scheme`) and embeds the bundled
//!   fonts as `data:` URIs, because the web content process cannot see
//!   fonts registered for this process only.
//! * Images resolve relative to the document: the base URL is the
//!   document's folder.
//! * JavaScript from the page is disabled (`allowsContentJavaScript`) and a
//!   `script-src 'none'` policy backs that up. The app itself still runs
//!   small scripts (`evaluateJavaScript`) to move the scroll position.
//! * Link clicks never navigate inside the preview: they open in the
//!   default browser (same-page `#anchors` scroll normally).
//! * The scroll position is carried over as a fraction of the scrollable
//!   height when switching in either direction.
//!
//! The web view is a subview of the editor's scroll view rather than a
//! replacement content view, so it also works when the window hosts the
//! editor inside other chrome (e.g. a sidebar).

use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBitmapImageFileType, NSBitmapImageRep, NSImage, NSScrollView,
    NSTextView, NSWorkspace,
};
use objc2_foundation::{
    NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSString, NSURL,
};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKNavigationType, WKWebView, WKWebViewConfiguration,
};

use crate::delegate::{with_app, AppDelegate};
use crate::theme::Theme;

/// The preview stylesheet.
const CSS: &str = include_str!("../resources/preview.css");
/// Env var (`1`) that opens the preview at launch (snapshots, self-tests).
const ENV_VAR: &str = "PURSION_PREVIEW";

// ----- Pure parts ------------------------------------------------------------

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let sextet = |shift: u32| char::from(BASE64[((n >> shift) & 63) as usize]);
        out.push(sextet(18));
        out.push(sextet(12));
        out.push(if chunk.len() > 1 { sextet(6) } else { '=' });
        out.push(if chunk.len() > 2 { sextet(0) } else { '=' });
    }
    out
}

/// CSS family name, weight and style for a bundled font file such as
/// `iAWriterQuattroS-BoldItalic.ttf`; `None` for other files.
pub fn font_face_for(file_name: &str) -> Option<(&'static str, u16, &'static str)> {
    let stem = file_name.rsplit_once('.')?.0;
    let (family, style) = stem.split_once('-')?;
    let family = match family {
        "iAWriterQuattroS" => "iA Writer Quattro S",
        "iAWriterDuoS" => "iA Writer Duo S",
        "iAWriterMonoS" => "iA Writer Mono S",
        _ => return None,
    };
    let weight = if style.contains("Bold") { 700 } else { 400 };
    let slant = if style.contains("Italic") {
        "italic"
    } else {
        "normal"
    };
    Some((family, weight, slant))
}

/// The complete page: `fragment` (from `to_html`) inside the stylesheet,
/// `font_faces` (`@font-face` rules) and a no-script policy; `size` is the
/// body font size in points.
pub fn page(fragment: &str, font_faces: &str, size: f64) -> String {
    format!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <style>\n{font_faces}\n:root {{ --size: {size}px; }}\n{CSS}\n</style>\n\
         </head><body><main>\n{fragment}</main></body></html>\n"
    )
}

/// What to do with a clicked link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkAction {
    /// Scroll inside the preview (a `#fragment` of the same page).
    Stay,
    /// Hand to the default browser / application.
    OpenExternally,
}

/// `url` is the clicked link's absolute URL, `base` the page's base URL.
pub fn link_action(url: &str, base: &str) -> LinkAction {
    let Some((before, _)) = url.split_once('#') else {
        return LinkAction::OpenExternally;
    };
    if before.is_empty() || before == base || before == "about:blank" {
        LinkAction::Stay
    } else {
        LinkAction::OpenExternally
    }
}

// ----- Local images ------------------------------------------------------------

/// Largest local image that is embedded into the page.
const MAX_EMBED_BYTES: u64 = 25 * 1024 * 1024;

/// MIME type for an image file name, by extension.
fn image_mime(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/x-icon",
        "heic" => "image/heic",
        "avif" => "image/avif",
        _ => return None,
    })
}

/// Decodes `%XX` escapes (invalid ones are kept as they are).
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = |b: u8| char::from(b).to_digit(16);
            if let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).and_then(|&b| hex(b)),
                bytes.get(i + 2).and_then(|&b| hex(b)),
            ) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The file an `<img src>` value points to, or `None` for remote, `data:`
/// and other non-file sources.
fn local_image_path(src: &str, base: &Path) -> Option<PathBuf> {
    let src = src.replace("&amp;", "&");
    let src = src.strip_prefix("file://").unwrap_or(&src);
    if src.is_empty() || src.starts_with('#') || src.starts_with("//") {
        return None;
    }
    // A scheme such as `https:` or `data:` (letters before the first colon).
    if let Some((scheme, _)) = src.split_once(':') {
        if scheme.len() > 1 && scheme.chars().all(|c| c.is_ascii_alphabetic()) {
            return None;
        }
    }
    let path = PathBuf::from(percent_decode(src.split(['?', '#']).next().unwrap_or(src)));
    Some(if path.is_absolute() {
        path
    } else {
        base.join(path)
    })
}

/// Replaces every local `<img src="...">` by an inline `data:` URI.
///
/// The web content process cannot read files through a `loadHTMLString`
/// page, and a read-access grant would open whole folders to the page, so
/// images that exist next to the document (or at an absolute path) are
/// embedded instead. Remote images and unreadable files stay untouched.
pub fn embed_local_images(html: &str, base: &Path) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(tag_start) = rest.find("<img ") {
        let (before, tag_and_after) = rest.split_at(tag_start);
        out.push_str(before);
        let tag_end = tag_and_after
            .find('>')
            .map_or(tag_and_after.len(), |i| i + 1);
        let (tag, after) = tag_and_after.split_at(tag_end);
        out.push_str(&embed_in_tag(tag, base));
        rest = after;
    }
    out.push_str(rest);
    out
}

fn embed_in_tag(tag: &str, base: &Path) -> String {
    const KEY: &str = " src=\"";
    let Some(start) = tag.find(KEY).map(|i| i + KEY.len()) else {
        return tag.to_owned();
    };
    let Some(len) = tag[start..].find('"') else {
        return tag.to_owned();
    };
    let src = &tag[start..start + len];
    let data_uri = local_image_path(src, base).and_then(|path| {
        let mime = image_mime(&path.to_string_lossy())?;
        if std::fs::metadata(&path).ok()?.len() > MAX_EMBED_BYTES {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        Some(format!("data:{mime};base64,{}", base64(&bytes)))
    });
    match data_uri {
        Some(uri) => format!("{}{uri}{}", &tag[..start], &tag[start + len..]),
        None => tag.to_owned(),
    }
}

/// Scroll position as a fraction of the scrollable distance, 0..=1.
pub fn scroll_fraction(offset: f64, content: f64, visible: f64) -> f64 {
    let range = content - visible;
    if range <= 0.0 {
        0.0
    } else {
        (offset / range).clamp(0.0, 1.0)
    }
}

/// Inverse of [`scroll_fraction`].
pub fn scroll_offset(fraction: f64, content: f64, visible: f64) -> f64 {
    (fraction.clamp(0.0, 1.0) * (content - visible).max(0.0)).round()
}

thread_local! {
    /// `@font-face` rules for the bundled fonts (read and encoded once).
    static FONT_FACES: OnceCell<String> = const { OnceCell::new() };
}

fn font_faces() -> String {
    FONT_FACES.with(|cell| cell.get_or_init(read_font_faces).clone())
}

fn read_font_faces() -> String {
    let Some(dir) = crate::fonts::font_dirs().into_iter().find(|d| d.is_dir()) else {
        return String::new();
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    let mut css = String::new();
    for path in files {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let Some((family, weight, slant)) = name.as_deref().and_then(font_face_for) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        css.push_str(&format!(
            "@font-face {{ font-family: \"{family}\"; font-weight: {weight}; \
             font-style: {slant}; src: url(data:font/ttf;base64,{}) format(\"truetype\"); }}\n",
            base64(&bytes)
        ));
    }
    css
}

// ----- Navigation delegate ---------------------------------------------------

#[derive(Default)]
struct NavIvars {
    /// Base URL string of the loaded page, to recognise same-page anchors.
    base: RefCell<String>,
}

define_class!(
    // SAFETY:
    // - NSObject has no subclassing requirements.
    // - `PreviewNav` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionPreviewNav"]
    #[ivars = NavIvars]
    struct PreviewNav;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for PreviewNav {}

    // SAFETY: signatures match `WKNavigationDelegate`.
    unsafe impl WKNavigationDelegate for PreviewNav {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(
            &self,
            _web_view: &WKWebView,
            action: &WKNavigationAction,
            handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // SAFETY: plain getters on the action WebKit passed in.
            let (kind, url) = unsafe {
                (
                    action.navigationType(),
                    action.request().URL().and_then(|u| u.absoluteString()),
                )
            };
            let policy = match (kind == WKNavigationType::LinkActivated, url) {
                (true, Some(url)) => {
                    let url = url.to_string();
                    let base = self.ivars().base.borrow().clone();
                    match link_action(&url, &base) {
                        LinkAction::Stay => WKNavigationActionPolicy::Allow,
                        LinkAction::OpenExternally => {
                            if let Some(target) = NSURL::URLWithString(&NSString::from_str(&url)) {
                                NSWorkspace::sharedWorkspace().openURL(&target);
                            }
                            WKNavigationActionPolicy::Cancel
                        }
                    }
                }
                // The initial `loadHTMLString` and anything not clicked.
                _ => WKNavigationActionPolicy::Allow,
            };
            handler.call((policy,));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            with_app(|app| {
                if let Some(preview) = app.preview() {
                    preview.did_load(app);
                }
            });
        }
    }
);

impl PreviewNav {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(NavIvars::default());
        // SAFETY: `-[NSObject init]` takes no arguments and returns `self`.
        unsafe { msg_send![super(this), init] }
    }
}

// ----- The preview -------------------------------------------------------------

pub struct Preview {
    web_view: Retained<WKWebView>,
    /// The web view holds its navigation delegate weakly.
    nav: Retained<PreviewNav>,
    host: Retained<NSScrollView>,
    visible: Cell<bool>,
    /// Editor scroll position (0..=1) to apply once the page has loaded.
    pending_fraction: Cell<f64>,
    /// The Markdown last rendered, and whether its page finished loading
    /// (self-checks).
    source: RefCell<String>,
    loaded: Cell<bool>,
}

impl Preview {
    /// Creates the (hidden) web view inside `host`, the editor's scroll
    /// view, covering it. Create it before other overlays so they stay on top.
    pub fn new(mtm: MainThreadMarker, host: &NSScrollView, theme: &Theme) -> Self {
        // SAFETY: configuration and web view are used on the main thread
        // only, as WebKit requires.
        let web_view = unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            config
                .defaultWebpagePreferences()
                .setAllowsContentJavaScript(false);
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), host.bounds(), &config)
        };
        let nav = PreviewNav::new(mtm);
        // SAFETY: `nav` implements the delegate protocol and outlives the
        // web view (both are owned by `Preview`).
        unsafe {
            web_view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*nav)));
            web_view.setUnderPageBackgroundColor(Some(&theme.background));
        }
        web_view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        web_view.setHidden(true);
        host.addSubview(&web_view);
        Self {
            web_view,
            nav,
            host: host.retain(),
            visible: Cell::new(false),
            pending_fraction: Cell::new(0.0),
            source: RefCell::new(String::new()),
            loaded: Cell::new(false),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible.get()
    }

    /// The Markdown on the page and whether the page has loaded
    /// (self-checks).
    pub fn rendered(&self) -> (String, bool) {
        (self.source.borrow().clone(), self.loaded.get())
    }

    /// ⌘R.
    pub fn toggle(&self, app: &AppDelegate) {
        if self.visible.get() {
            self.hide(app);
        } else {
            self.show(app);
        }
    }

    /// Renders the document and (once loaded) covers the editor with it.
    pub fn show(&self, app: &AppDelegate) {
        crate::dictation::preview_will_show();
        let Some(editor) = app.editor() else { return };
        self.visible.set(true);
        self.pending_fraction
            .set(editor_fraction(&editor.text_view, &self.host));
        let text = editor.text_view.string().to_string();
        self.loaded.set(false);
        self.source.replace(text.clone());
        // Images and links resolve relative to the document's folder.
        let folder = app
            .document_path()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let mut fragment = pursion_style::to_html(&text);
        if let Some(folder) = &folder {
            fragment = embed_local_images(&fragment, folder);
        }
        let html = page(&fragment, &font_faces(), editor.layout().font_size);
        let base_url = folder.map(|dir| {
            NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&dir.to_string_lossy()), true)
        });
        *self.nav.ivars().base.borrow_mut() = base_url
            .as_ref()
            .and_then(|u| u.absoluteString())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "about:blank".to_owned());
        // SAFETY: plain call on the main thread; the returned navigation is
        // not needed (completion arrives through the delegate).
        unsafe {
            self.web_view
                .loadHTMLString_baseURL(&NSString::from_str(&html), base_url.as_deref());
        }
    }

    /// The page finished loading: reveal it, focus it, restore the scroll.
    fn did_load(&self, app: &AppDelegate) {
        if !self.visible.get() {
            return;
        }
        self.loaded.set(true);
        self.web_view.setHidden(false);
        if let Some(window) = app.window() {
            window.makeFirstResponder(Some(&self.web_view));
        }
        let script = format!(
            "window.scrollTo(0, {:.6} * Math.max(0, document.documentElement.scrollHeight - window.innerHeight));",
            self.pending_fraction.get()
        );
        // SAFETY: fire-and-forget script run by the app (page scripts stay off).
        unsafe {
            self.web_view
                .evaluateJavaScript_completionHandler(&NSString::from_str(&script), None);
        }
    }

    /// Back to the editor, scrolled to where the preview was.
    pub fn hide(&self, app: &AppDelegate) {
        if !self.visible.replace(false) {
            return;
        }
        let script = "window.scrollY / Math.max(1, document.documentElement.scrollHeight - window.innerHeight)";
        let block = RcBlock::new(move |value: *mut AnyObject, _error: *mut NSError| {
            // SAFETY: WebKit passes a valid object or null; read it as an
            // NSNumber only when it is one.
            let fraction = unsafe { value.as_ref() }
                .and_then(|v| v.downcast_ref::<NSNumber>())
                .map(NSNumber::doubleValue);
            if let Some(fraction) = fraction {
                with_app(|app| {
                    if let (Some(editor), Some(preview)) = (app.editor(), app.preview()) {
                        scroll_editor(&editor.text_view, &preview.host, fraction);
                    }
                });
            }
        });
        // SAFETY: the block only calls back through `with_app`.
        unsafe {
            self.web_view
                .evaluateJavaScript_completionHandler(&NSString::from_str(script), Some(&block));
        }
        self.web_view.setHidden(true);
        if let (Some(window), Some(editor)) = (app.window(), app.editor()) {
            window.makeFirstResponder(Some(&editor.text_view));
        }
    }

    /// Back to the editor without carrying the preview's scroll position
    /// over (the caller is about to show a specific place, e.g. a search
    /// match).
    pub fn dismiss(&self, app: &AppDelegate) {
        if !self.visible.replace(false) {
            return;
        }
        self.web_view.setHidden(true);
        if let (Some(window), Some(editor)) = (app.window(), app.editor()) {
            window.makeFirstResponder(Some(&editor.text_view));
        }
    }

    /// Writes a PNG of the web view (a normal view snapshot cannot capture
    /// web content).
    pub fn snapshot(&self, path: PathBuf) {
        let block = RcBlock::new(move |image: *mut NSImage, _error: *mut NSError| {
            // SAFETY: WebKit passes a valid image or null.
            let png = unsafe { image.as_ref() }
                .and_then(|image| image.TIFFRepresentation())
                .and_then(|tiff| NSBitmapImageRep::imageRepWithData(&tiff))
                .and_then(|rep| {
                    // SAFETY: an empty properties dictionary is valid for PNG.
                    unsafe {
                        rep.representationUsingType_properties(
                            NSBitmapImageFileType::PNG,
                            &NSDictionary::new(),
                        )
                    }
                });
            let written = png.is_some_and(|data| {
                data.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true)
            });
            eprintln!(
                "snapshot: preview {} {}",
                if written { "wrote" } else { "failed to write" },
                path.display()
            );
        });
        // SAFETY: the block captures only a `PathBuf`.
        unsafe {
            self.web_view
                .takeSnapshotWithConfiguration_completionHandler(None, &block);
        }
    }
}

/// Opens the preview at launch when `PURSION_PREVIEW=1` (after the
/// document is loaded).
pub fn show_from_env(app: &AppDelegate) {
    if std::env::var(ENV_VAR).is_ok_and(|v| v == "1") {
        if let Some(preview) = app.preview() {
            preview.show(app);
        }
    }
}

/// The editor's scroll position as a fraction of its scrollable height.
pub fn editor_fraction(text_view: &NSTextView, host: &NSScrollView) -> f64 {
    let clip = host.contentView();
    scroll_fraction(
        clip.bounds().origin.y,
        text_view.frame().size.height,
        clip.bounds().size.height,
    )
}

/// Scrolls the editor to `fraction` of its scrollable height.
pub fn scroll_editor(text_view: &NSTextView, host: &NSScrollView, fraction: f64) {
    let clip = host.contentView();
    let y = scroll_offset(
        fraction,
        text_view.frame().size.height,
        clip.bounds().size.height,
    );
    clip.scrollToPoint(NSPoint::new(0.0, y));
    host.reflectScrolledClipView(&clip);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn font_faces_map_weight_and_style() {
        assert_eq!(
            font_face_for("iAWriterQuattroS-Regular.ttf"),
            Some(("iA Writer Quattro S", 400, "normal"))
        );
        assert_eq!(
            font_face_for("iAWriterQuattroS-BoldItalic.ttf"),
            Some(("iA Writer Quattro S", 700, "italic"))
        );
        assert_eq!(
            font_face_for("iAWriterMonoS-Italic.ttf"),
            Some(("iA Writer Mono S", 400, "italic"))
        );
        assert_eq!(font_face_for("OFL.txt"), None);
        assert_eq!(font_face_for("Other-Regular.ttf"), None);
    }

    #[test]
    fn page_embeds_fragment_style_and_size_without_scripts() {
        let html = page("<h1>Hi</h1>\n", "/*faces*/", 19.0);
        assert!(html.contains("<main>\n<h1>Hi</h1>"));
        assert!(html.contains("--size: 19px"));
        assert!(html.contains("/*faces*/"));
        assert!(html.contains("prefers-color-scheme: dark"));
        assert!(html.contains("max-width: 64ch"));
        assert!(html.contains("script-src 'none'"));
        assert!(!html.contains("<script"));
    }

    #[test]
    fn links_open_externally_except_same_page_anchors() {
        let base = "file:///notes/";
        assert_eq!(
            link_action("https://example.com/a#b", base),
            LinkAction::OpenExternally
        );
        assert_eq!(
            link_action("mailto:a@b.c", base),
            LinkAction::OpenExternally
        );
        assert_eq!(
            link_action("file:///notes/other.md", base),
            LinkAction::OpenExternally
        );
        assert_eq!(link_action("file:///notes/#fn1", base), LinkAction::Stay);
        assert_eq!(link_action("about:blank#x", base), LinkAction::Stay);
        assert_eq!(link_action("#x", base), LinkAction::Stay);
        assert_eq!(
            link_action("file:///elsewhere/#x", base),
            LinkAction::OpenExternally
        );
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%20b%2Fc"), "a b/c");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
        assert_eq!(percent_decode("caf%C3%A9"), "café");
    }

    #[test]
    fn image_sources_resolve_against_the_document_folder() {
        let base = Path::new("/notes");
        assert_eq!(
            local_image_path("pics/a%20b.png", base),
            Some(PathBuf::from("/notes/pics/a b.png"))
        );
        assert_eq!(
            local_image_path("/abs/x.png?v=1", base),
            Some(PathBuf::from("/abs/x.png"))
        );
        assert_eq!(
            local_image_path("file:///abs/x.png", base),
            Some(PathBuf::from("/abs/x.png"))
        );
        assert_eq!(local_image_path("https://x.test/a.png", base), None);
        assert_eq!(local_image_path("data:image/png;base64,AA", base), None);
        assert_eq!(local_image_path("//cdn.test/a.png", base), None);
    }

    #[test]
    #[allow(clippy::unwrap_used)] // Test code.
    fn local_images_are_embedded_and_others_left_alone() {
        let dir = std::env::temp_dir().join(format!("pursion-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a b.png"), b"foobar").unwrap();
        let html = "<p><img src=\"a%20b.png\" alt=\"x\" /> <img src=\"missing.png\" /> \
                    <img src=\"https://x.test/r.png\" /> <img src=\"notes.txt\" /></p>";
        let out = embed_local_images(html, &dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(out.contains("<img src=\"data:image/png;base64,Zm9vYmFy\" alt=\"x\" />"));
        assert!(out.contains("<img src=\"missing.png\" />"));
        assert!(out.contains("<img src=\"https://x.test/r.png\" />"));
        assert!(out.contains("<img src=\"notes.txt\" />"));
        assert_eq!(embed_local_images("no images", &dir), "no images");
    }

    #[test]
    fn scroll_fraction_round_trips() {
        assert_eq!(scroll_fraction(0.0, 2000.0, 500.0), 0.0);
        assert_eq!(scroll_fraction(750.0, 2000.0, 500.0), 0.5);
        assert_eq!(scroll_fraction(5000.0, 2000.0, 500.0), 1.0);
        assert_eq!(scroll_fraction(10.0, 300.0, 500.0), 0.0);
        assert_eq!(scroll_offset(0.5, 2000.0, 500.0), 750.0);
        assert_eq!(scroll_offset(2.0, 2000.0, 500.0), 1500.0);
        assert_eq!(scroll_offset(0.5, 300.0, 500.0), 0.0);
    }
}
