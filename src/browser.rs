use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crepuscularity_gpui::prelude::*;
use crepuscularity_gpui::{
    actions, div, font, px, rgb, rgba, App, Bounds, ClipboardItem, Context, Div, FocusHandle,
    FontWeight, KeyBinding, KeyDownEvent, Point, Render, SharedString, Size, TitlebarOptions,
    Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowOptions,
};

use crate::components::Theme;
use crate::icons::{self, SfSymbol};
use crate::plugin;

actions!(
    alpenglow_browser,
    [
        BrowserNewTab,
        BrowserCloseTab,
        BrowserReload,
        BrowserFocusUrl,
        BrowserToggleCmdBar,
        BrowserGoBack,
        BrowserGoForward,
        BrowserZoomIn,
        BrowserZoomOut,
        BrowserResetZoom,
        BrowserToggleBookmark,
        BrowserCopyUrl,
        BrowserNextTab,
        BrowserPrevTab,
        BrowserSelectTab1,
        BrowserSelectTab2,
        BrowserSelectTab3,
        BrowserSelectTab4,
        BrowserSelectTab5,
        BrowserSelectTab6,
        BrowserSelectTab7,
        BrowserSelectTab8,
        BrowserSelectTab9,
        BrowserEscape,
    ]
);

pub fn bind_browser_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-t", BrowserNewTab, Some("alpenglow_browser")),
        KeyBinding::new("cmd-w", BrowserCloseTab, Some("alpenglow_browser")),
        KeyBinding::new("cmd-r", BrowserReload, Some("alpenglow_browser")),
        KeyBinding::new("cmd-l", BrowserFocusUrl, Some("alpenglow_browser")),
        KeyBinding::new("cmd-k", BrowserToggleCmdBar, Some("alpenglow_browser")),
        KeyBinding::new("cmd-space", BrowserToggleCmdBar, Some("alpenglow_browser")),
        KeyBinding::new("cmd-[", BrowserGoBack, Some("alpenglow_browser")),
        KeyBinding::new("cmd-left", BrowserGoBack, Some("alpenglow_browser")),
        KeyBinding::new("cmd-]", BrowserGoForward, Some("alpenglow_browser")),
        KeyBinding::new("cmd-right", BrowserGoForward, Some("alpenglow_browser")),
        KeyBinding::new("cmd-=", BrowserZoomIn, Some("alpenglow_browser")),
        KeyBinding::new("cmd-+", BrowserZoomIn, Some("alpenglow_browser")),
        KeyBinding::new("cmd--", BrowserZoomOut, Some("alpenglow_browser")),
        KeyBinding::new("cmd-0", BrowserResetZoom, Some("alpenglow_browser")),
        KeyBinding::new("cmd-d", BrowserToggleBookmark, Some("alpenglow_browser")),
        KeyBinding::new("cmd-shift-c", BrowserCopyUrl, Some("alpenglow_browser")),
        KeyBinding::new("ctrl-tab", BrowserNextTab, Some("alpenglow_browser")),
        KeyBinding::new("ctrl-shift-tab", BrowserPrevTab, Some("alpenglow_browser")),
        KeyBinding::new("cmd-1", BrowserSelectTab1, Some("alpenglow_browser")),
        KeyBinding::new("cmd-2", BrowserSelectTab2, Some("alpenglow_browser")),
        KeyBinding::new("cmd-3", BrowserSelectTab3, Some("alpenglow_browser")),
        KeyBinding::new("cmd-4", BrowserSelectTab4, Some("alpenglow_browser")),
        KeyBinding::new("cmd-5", BrowserSelectTab5, Some("alpenglow_browser")),
        KeyBinding::new("cmd-6", BrowserSelectTab6, Some("alpenglow_browser")),
        KeyBinding::new("cmd-7", BrowserSelectTab7, Some("alpenglow_browser")),
        KeyBinding::new("cmd-8", BrowserSelectTab8, Some("alpenglow_browser")),
        KeyBinding::new("cmd-9", BrowserSelectTab9, Some("alpenglow_browser")),
        KeyBinding::new("escape", BrowserEscape, Some("alpenglow_browser")),
    ]);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserEngineStatus {
    pub engine_name: String,
    pub installed: bool,
    pub package_manager: &'static str,
    pub install_command: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternalBrowserPage {
    pub url: String,
    pub title: String,
    pub summary_blocks: Vec<String>,
    pub links: Vec<(String, String)>,
    pub webapp_installed: bool,
    pub status_banner: Option<String>,
}

/// Detects the Linux package manager and whether a native WebKit/system browser engine is available.
pub fn detect_browser_engine() -> BrowserEngineStatus {
    let pkg_mgr = if PathBuf::from("/usr/bin/pacman").exists() {
        "pacman"
    } else if PathBuf::from("/usr/bin/apt-get").exists() {
        "apt"
    } else if PathBuf::from("/usr/bin/dnf").exists() {
        "dnf"
    } else if PathBuf::from("/sbin/apk").exists() {
        "apk"
    } else if PathBuf::from("/usr/bin/flatpak").exists() {
        "flatpak"
    } else {
        "system"
    };

    let install_command = match pkg_mgr {
        "pacman" => "pkexec pacman -S --noconfirm webkit2gtk-4.1 epiphany".to_string(),
        "apt" => "pkexec apt-get install -y libwebkit2gtk-4.1-0 epiphany-browser".to_string(),
        "dnf" => "pkexec dnf install -y webkit2gtk4.1 epiphany".to_string(),
        "apk" => "pkexec apk add webkit2gtk epiphany".to_string(),
        "flatpak" => "flatpak install -y flathub org.gnome.Epiphany".to_string(),
        _ => "xdg-settings get default-web-browser".to_string(),
    };

    let webkit_present = [
        "/usr/lib/libwebkit2gtk-4.1.so",
        "/usr/lib64/libwebkit2gtk-4.1.so",
        "/usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.1.so.0",
        "/System/Library/Frameworks/WebKit.framework",
    ]
    .iter()
    .any(|p| PathBuf::from(p).exists());

    let engine_name = if webkit_present {
        "WebKit Native".to_string()
    } else {
        "Built-in Reader".to_string()
    };

    BrowserEngineStatus {
        engine_name,
        installed: webkit_present,
        package_manager: pkg_mgr,
        install_command,
    }
}

pub fn slugify_domain(url: &str) -> String {
    let url = url.trim();
    let parsed = if url.contains("://") {
        url::Url::parse(url)
    } else {
        url::Url::parse(&format!("https://{url}"))
    };
    match parsed {
        Ok(parsed) if parsed.has_host() => webapp_slug(&parsed),
        _ => "webapp".to_string(),
    }
}

const WEBAPP_PREFIX: &str = "alpenglow-webapp-";
const WEBAPP_SUFFIX: &str = ".desktop";

fn webapp_slug(parsed: &url::Url) -> String {
    const MAX_SLUG_BYTES: usize = 255 - WEBAPP_PREFIX.len() - WEBAPP_SUFFIX.len();

    // Keep the existing dash for DNS label boundaries, escaping literal dashes
    // and the escape marker itself. Include the canonical port, not credentials.
    let host = &parsed[url::Position::BeforeHost..url::Position::AfterPort];
    let mut slug = String::with_capacity(host.len().min(MAX_SLUG_BYTES));
    for byte in host.bytes() {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' => slug.push(char::from(byte)),
            b'.' => slug.push('-'),
            _ => slug.push_str(&format!("_{byte:02x}")),
        }
        if slug.len() > MAX_SLUG_BYTES {
            // `_s` cannot start a hex escape. Hash the entire host and port,
            // including the part beyond the filesystem's filename limit.
            let digest = crepuscularity_core::Fingerprint::new(host, None, "render").content_hash;
            return format!("_sha256_{digest}");
        }
    }
    slug
}

pub fn webapp_desktop_path(url: &str) -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir);
    let slug = slugify_domain(url);
    base.join("applications")
        .join(format!("{WEBAPP_PREFIX}{slug}{WEBAPP_SUFFIX}"))
}

/// Installs the given URL as a native Freedesktop `.desktop` web application in `~/.local/share/applications/`.
pub fn install_web_app(title: &str, url: &str) -> io::Result<PathBuf> {
    let path = webapp_desktop_path(url);
    write_web_app(&path, title, url)?;
    Ok(path)
}

fn write_web_app(path: &Path, title: &str, url: &str) -> io::Result<()> {
    let parsed =
        url::Url::parse(url).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    // The URL parser can otherwise repair missing slashes or silently drop newlines.
    let has_authority = url.split_once("://").is_some_and(|(scheme, rest)| {
        scheme.eq_ignore_ascii_case(parsed.scheme()) && !rest.starts_with(['/', '\\'])
    });
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || !has_authority
        || url.chars().any(char::is_control)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an absolute HTTP(S) URL without control characters",
        ));
    }

    let slug = webapp_slug(&parsed);
    let title = title.replace(char::is_control, " ").replace('\\', r"\\");
    let clean_title = match title.trim() {
        "" => slug.as_str(),
        name => name,
    };
    let comment_url = parsed.as_str().replace('\\', r"\\");

    // Exec quoting and literal percent signs are decoded after desktop string escapes.
    let mut exec_url = String::with_capacity(parsed.as_str().len());
    for ch in parsed.as_str().chars() {
        match ch {
            '%' => exec_url.push('%'),
            '"' | '`' | '$' | '\\' => exec_url.push('\\'),
            _ => {}
        }
        exec_url.push(ch);
    }
    let exec_url = exec_url.replace('\\', r"\\");
    let desktop_entry = format!(
        "[Desktop Entry]\n\
         Version=1.0\n\
         Type=Application\n\
         Name={clean_title}\n\
         Comment=Web Application ({comment_url})\n\
         Exec=alpenglowed open \"{exec_url}\"\n\
         Icon=web-browser-symbolic\n\
         Terminal=false\n\
         Categories=Network;WebBrowser;\n\
         StartupWMClass={WEBAPP_PREFIX}{slug}\n"
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, desktop_entry)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserTabDisplay {
    pub title: String,
    pub url: String,
    pub is_active: bool,
    // Positions change when other tabs close. IDs are never reused within a window.
    id: usize,
    load_requested: bool,
}

impl BrowserTabDisplay {
    fn new(id: usize, url: String, is_active: bool) -> Self {
        Self {
            title: tab_title(&url),
            url,
            is_active,
            id,
            load_requested: true,
        }
    }

    fn take_load_request(&mut self) -> Option<&str> {
        std::mem::take(&mut self.load_requested).then_some(self.url.as_str())
    }
}

fn tab_title(url: &str) -> String {
    let parsed = url::Url::parse(url).ok();
    let host = parsed.as_ref().and_then(url::Url::host_str).unwrap_or(url);
    match host.strip_prefix("www.").unwrap_or(host) {
        "docs.rs" => "Docs.rs".to_string(),
        "github.com" => "GitHub".to_string(),
        "rust-lang.org" => "Rust".to_string(),
        other => other.to_string(),
    }
}

fn extract_page_links(url: &str, html: &str) -> Vec<(String, String)> {
    let mut links = Vec::new();
    // HTML tag names are ASCII; offsets must still index the original UTF-8.
    let lower = html.to_ascii_lowercase();
    let base_host = if let Some(slash_idx) = url.get(8..).and_then(|r| r.find('/')) {
        &url[..8 + slash_idx]
    } else {
        url
    };
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find("<a ") {
        let tag_start = cursor + rel;
        let Some(tag_end_rel) = lower[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + tag_end_rel;
        let attrs = &html[tag_start..tag_end];
        let Some(close_rel) = lower[tag_end..].find("</a>") else {
            break;
        };
        let text = strip_html_tags(&html[tag_end..tag_end + close_rel]);
        cursor = tag_end + close_rel + 4;

        if let Some(href_pos) = attrs.find("href=\"").or_else(|| attrs.find("href='")) {
            let quote = attrs.as_bytes()[href_pos + 5] as char;
            let rest = &attrs[href_pos + 6..];
            if let Some(end_quote) = rest.find(quote) {
                let href = &rest[..end_quote];
                let full_url = if href.starts_with("http://") || href.starts_with("https://") {
                    href.to_string()
                } else if href.starts_with('/') {
                    format!("{base_host}{href}")
                } else {
                    continue;
                };
                let clean_text = collapse_whitespace(&text);
                if clean_text.len() >= 3
                    && clean_text.len() <= 36
                    && !links.iter().any(|(t, _)| t == &clean_text)
                {
                    links.push((clean_text, full_url));
                    if links.len() >= 6 {
                        break;
                    }
                }
            }
        }
    }
    if links.is_empty() {
        default_quicklinks()
    } else {
        links
    }
}

/// Strips <script>...</script> and <style>...</style> blocks to prevent JS/CSS leaking into readable reader text.
fn strip_script_and_style(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0;
    while cursor < html.len() {
        let script_pos = lower[cursor..].find("<script");
        let style_pos = lower[cursor..].find("<style");
        let (tag, next_rel) = match (script_pos, style_pos) {
            (Some(s), Some(st)) => {
                if s < st {
                    ("script", s)
                } else {
                    ("style", st)
                }
            }
            (Some(s), None) => ("script", s),
            (None, Some(st)) => ("style", st),
            (None, None) => {
                out.push_str(&html[cursor..]);
                break;
            }
        };
        let tag_start = cursor + next_rel;
        out.push_str(&html[cursor..tag_start]);
        let close_tag = format!("</{tag}>");
        if let Some(close_rel) = lower[tag_start..].find(&close_tag) {
            cursor = tag_start + close_rel + close_tag.len();
        } else {
            break;
        }
    }
    out
}

/// Extracts readable text blocks and title from raw HTML.
pub fn parse_html_to_page(url: &str, html: &str) -> InternalBrowserPage {
    let cleaned_html = strip_script_and_style(html);
    let title = extract_tag_content(&cleaned_html, "title").unwrap_or_else(|| domain_title(url));
    let mut blocks = Vec::new();
    for tag in ["h1", "h2", "h3", "p", "li"] {
        for extracted in extract_all_tag_contents(&cleaned_html, tag) {
            let clean = collapse_whitespace(&extracted);
            if clean.len() >= 12
                && blocks.len() < 6
                && !blocks.contains(&clean)
                && !clean.contains("function(")
                && !clean.contains("var ")
                && !clean.contains("window.addEventListener")
            {
                blocks.push(clean);
            }
        }
    }
    if blocks.is_empty() {
        blocks = curated_blocks_for_url(url);
    }
    let links = extract_page_links(url, html);
    let webapp_installed = webapp_desktop_path(url).is_file();
    InternalBrowserPage {
        url: url.to_string(),
        title,
        summary_blocks: blocks,
        links,
        webapp_installed,
        status_banner: None,
    }
}

pub fn load_internal_page(url: &str) -> InternalBrowserPage {
    let normalized = if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!("https://{}", url.trim())
    };

    // Live fetch via curl with fast 3-second timeout
    if let Ok(out) = Command::new("curl")
        .args([
            "-sL",
            "--max-time",
            "3",
            "-A",
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36",
            &normalized,
        ])
        .output()
    {
        if out.status.success() && !out.stdout.is_empty() {
            let html = String::from_utf8_lossy(&out.stdout);
            let page = parse_html_to_page(&normalized, &html);
            if !page.summary_blocks.is_empty() {
                return page;
            }
        }
    }

    InternalBrowserPage {
        url: normalized.clone(),
        title: domain_title(&normalized),
        summary_blocks: curated_blocks_for_url(&normalized),
        links: default_quicklinks(),
        webapp_installed: webapp_desktop_path(&normalized).is_file(),
        status_banner: None,
    }
}

fn domain_title(url: &str) -> String {
    let stripped = url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.");
    let host = stripped.split('/').next().unwrap_or(url);
    match host {
        "github.com" => "GitHub · Software Development & Repositories".to_string(),
        "docs.rs" => "Docs.rs · Rust Crate Documentation".to_string(),
        "crates.io" => "crates.io · Rust Package Registry".to_string(),
        "wiki.archlinux.org" => "ArchWiki · Linux Documentation".to_string(),
        "duckduckgo.com" => "DuckDuckGo · Private Web Search".to_string(),
        "en.wikipedia.org" => "Wikipedia · The Free Encyclopedia".to_string(),
        _ => host.to_string(),
    }
}

fn curated_blocks_for_url(url: &str) -> Vec<String> {
    if url.contains("github.com") {
        vec![
            "Explore repositories, pull requests, issues, and releases directly from the internal browser.".to_string(),
            "Tip: Type !gh <query> in the search bar to jump straight to matching repositories.".to_string(),
            "Click 'Pin App' above to pin this site as a native Linux desktop launcher entry.".to_string(),
        ]
    } else if url.contains("docs.rs") || url.contains("crates.io") {
        vec![
            "Search Rust standard library and crate API documentation with instant keyboard navigation.".to_string(),
            "Tip: Use !rs <crate> or !crates <name> from the main bar to open crate docs directly.".to_string(),
        ]
    } else if url.contains("archlinux.org") {
        vec![
            "Wayland compositor, DRM/KMS seat configuration, XDG desktop portal, and package guides.".to_string(),
            "Install WebKit2GTK or pin ArchWiki as a standalone desktop web app with one click.".to_string(),
        ]
    } else {
        vec![
            format!("Viewing {url} in the built-in reader view."),
            "Use 'Pin App' to create a native ~/.local/share/applications/*.desktop shortcut, or 'Open' to launch in default browser.".to_string(),
        ]
    }
}

fn default_quicklinks() -> Vec<(String, String)> {
    vec![
        ("GitHub".to_string(), "https://github.com".to_string()),
        ("Rust Docs".to_string(), "https://docs.rs".to_string()),
        (
            "Arch Wiki".to_string(),
            "https://wiki.archlinux.org".to_string(),
        ),
        (
            "DuckDuckGo".to_string(),
            "https://duckduckgo.com".to_string(),
        ),
    ]
}

fn extract_tag_content(html: &str, tag: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let start_tag = lower.find(&open_pat)?;
    let gt = lower[start_tag..].find('>')? + start_tag + 1;
    let end_tag = lower[gt..].find(&close_pat)? + gt;
    Some(strip_html_tags(&html[gt..end_tag]))
}

fn extract_all_tag_contents(html: &str, tag: &str) -> Vec<String> {
    let mut results = Vec::new();
    let lower = html.to_ascii_lowercase();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find(&open_pat) {
        let start_tag = cursor + rel;
        let Some(gt_rel) = lower[start_tag..].find('>') else {
            break;
        };
        let gt = start_tag + gt_rel + 1;
        let Some(end_rel) = lower[gt..].find(&close_pat) else {
            break;
        };
        let end_tag = gt + end_rel;
        let text = strip_html_tags(&html[gt..end_tag]);
        if !text.is_empty() {
            results.push(text);
        }
        cursor = end_tag + close_pat.len();
        if results.len() >= 8 {
            break;
        }
    }
    results
}

fn strip_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .trim()
        .to_string()
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(target_os = "macos")]
mod macos_webview {
    use std::ffi::{c_char, c_void, CStr, CString};

    use crepuscularity_gpui::{
        canvas, px, AsyncApp, Bounds, Context, IntoElement, Pixels, Styled, WeakEntity, Window,
    };
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, NSObject};
    use objc2::{
        class, define_class, msg_send, sel, DefinedClass, Encode, Encoding, MainThreadMarker,
        MainThreadOnly,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::StandaloneBrowserWindow;

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct CGPoint {
        pub x: f64,
        pub y: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct CGSize {
        pub width: f64,
        pub height: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct CGRect {
        pub origin: CGPoint,
        pub size: CGSize,
    }

    // SAFETY: NSRect is CGRect on both 64-bit macOS targets. objc2 selects
    // objc_msgSend_stret for this return type on Intel and objc_msgSend on ARM.
    unsafe impl Encode for CGRect {
        const ENCODING: Encoding = Encoding::Struct(
            "CGRect",
            &[
                Encoding::Struct("CGPoint", &[Encoding::Double, Encoding::Double]),
                Encoding::Struct("CGSize", &[Encoding::Double, Encoding::Double]),
            ],
        );
    }

    #[link(name = "WebKit", kind = "framework")]
    unsafe extern "C" {}

    struct Observation {
        app: AsyncApp,
        owner: WeakEntity<StandaloneBrowserWindow>,
        tab_id: usize,
        keys: [Retained<AnyObject>; 3],
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements. WebKit invokes
        // these observations on the same main thread that installs them.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = Observation]
        struct AlpenglowPageObserver;

        impl AlpenglowPageObserver {
            #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
            fn page_changed(
                &self,
                _key: Option<&AnyObject>,
                _object: Option<&AnyObject>,
                _change: Option<&AnyObject>,
                _context: *mut c_void,
            ) {
                // KVO may fire synchronously inside loadRequest:. Defer the GPUI
                // update, then sample the *current* page, not an earlier event.
                let observation = self.ivars();
                let owner = observation.owner.clone();
                let id = observation.tab_id;
                observation.app.spawn(async move |cx| {
                    let _ = owner.update(cx, |browser, cx| {
                        let Some((url, title)) = browser.webviews.get(&id)
                            .and_then(NativeWebView::completed_page) else {
                            return;
                        };
                        if browser.complete_navigation(id, url, title) {
                            cx.notify();
                        }
                    });
                }).detach();
            }
        }
    );

    pub(super) fn ensure_regular_activation_policy() {
        if MainThreadMarker::new().is_none() {
            return;
        }
        // SAFETY: NSApplication is accessed on the main thread.
        unsafe {
            let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
            // NSApplicationActivationPolicyRegular = 0
            let _: bool = msg_send![&app, setActivationPolicy: 0isize];
        }
    }

    fn host_view(window: &Window, _main: MainThreadMarker) -> Option<Retained<AnyObject>> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(host) = handle.as_raw() else {
            return None;
        };
        // SAFETY: GPUI lends this window's NSView for the lifetime of the
        // handle. Retain it before the handle expires, only on the main thread.
        unsafe { Retained::retain(host.ns_view.cast().as_ptr()) }
    }

    pub(super) fn focus_host(window: &Window) {
        let Some(host) = MainThreadMarker::new().and_then(|main| host_view(window, main)) else {
            return;
        };
        // SAFETY: the retained GPUI NSView belongs to this NSWindow. WebKit
        // may still be its first responder after a click in the page.
        unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![&host, window];
            if let Some(window) = window {
                let _: bool = msg_send![&window, makeFirstResponder: &*host];
            }
        }
    }

    fn ns_string(text: &CStr) -> Retained<AnyObject> {
        // SAFETY: callers pass nul-terminated UTF-8 literals or Rust strings.
        unsafe { msg_send![class!(NSString), stringWithUTF8String: text.as_ptr()] }
    }

    unsafe fn read_string(string: &AnyObject) -> Option<String> {
        // SAFETY: the caller supplies an NSString. Copy its borrowed UTF-8
        // storage before either the string or the autorelease pool goes away.
        let text: *const c_char = unsafe { msg_send![string, UTF8String] };
        if text.is_null() {
            return None;
        }
        Some(
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned(),
        )
    }

    pub(super) struct NativeWebView {
        main: MainThreadMarker,
        view: Retained<AnyObject>,
        observer: Option<Retained<AlpenglowPageObserver>>,
    }

    impl NativeWebView {
        fn frame(host: &AnyObject, viewport: Option<Bounds<Pixels>>) -> CGRect {
            // SAFETY: host is the actual NSView supplied by GPUI.
            let mut frame: CGRect = unsafe { msg_send![host, bounds] };
            let flipped: bool = unsafe { msg_send![host, isFlipped] };
            if let Some(bounds) = viewport {
                frame.origin.x += bounds.origin.x.to_f64();
                frame.origin.y += if flipped {
                    bounds.origin.y.to_f64()
                } else {
                    frame.size.height - bounds.bottom().to_f64()
                };
                frame.size.width = bounds.size.width.to_f64();
                frame.size.height = bounds.size.height.to_f64();
            } else {
                let top_bar_height = 38.0;
                if flipped {
                    frame.origin.y += top_bar_height;
                }
                frame.size.height = (frame.size.height - top_bar_height).max(0.0);
            }
            frame
        }

        pub(super) fn new(window: &Window, viewport: Option<Bounds<Pixels>>) -> Option<Self> {
            let main = MainThreadMarker::new()?;
            let host = host_view(window, main)?;
            let frame = Self::frame(&host, viewport);
            let class = AnyClass::get(c"WKWebView")?;
            // SAFETY: initWithFrame: creates a WKWebView with the default
            // configuration. Retained owns the +1 independently of addSubview:.
            unsafe {
                let allocated: Allocated<AnyObject> = msg_send![class, alloc];
                let view: Option<Retained<AnyObject>> = msg_send![allocated, initWithFrame: frame];
                let view = view?;
                let _: () = msg_send![&view, setAutoresizingMask: 18usize]; // width + height
                let _: () = msg_send![&view, setWantsLayer: true];
                let layer: Option<Retained<AnyObject>> = msg_send![&view, layer];
                if let Some(layer) = layer {
                    let _: () = msg_send![&layer, setMasksToBounds: true];
                }
                let _: () = msg_send![&host, addSubview: &*view];
                Some(Self {
                    main,
                    view,
                    observer: None,
                })
            }
        }

        pub(super) fn observe(&mut self, tab_id: usize, cx: &Context<StandaloneBrowserWindow>) {
            let allocated = AlpenglowPageObserver::alloc(self.main).set_ivars(Observation {
                app: cx.to_async(),
                owner: cx.weak_entity(),
                tab_id,
                keys: [c"loading", c"URL", c"title"].map(ns_string),
            });
            // SAFETY: all three WKWebView properties support KVO. We retain
            // the observer and remove each registration before releasing it.
            unsafe {
                let observer: Retained<AlpenglowPageObserver> = msg_send![super(allocated), init];
                for key in &observer.ivars().keys {
                    let _: () = msg_send![&self.view,
                        addObserver: &*observer,
                        forKeyPath: &**key,
                        options: 0usize,
                        context: std::ptr::null_mut::<c_void>()
                    ];
                }
                self.observer = Some(observer);
            }
        }

        pub(super) fn load(&self, url: &str) {
            let Ok(url) = CString::new(url) else {
                return;
            };
            let text = ns_string(&url);
            // SAFETY: build the NSURLRequest only from a non-nil NSURL and
            // hand it to this tab's retained WKWebView on the main thread.
            unsafe {
                let url: Option<Retained<AnyObject>> =
                    msg_send![class!(NSURL), URLWithString: &*text];
                let Some(url) = url else {
                    return;
                };
                let request: Retained<AnyObject> =
                    msg_send![class!(NSURLRequest), requestWithURL: &*url];
                let _: Option<Retained<AnyObject>> = msg_send![&self.view, loadRequest: &*request];
            }
        }

        fn completed_page(&self) -> Option<(String, Option<String>)> {
            // SAFETY: URL and title are nullable WKWebView properties. Read
            // the final URL and title together, never a provisional redirect.
            unsafe {
                let loading: bool = msg_send![&self.view, isLoading];
                if loading {
                    return None;
                }
                let url: Option<Retained<AnyObject>> = msg_send![&self.view, URL];
                let url = url?;
                let text: Option<Retained<AnyObject>> = msg_send![&url, absoluteString];
                let title: Option<Retained<AnyObject>> = msg_send![&self.view, title];
                Some((
                    read_string(text.as_deref()?)?,
                    title.as_deref().and_then(|s| read_string(s)),
                ))
            }
        }

        pub(super) fn set_hidden(&self, hidden: bool) {
            // SAFETY: this main-thread-only owner holds a live NSView subclass.
            let _: () = unsafe { msg_send![&self.view, setHidden: hidden] };
        }

        pub(super) fn go_back(&self) {
            // SAFETY: WKWebView returns a nullable WKNavigation.
            let _: Option<Retained<AnyObject>> = unsafe { msg_send![&self.view, goBack] };
        }

        pub(super) fn go_forward(&self) {
            // SAFETY: WKWebView returns a nullable WKNavigation.
            let _: Option<Retained<AnyObject>> = unsafe { msg_send![&self.view, goForward] };
        }

        pub(super) fn reload(&self) {
            // SAFETY: WKWebView returns a nullable WKNavigation.
            let _: Option<Retained<AnyObject>> = unsafe { msg_send![&self.view, reload] };
        }

        pub(super) fn set_zoom(&self, zoom: f64) {
            // SAFETY: setPageZoom: takes a CGFloat and is available from macOS 11.
            unsafe {
                let supported: bool = msg_send![&self.view, respondsToSelector: sel!(setPageZoom:)];
                if supported {
                    let _: () = msg_send![&self.view, setPageZoom: zoom];
                }
            }
        }
    }

    impl Drop for NativeWebView {
        fn drop(&mut self) {
            // SAFETY: both objects are still retained here. Unregister KVO
            // before stopping the load, then let Retained release our +1.
            unsafe {
                if let Some(observer) = &self.observer {
                    for key in &observer.ivars().keys {
                        let _: () =
                            msg_send![&self.view, removeObserver: &**observer, forKeyPath: &**key];
                    }
                }
                let _: () = msg_send![&self.view, stopLoading];
                let _: () = msg_send![&self.view, removeFromSuperview];
            }
        }
    }

    // The reader helper is not a StandaloneBrowserWindow. Keep its native
    // view in the hosting element's state, not in another window's tab map.
    pub(super) fn embedded_page(url: String) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let state = window.use_state(cx, |_, _| None::<(NativeWebView, String)>);
                state.update(cx, |state, _| {
                    if let Some((page, requested)) = state {
                        if let Some(host) = host_view(window, page.main) {
                            let frame = NativeWebView::frame(&host, Some(bounds));
                            // SAFETY: the element's WKWebView is retained by this state.
                            let _: () = unsafe { msg_send![&page.view, setFrame: frame] };
                        }
                        if *requested != url {
                            page.load(&url);
                            *requested = url;
                        }
                    } else if let Some(page) = NativeWebView::new(window, Some(bounds)) {
                        page.load(&url);
                        *state = Some((page, url));
                    }
                });
            },
        )
        .absolute()
        .top(px(4.))
        .left(px(14.))
        .right(px(14.))
        .bottom(px(14.))
    }
}

pub fn ensure_regular_activation_policy() {
    #[cfg(target_os = "macos")]
    macos_webview::ensure_regular_activation_policy();
}

/// Pages are rendered only by the macOS WKWebView. Elsewhere the standalone
/// browser shows a "not implemented" panel and disables navigation and zoom
/// instead of offering controls that do nothing.
pub const NATIVE_WEBVIEW: bool = cfg!(target_os = "macos");
const COMMAND_KEY: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl+"
};

/// Renders the minimal Internal Browser viewport.
///
/// On macOS, attaches the native WKWebView directly into the window canvas.
/// On Linux or fallback, renders a clean full-bleed web page view without clutter.
pub fn render_internal_browser(page: &InternalBrowserPage, _engine: &BrowserEngineStatus) -> Div {
    let reader = div()
        .w_full()
        .h_full()
        .px(px(14.))
        .pt(px(4.))
        .pb(px(14.))
        .child(
            div()
                .size_full()
                .rounded(px(14.))
                .bg(rgb(0x101015))
                .border_1()
                .border_color(rgb(Theme::CARD_STROKE))
                .overflow_hidden()
                .p(px(20.))
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(icons::sf_icon(SfSymbol::Globe, 14.0, 0x60a5fa))
                                .child(
                                    div()
                                        .text_size(px(16.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(Theme::TEXT_PRIMARY))
                                        .child(page.title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(5.))
                                .bg(rgb(0x202028))
                                .font(font("Geist Mono"))
                                .text_size(px(10.5))
                                .text_color(rgb(Theme::TEXT_TERTIARY))
                                .child(slugify_domain(&page.url)),
                        ),
                )
                .children(page.summary_blocks.iter().take(6).map(|paragraph| {
                    div()
                        .text_size(px(13.))
                        .line_height(px(19.))
                        .text_color(rgb(Theme::TEXT_SECONDARY))
                        .child(paragraph.clone())
                })),
        );
    #[cfg(target_os = "macos")]
    let reader = reader
        .relative()
        .child(macos_webview::embedded_page(page.url.clone()));
    reader
}

/// Dedicated Browser Window hosting Safari compact-mode tabs and full-bleed WebKit webview.
pub struct StandaloneBrowserWindow {
    pub tabs: Vec<BrowserTabDisplay>,
    pub active_tab: usize,
    next_tab_id: usize,
    // Lazily retain each visited tab's page and its own WebKit back/forward list.
    #[cfg(target_os = "macos")]
    webviews: std::collections::HashMap<usize, macos_webview::NativeWebView>,
    pub command_bar_open: bool,
    pub command_query: String,
    pub command_selected: usize,
    pub history: Vec<String>,
    pub bookmarks: Vec<String>,
    pub editing_url: bool,
    pub url_input: String,
    pub zoom: f64,
    pub copied_toast: bool,
    install_error: Option<io::Error>,
    pub focus_handle: Option<FocusHandle>,
}

impl StandaloneBrowserWindow {
    pub fn new(initial_url: Option<String>) -> Self {
        Self::with_focus(initial_url, None)
    }

    pub fn with_context(
        initial_url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let fh = cx.focus_handle();
        fh.focus(window);
        Self::with_focus(initial_url, Some(fh))
    }

    pub fn with_focus(initial_url: Option<String>, focus_handle: Option<FocusHandle>) -> Self {
        let initial = initial_url.unwrap_or_else(|| "https://docs.rs".to_string());
        let tabs = vec![
            BrowserTabDisplay::new(0, initial.clone(), true),
            BrowserTabDisplay::new(1, "https://github.com".to_string(), false),
            BrowserTabDisplay::new(2, "https://www.rust-lang.org".to_string(), false),
        ];
        let command_bar_open = std::env::var_os("ALPENGLOWED_BROWSER_CMD_BAR").is_some();
        Self {
            next_tab_id: tabs.len(),
            tabs,
            active_tab: 0,
            #[cfg(target_os = "macos")]
            webviews: std::collections::HashMap::new(),
            command_bar_open,
            command_query: String::new(),
            command_selected: 0,
            history: vec![initial],
            bookmarks: vec![
                "https://docs.rs".to_string(),
                "https://github.com".to_string(),
                "https://crates.io".to_string(),
            ],
            editing_url: false,
            url_input: String::new(),
            zoom: 1.0,
            copied_toast: false,
            install_error: None,
            focus_handle,
        }
    }

    pub fn active_url(&self) -> String {
        self.tabs
            .get(self.active_tab)
            .map(|t| t.url.clone())
            .unwrap_or_else(|| "https://docs.rs".to_string())
    }

    fn record_visit(&mut self, url: String) {
        if self.history.first() != Some(&url) {
            self.history.insert(0, url);
        }
    }

    pub fn navigate(&mut self, url: String) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.title = tab_title(&url);
            tab.url = url.clone();
            tab.load_requested = true;
            self.record_visit(url);
        }
        self.editing_url = false;
        self.dismiss_command_bar();
        self.copied_toast = false;
        self.install_error = None;
    }

    // WebKit is reporting a destination, not asking us to load it. In particular,
    // don't dismiss an input the user opened while the page was loading.
    fn complete_navigation(&mut self, id: usize, url: String, title: Option<String>) -> bool {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return false;
        };
        if tab.load_requested || url.is_empty() {
            return false;
        }
        let title = title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| tab_title(&url));
        if tab.url == url && tab.title == title {
            return false;
        }
        tab.title = title;
        if tab.url != url {
            tab.url = url.clone();
            if tab.is_active {
                self.copied_toast = false;
                self.install_error = None;
            }
            self.record_visit(url);
        }
        true
    }

    pub fn new_tab(&mut self, url: Option<String>) {
        let target = url.unwrap_or_else(|| "https://docs.rs".to_string());
        self.tabs
            .push(BrowserTabDisplay::new(self.next_tab_id, target, true));
        self.next_tab_id += 1;
        self.switch_tab(self.tabs.len() - 1);
    }

    pub fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        #[cfg(target_os = "macos")]
        self.webviews.remove(&self.tabs[idx].id);
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.new_tab(None);
        } else if self.active_tab == idx {
            self.switch_tab(idx.min(self.tabs.len() - 1));
        } else if idx < self.active_tab {
            self.active_tab -= 1;
        }
    }

    pub fn switch_tab(&mut self, idx: usize) {
        if idx < self.tabs.len() {
            self.active_tab = idx;
            for (i, tab) in self.tabs.iter_mut().enumerate() {
                tab.is_active = i == idx;
            }
            self.editing_url = false;
            self.dismiss_command_bar();
            self.copied_toast = false;
            self.install_error = None;
        }
    }

    fn toggle_url_editing(&mut self) {
        self.editing_url = !self.editing_url;
        if self.editing_url {
            self.install_error = None;
            self.dismiss_command_bar();
            self.url_input = self.active_url();
        }
    }

    fn dismiss_command_bar(&mut self) {
        self.command_bar_open = false;
        self.command_query.clear();
        self.command_selected = 0;
    }

    fn handle_escape(&mut self) -> bool {
        if self.command_bar_open {
            self.dismiss_command_bar();
        } else if self.editing_url {
            self.editing_url = false;
        } else {
            return self.install_error.take().is_some();
        }
        true
    }

    fn toggle_command_bar(&mut self) {
        self.editing_url = false;
        self.install_error = None;
        self.command_bar_open = !self.command_bar_open;
    }

    fn command_bar_shortcut(&mut self) {
        if self.command_bar_open {
            self.dismiss_command_bar();
        } else {
            self.toggle_command_bar();
        }
    }

    fn append_input(&mut self, text: &str) -> bool {
        if self.command_bar_open {
            self.command_query.push_str(text);
            self.command_selected = 0;
        } else if self.editing_url {
            self.url_input.push_str(text);
        } else {
            return false;
        }
        true
    }

    pub fn next_tab(&mut self) {
        if !self.tabs.is_empty() {
            let next = (self.active_tab + 1) % self.tabs.len();
            self.switch_tab(next);
        }
    }

    pub fn prev_tab(&mut self) {
        if !self.tabs.is_empty() {
            let prev = if self.active_tab == 0 {
                self.tabs.len().saturating_sub(1)
            } else {
                self.active_tab - 1
            };
            self.switch_tab(prev);
        }
    }

    #[cfg(target_os = "macos")]
    fn show_native_page(&mut self, window: &Window, cx: &Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        for (&id, view) in &self.webviews {
            view.set_hidden(self.command_bar_open || id != tab.id);
        }
        if self.command_bar_open {
            return;
        }
        let view = match self.webviews.entry(tab.id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let Some(mut view) = macos_webview::NativeWebView::new(window, None) else {
                    return;
                };
                view.observe(tab.id, cx);
                if self.zoom != 1.0 {
                    view.set_zoom(self.zoom);
                }
                entry.insert(view)
            }
        };
        if let Some(url) = tab.take_load_request() {
            view.load(url);
        }
    }

    #[cfg(target_os = "macos")]
    fn active_webview(&self) -> Option<&macos_webview::NativeWebView> {
        let tab = self.tabs.get(self.active_tab)?;
        self.webviews.get(&tab.id)
    }

    // Navigation and zoom act on the native web view, so they are disabled
    // where there is none rather than changing state that nothing renders.
    pub fn go_back(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(view) = self.active_webview() {
            view.go_back();
        }
    }

    pub fn go_forward(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(view) = self.active_webview() {
            view.go_forward();
        }
    }

    pub fn reload(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(view) = self.active_webview() {
            view.reload();
        }
    }

    fn set_zoom(&mut self, zoom: f64) {
        if NATIVE_WEBVIEW {
            self.zoom = zoom.clamp(0.5, 2.5);
            #[cfg(target_os = "macos")]
            for view in self.webviews.values() {
                view.set_zoom(self.zoom);
            }
        }
    }

    pub fn zoom_in(&mut self) {
        self.set_zoom(self.zoom + 0.1);
    }

    pub fn zoom_out(&mut self) {
        self.set_zoom(self.zoom - 0.1);
    }

    pub fn reset_zoom(&mut self) {
        self.set_zoom(1.0);
    }

    pub fn toggle_bookmark(&mut self) {
        let url = self.active_url();
        if let Some(pos) = self.bookmarks.iter().position(|b| b == &url) {
            self.bookmarks.remove(pos);
        } else {
            self.bookmarks.push(url);
        }
    }

    pub fn is_bookmarked(&self) -> bool {
        self.bookmarks.contains(&self.active_url())
    }

    fn copy_url(&mut self) -> ClipboardItem {
        self.copied_toast = true;
        ClipboardItem::new_string(self.active_url())
    }

    fn bang_search(query: &str) -> (&'static str, &str, String) {
        let (bang, terms) = query.split_once(' ').unwrap_or((query, ""));
        let bang = bang.trim_start_matches('!').to_ascii_lowercase();
        let engine = match bang.as_str() {
            "cr" | "crate" => "crates",
            "w" => "wiki",
            other => other,
        };
        let label = match engine {
            "g" | "google" => "Google",
            "gh" | "github" => "GitHub",
            "rs" | "docs.rs" => "Docs.rs",
            "crates" | "crates.io" | "cargo" => "Crates.io",
            "yt" | "youtube" => "YouTube",
            "wiki" | "wikipedia" => "Wikipedia",
            "arch" | "archwiki" => "ArchWiki",
            "hn" => "Hacker News",
            "pp" | "perplexity" => "Perplexity",
            "r" | "reddit" => "Reddit",
            "so" | "stackoverflow" => "Stack Overflow",
            "amz" | "amazon" => "Amazon",
            "x" | "twitter" => "Twitter",
            "maps" => "Maps",
            _ => "DuckDuckGo",
        };
        (label, terms, plugin::browser_search_url(engine, terms))
    }

    pub fn execute_command(&mut self, query: &str) {
        let q = query.trim();
        if q.is_empty() {
            return;
        }
        let target_url = if q.starts_with("http://") || q.starts_with("https://") {
            q.to_string()
        } else if q.starts_with('!') {
            let (_, _, url) = Self::bang_search(q);
            url
        } else if q.contains('.') && !q.contains(' ') {
            format!("https://{q}")
        } else {
            plugin::browser_search_url("duckduckgo", q)
        };
        self.navigate(target_url);
    }

    pub fn omnibar_candidates(&self) -> Vec<OmnibarCandidate> {
        let q = self.command_query.trim();
        let mut list = Vec::new();

        if !q.is_empty() {
            if q.starts_with("http://") || q.starts_with("https://") {
                list.push(OmnibarCandidate {
                    title: "Open URL".to_string(),
                    subtitle: q.to_string(),
                    icon: SfSymbol::Globe,
                    icon_color: TC_ACCENT,
                    action: OmnibarAction::Navigate(q.to_string()),
                });
            } else if q.starts_with('!') {
                let (engine_name, rest, target) = Self::bang_search(q);
                list.push(OmnibarCandidate {
                    title: format!("Search {engine_name}"),
                    subtitle: format!("Query: '{rest}'"),
                    icon: SfSymbol::BoltFill,
                    icon_color: 0xf59e0b,
                    action: OmnibarAction::Navigate(target),
                });
            } else if q.contains('.') && !q.contains(' ') {
                list.push(OmnibarCandidate {
                    title: "Go to Website".to_string(),
                    subtitle: format!("https://{q}"),
                    icon: SfSymbol::Globe,
                    icon_color: TC_ACCENT,
                    action: OmnibarAction::Navigate(format!("https://{q}")),
                });
            } else {
                list.push(OmnibarCandidate {
                    title: "Search DuckDuckGo".to_string(),
                    subtitle: format!("Search web for '{q}'"),
                    icon: SfSymbol::MagnifyingGlass,
                    icon_color: TC_ACCENT,
                    action: OmnibarAction::Navigate(plugin::browser_search_url("duckduckgo", q)),
                });
                list.push(OmnibarCandidate {
                    title: "Search Docs.rs".to_string(),
                    subtitle: format!("Rust documentation for '{q}'"),
                    icon: SfSymbol::DocOnDoc,
                    icon_color: 0xf59e0b,
                    action: OmnibarAction::Navigate(plugin::browser_search_url("docs.rs", q)),
                });
                list.push(OmnibarCandidate {
                    title: "Search GitHub".to_string(),
                    subtitle: format!("Repositories for '{q}'"),
                    icon: SfSymbol::DocTextMagnifyingGlass,
                    icon_color: 0xa78bfa,
                    action: OmnibarAction::Navigate(plugin::browser_search_url("github", q)),
                });
            }

            let q_lower = q.to_lowercase();
            for (idx, tab) in self.tabs.iter().enumerate() {
                if idx != self.active_tab
                    && (tab.title.to_lowercase().contains(&q_lower)
                        || tab.url.to_lowercase().contains(&q_lower))
                {
                    list.push(OmnibarCandidate {
                        title: format!("Switch to Tab {}: {}", idx + 1, tab.title),
                        subtitle: tab.url.clone(),
                        icon: SfSymbol::MacWindow,
                        icon_color: 0xa78bfa,
                        action: OmnibarAction::SwitchTab(idx),
                    });
                }
            }
        } else {
            list.push(OmnibarCandidate {
                title: "New Tab".to_string(),
                subtitle: format!("Open blank tab ({COMMAND_KEY}T)"),
                icon: SfSymbol::Plus,
                icon_color: 0x94a3b8,
                action: OmnibarAction::NewTab,
            });
            if NATIVE_WEBVIEW {
                list.push(OmnibarCandidate {
                    title: "Reload Page".to_string(),
                    subtitle: format!("Refresh current page ({COMMAND_KEY}R)"),
                    icon: SfSymbol::ArrowUturnBackward,
                    icon_color: 0x94a3b8,
                    action: OmnibarAction::Reload,
                });
            }
            list.push(OmnibarCandidate {
                title: "Copy URL".to_string(),
                subtitle: self.active_url(),
                icon: SfSymbol::DocOnDoc,
                icon_color: TC_ACCENT,
                action: OmnibarAction::CopyUrl,
            });
            list.push(OmnibarCandidate {
                title: "Bookmark Page".to_string(),
                subtitle: format!("Toggle bookmark for active page ({COMMAND_KEY}D)"),
                icon: SfSymbol::Bookmark,
                icon_color: 0xf59e0b,
                action: OmnibarAction::Bookmark,
            });
            list.push(OmnibarCandidate {
                title: "Duplicate Tab".to_string(),
                subtitle: "Open copy of active tab in new tab".to_string(),
                icon: SfSymbol::DocOnDoc,
                icon_color: 0x94a3b8,
                action: OmnibarAction::DuplicateTab,
            });
            for (idx, tab) in self.tabs.iter().enumerate() {
                if idx != self.active_tab {
                    list.push(OmnibarCandidate {
                        title: format!("Switch to Tab {}: {}", idx + 1, tab.title),
                        subtitle: tab.url.clone(),
                        icon: SfSymbol::MacWindow,
                        icon_color: 0xa78bfa,
                        action: OmnibarAction::SwitchTab(idx),
                    });
                }
            }
            list.push(OmnibarCandidate {
                title: "Close Tab".to_string(),
                subtitle: format!("Close current active tab ({COMMAND_KEY}W)"),
                icon: SfSymbol::Xmark,
                icon_color: 0xf87171,
                action: OmnibarAction::CloseTab,
            });
            list.push(OmnibarCandidate {
                title: "Install as Web App".to_string(),
                subtitle: "Create .desktop application launcher".to_string(),
                icon: SfSymbol::ArrowDownCircle,
                icon_color: 0x34d399,
                action: OmnibarAction::InstallWebApp,
            });
        }
        list
    }

    fn dispatch_omnibar_action(&mut self, action: OmnibarAction, cx: &App) {
        if let Some(item) = self.execute_omnibar_action(action) {
            cx.write_to_clipboard(item);
        }
    }

    fn execute_omnibar_action(&mut self, action: OmnibarAction) -> Option<ClipboardItem> {
        self.dismiss_command_bar();
        match action {
            OmnibarAction::Navigate(url) => self.navigate(url),
            OmnibarAction::SwitchTab(idx) => self.switch_tab(idx),
            OmnibarAction::NewTab => self.new_tab(None),
            OmnibarAction::Reload => self.reload(),
            OmnibarAction::CopyUrl => return Some(self.copy_url()),
            OmnibarAction::Bookmark => self.toggle_bookmark(),
            OmnibarAction::DuplicateTab => self.new_tab(Some(self.active_url())),
            OmnibarAction::CloseTab => self.close_tab(self.active_tab),
            OmnibarAction::InstallWebApp => {
                let url = self.active_url();
                self.copied_toast = false;
                self.install_error = install_web_app(&url, &url).err();
            }
        }
        None
    }
}

const TC_SCRIM: u32 = 0x161618;
const TC_PANEL_STROKE: u32 = 0x26262b;
const TC_GLASS_BG: u32 = 0x242429;
const TC_BORDER: u32 = 0x3e3e46;
const TC_CARD_FILL: u32 = 0x1f1f24;
const TC_CARD_STROKE: u32 = 0x2b2b31;
const TC_TEXT: u32 = 0xffffff;
const TC_TEXT_DIM: u32 = 0x9a9aa0;
const TC_TEXT_FAINT: u32 = 0x8c8c92;
const TC_ACCENT: u32 = 0x38bdf8;

#[derive(Clone, Debug)]
pub struct OmnibarCandidate {
    pub title: String,
    pub subtitle: String,
    pub icon: SfSymbol,
    pub icon_color: u32,
    pub action: OmnibarAction,
}

#[derive(Clone, Debug)]
pub enum OmnibarAction {
    Navigate(String),
    SwitchTab(usize),
    NewTab,
    Reload,
    CopyUrl,
    Bookmark,
    DuplicateTab,
    CloseTab,
    InstallWebApp,
}

impl Render for StandaloneBrowserWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_url = self.active_url();
        let is_bookmarked = self.is_bookmarked();
        let zoom_pct = (self.zoom * 100.0).round() as u32;

        #[cfg(target_os = "macos")]
        self.show_native_page(window, cx);

        let candidates = self.omnibar_candidates();

        if self.editing_url || self.command_bar_open {
            if let Some(ref fh) = self.focus_handle {
                #[cfg(target_os = "macos")]
                macos_webview::focus_host(window);
                fh.focus(window);
            }
        }

        let mut container = div()
            .id("alpenglow-browser-container")
            .key_context("alpenglow_browser")
            .size_full()
            .bg(rgb(TC_SCRIM))
            .overflow_hidden()
            .flex()
            .flex_col();

        if let Some(ref fh) = self.focus_handle {
            container = container.track_focus(fh);
        }

        container
            .on_action(cx.listener(|this, _: &BrowserNewTab, _, cx| {
                this.new_tab(None);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserCloseTab, _, cx| {
                this.close_tab(this.active_tab);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserReload, _, cx| {
                this.reload();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserFocusUrl, _, cx| {
                this.toggle_url_editing();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserToggleCmdBar, _, cx| {
                this.command_bar_shortcut();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserGoBack, _, cx| {
                this.go_back();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserGoForward, _, cx| {
                this.go_forward();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserZoomIn, _, cx| {
                this.zoom_in();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserZoomOut, _, cx| {
                this.zoom_out();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserResetZoom, _, cx| {
                this.reset_zoom();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserToggleBookmark, _, cx| {
                this.toggle_bookmark();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserCopyUrl, _, cx| {
                cx.write_to_clipboard(this.copy_url());
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserNextTab, _, cx| {
                this.next_tab();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserPrevTab, _, cx| {
                this.prev_tab();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserSelectTab1, _, cx| {
                this.switch_tab(0);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserSelectTab2, _, cx| {
                this.switch_tab(1);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserSelectTab3, _, cx| {
                this.switch_tab(2);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserSelectTab4, _, cx| {
                this.switch_tab(3);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserSelectTab5, _, cx| {
                this.switch_tab(4);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserSelectTab6, _, cx| {
                this.switch_tab(5);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserSelectTab7, _, cx| {
                this.switch_tab(6);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserSelectTab8, _, cx| {
                this.switch_tab(7);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserSelectTab9, _, cx| {
                this.switch_tab(8);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &BrowserEscape, _, cx| {
                if this.handle_escape() {
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                let mods = event.keystroke.modifiers;

                // Modifiers (Cmd / Ctrl)
                if mods.platform || mods.control {
                    if key == "v" {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            if this.append_input(&text) {
                                cx.notify();
                                cx.stop_propagation();
                                return;
                            }
                        }
                    }
                    if key == "backspace" {
                        if this.command_bar_open {
                            this.command_query.clear();
                            this.command_selected = 0;
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        } else if this.editing_url {
                            this.url_input.clear();
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        }
                    }
                    if key == "t" {
                        this.new_tab(None);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "w" {
                        this.close_tab(this.active_tab);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "r" {
                        this.reload();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "l" {
                        this.toggle_url_editing();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "k" || key == "space" {
                        this.command_bar_shortcut();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "[" || key == "left" {
                        this.go_back();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "]" || key == "right" {
                        this.go_forward();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "=" || key == "+" {
                        this.zoom_in();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "-" {
                        this.zoom_out();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "0" {
                        this.reset_zoom();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "d" {
                        this.toggle_bookmark();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if mods.shift && key == "c" {
                        cx.write_to_clipboard(this.copy_url());
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if let Ok(num) = key.parse::<usize>() {
                        if (1..=9).contains(&num) {
                            this.switch_tab(num - 1);
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        }
                    }
                }

                if key == "escape" && this.handle_escape() {
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }

                if this.editing_url {
                    if key == "enter" {
                        let q = this.url_input.clone();
                        this.execute_command(&q);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "backspace" {
                        this.url_input.pop();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                }

                if this.command_bar_open {
                    if key == "enter" {
                        let cands = this.omnibar_candidates();
                        if !cands.is_empty() {
                            let sel = this.command_selected.min(cands.len() - 1);
                            let action = cands[sel].action.clone();
                            this.dispatch_omnibar_action(action, cx);
                        } else {
                            let q = this.command_query.clone();
                            this.execute_command(&q);
                        }
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "backspace" {
                        this.command_query.pop();
                        this.command_selected = 0;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "up" {
                        this.command_selected = this.command_selected.saturating_sub(1);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if key == "down" {
                        let max_idx = this.omnibar_candidates().len().saturating_sub(1);
                        this.command_selected = (this.command_selected + 1).min(max_idx);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                }

                if !mods.platform && !mods.control && !mods.alt {
                    let text = event.keystroke.key_char.as_deref().or_else(|| {
                        if key == "space" {
                            Some(" ")
                        } else if key.chars().count() == 1 && !key.chars().all(char::is_control) {
                            Some(key)
                        } else {
                            None
                        }
                    });
                    if text.is_some_and(|text| this.append_input(text)) {
                        cx.notify();
                        cx.stop_propagation();
                    }
                }
            }))
            // 1. Slim 38px Safari Compact Mode Tab Chips Bar
            // Keep errors in the chrome: the native view covers the viewport on macOS.
            .child(if let Some(error) = &self.install_error {
                div()
                    .w_full()
                    .h(px(38.))
                    .px(px(12.))
                    .when(cfg!(target_os = "macos"), |bar| bar.pl(px(82.)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .text_size(px(11.5))
                    .text_color(rgb(0xf87171))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .line_height(px(15.))
                            .child(format!("Could not install web app: {error}")),
                    )
                    .child(
                        div()
                            .id("dismiss-webapp-install-error")
                            .flex_shrink_0()
                            .text_color(rgb(TC_TEXT))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.install_error = None;
                                cx.notify();
                            }))
                            .child("Dismiss"),
                    )
            } else {
                div()
                    .w_full()
                    .h(px(38.))
                    .px(px(8.))
                    .bg(rgb(TC_SCRIM))
                    .border_b_1()
                    .border_color(rgb(TC_PANEL_STROKE))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .when(cfg!(target_os = "macos"), |r| r.pl(px(74.)))
                            // Nav Back button
                            .child(
                                div()
                                    .id("browser-back-button")
                                    .h(px(26.))
                                    .w(px(26.))
                                    .rounded(px(6.))
                                    .bg(rgb(TC_CARD_FILL))
                                    .border_1()
                                    .border_color(rgb(TC_CARD_STROKE))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(NATIVE_WEBVIEW, |button| {
                                        button.cursor_pointer().on_click(cx.listener(
                                            |this, _, _, cx| {
                                                this.go_back();
                                                cx.notify();
                                            },
                                        ))
                                    })
                                    .when(!NATIVE_WEBVIEW, |button| button.opacity(0.35))
                                    .child(icons::sf_icon(SfSymbol::ChevronLeft, 10.5, TC_TEXT_DIM)),
                            )
                            // Nav Forward button
                            .child(
                                div()
                                    .id("browser-forward-button")
                                    .h(px(26.))
                                    .w(px(26.))
                                    .rounded(px(6.))
                                    .bg(rgb(TC_CARD_FILL))
                                    .border_1()
                                    .border_color(rgb(TC_CARD_STROKE))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(NATIVE_WEBVIEW, |button| {
                                        button.cursor_pointer().on_click(cx.listener(
                                            |this, _, _, cx| {
                                                this.go_forward();
                                                cx.notify();
                                            },
                                        ))
                                    })
                                    .when(!NATIVE_WEBVIEW, |button| button.opacity(0.35))
                                    .child(icons::sf_icon(SfSymbol::ChevronRight, 10.5, TC_TEXT_DIM)),
                            )
                            // Floating Tab Chips
                            .children(self.tabs.iter().enumerate().map(|(idx, tab)| {
                                let is_active = idx == self.active_tab;
                                if is_active {
                                    // Active Tab Chip in Safari compact style: contains the current link!
                                    div()
                                        .id(SharedString::from(format!("tab-chip-active-{idx}")))
                                        .h(px(28.))
                                        .px(px(10.))
                                        .rounded(px(8.))
                                        .bg(rgb(TC_GLASS_BG))
                                        .border_1()
                                        .border_color(rgb(TC_BORDER))
                                        .flex()
                                        .items_center()
                                        .gap(px(7.))
                                        // No native transport-security verdict is available.
                                        .child(icons::sf_icon(SfSymbol::Globe, 10.0, TC_TEXT_DIM))
                                        .when(self.editing_url, |chip| {
                                            chip.child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(2.))
                                                    .child(
                                                        div()
                                                            .font(font("Geist Mono"))
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(if self.url_input.is_empty() {
                                                                TC_TEXT_FAINT
                                                            } else {
                                                                TC_TEXT
                                                            }))
                                                            .child(if self.url_input.is_empty() {
                                                                "Search or enter URL...".to_string()
                                                            } else {
                                                                self.url_input.clone()
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(px(2.))
                                                            .h(px(14.))
                                                            .rounded(px(1.))
                                                            .bg(rgb(TC_ACCENT)),
                                                    ),
                                            )
                                        })
                                        .when(!self.editing_url, |chip| {
                                            chip.child(
                                                div()
                                                    .id("active-tab-url-text")
                                                    .font(font("Geist Mono"))
                                                    .text_size(px(11.5))
                                                    .text_color(rgb(TC_TEXT))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.toggle_url_editing();
                                                        cx.notify();
                                                    }))
                                                    .child(tab.url.clone()),
                                            )
                                            // Bookmark toggle
                                            .child(
                                                div()
                                                    .id("active-tab-bookmark-toggle")
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.toggle_bookmark();
                                                        cx.notify();
                                                    }))
                                                    .child(icons::sf_icon(
                                                        SfSymbol::Bookmark,
                                                        9.5,
                                                        if is_bookmarked {
                                                            0xf59e0b
                                                        } else {
                                                            TC_TEXT_FAINT
                                                        },
                                                    )),
                                            )
                                            // Reload button
                                            .child(
                                                div()
                                                    .id("active-tab-reload-button")
                                                    .when(NATIVE_WEBVIEW, |button| {
                                                        button.cursor_pointer().on_click(
                                                            cx.listener(|this, _, _, cx| {
                                                                this.reload();
                                                                cx.notify();
                                                            }),
                                                        )
                                                    })
                                                    .when(!NATIVE_WEBVIEW, |button| {
                                                        button.opacity(0.35)
                                                    })
                                                    .child(icons::sf_icon(
                                                        SfSymbol::ArrowUturnBackward,
                                                        9.5,
                                                        TC_TEXT_DIM,
                                                    )),
                                            )
                                        })
                                        // Close tab button
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "close-active-tab-{idx}"
                                                )))
                                                .text_size(px(11.))
                                                .text_color(rgb(TC_TEXT_FAINT))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.close_tab(idx);
                                                    cx.notify();
                                                }))
                                                .child("×"),
                                        )
                                } else {
                                    // Inactive Tab Chip
                                    div()
                                        .id(SharedString::from(format!("tab-chip-{idx}")))
                                        .h(px(26.))
                                        .px(px(8.))
                                        .rounded(px(6.))
                                        .bg(rgb(TC_CARD_FILL))
                                        .border_1()
                                        .border_color(rgb(TC_CARD_STROKE))
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.switch_tab(idx);
                                            cx.notify();
                                        }))
                                        .child(icons::sf_icon(SfSymbol::Globe, 10.0, TC_TEXT_FAINT))
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(rgb(TC_TEXT_DIM))
                                                .child(tab.title.clone()),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("close-chip-{idx}")))
                                                .text_size(px(10.5))
                                                .text_color(rgb(TC_TEXT_FAINT))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.close_tab(idx);
                                                    cx.notify();
                                                }))
                                                .child("×"),
                                        )
                                }
                            }))
                            // Plus chip for new tab
                            .child(
                                div()
                                    .id("tab-add-chip")
                                    .h(px(26.))
                                    .w(px(26.))
                                    .rounded(px(6.))
                                    .bg(rgb(TC_CARD_FILL))
                                    .border_1()
                                    .border_color(rgb(TC_CARD_STROKE))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.new_tab(None);
                                        cx.notify();
                                    }))
                                    .child(icons::sf_icon(SfSymbol::Plus, 10.5, TC_TEXT_DIM)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            // Zoom indicator
                            .when(zoom_pct != 100, |row| {
                                row.child(
                                    div()
                                        .id("browser-zoom-indicator")
                                        .h(px(24.))
                                        .px(px(6.))
                                        .rounded(px(5.))
                                        .bg(rgb(0x251c36))
                                        .border_1()
                                        .border_color(rgb(0x4c2e73))
                                        .flex()
                                        .items_center()
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.reset_zoom();
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .font(font("Geist Mono"))
                                                .text_size(px(10.0))
                                                .text_color(rgb(0xc084fc))
                                                .child(format!("{zoom_pct}%")),
                                        ),
                                )
                            })
                            // Copy URL pill
                            .child(
                                div()
                                    .id("browser-copy-url")
                                    .h(px(24.))
                                    .px(px(6.))
                                    .rounded(px(5.))
                                    .bg(rgb(TC_CARD_FILL))
                                    .border_1()
                                    .border_color(rgb(TC_CARD_STROKE))
                                    .flex()
                                    .items_center()
                                    .gap(px(3.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.write_to_clipboard(this.copy_url());
                                        cx.notify();
                                    }))
                                    .child(icons::sf_icon(
                                        if self.copied_toast {
                                             SfSymbol::Checkmark
                                        } else {
                                             SfSymbol::DocOnDoc
                                        },
                                        10.0,
                                        if self.copied_toast {
                                             0x34d399
                                        } else {
                                             TC_TEXT_DIM
                                        },
                                    )),
                            )
                            // Command bar button
                            .child(
                                div()
                                    .id("browser-cmd-k-trigger")
                                    .h(px(24.))
                                    .px(px(7.))
                                    .rounded(px(5.))
                                    .bg(rgb(TC_CARD_FILL))
                                    .border_1()
                                    .border_color(rgb(TC_CARD_STROKE))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_command_bar();
                                        cx.notify();
                                    }))
                                    .child(icons::sf_icon(SfSymbol::MagnifyingGlass, 9.5, TC_TEXT_DIM))
                                    .child(
                                        div()
                                            .font(font("Geist Mono"))
                                            .text_size(px(10.5))
                                            .text_color(rgb(TC_TEXT_DIM))
                                            .child(format!("{COMMAND_KEY}K")),
                                    ),
                            ),
                    )
            })
            // 2. Full-Bleed Edge-to-Edge Webview Viewport (0px Bezels!)
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .relative()
                    .child(
                        // Webview container canvas
                        div()
                            .size_full()
                            .bg(rgb(0x0a0a0f))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .items_center()
                            .when(!NATIVE_WEBVIEW, |canvas| {
                                canvas.child(
                                    div()
                                        .id("browser-no-webview")
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(icons::sf_icon(SfSymbol::Globe, 28.0, TC_TEXT_FAINT))
                                        .child(
                                            div()
                                                .font(font("Geist Mono"))
                                                .text_size(px(13.))
                                                .text_color(rgb(TC_TEXT_DIM))
                                                .child(active_url.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .text_color(rgb(TC_TEXT))
                                                .child("Page rendering is not implemented on this platform"),
                                        ),
                                )
                            })
                            .when(NATIVE_WEBVIEW && self.command_bar_open, |canvas| {
                                canvas.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(icons::sf_icon(SfSymbol::Globe, 28.0, TC_TEXT_FAINT))
                                        .child(
                                            div()
                                                .font(font("Geist Mono"))
                                                .text_size(px(13.))
                                                .text_color(rgb(TC_TEXT_DIM))
                                                .child(self.active_url()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(rgb(TC_TEXT_FAINT))
                                                .child("WebKit view paused while searching"),
                                        ),
                                )
                            }),
                    )
                    .when(self.command_bar_open, |parent| {
                        parent.child(
                            // 3. Floating Omnibar backdrop + modal overlay (dismisses on click off!)
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .flex_col()
                                .items_center()
                                .pt(px(40.))
                                // Backdrop (Click off closes modal)
                                .child(
                                    div()
                                        .id("omnibar-backdrop")
                                        .absolute()
                                        .inset_0()
                                        .bg(rgba(0x000000a0))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dismiss_command_bar();
                                            cx.notify();
                                        })),
                                )
                                // Centered Floating Omnibar Panel
                                .child(
                                    div()
                                        .relative()
                                        .w(px(680.))
                                        .max_w(px(680.))
                                        .rounded(px(14.))
                                        .bg(rgb(TC_SCRIM))
                                        .border_1()
                                        .border_color(rgb(TC_PANEL_STROKE))
                                        .shadow_lg()
                                        .flex()
                                        .flex_col()
                                        .overflow_hidden()
                                        // Top search bar
                                        .child(
                                            div()
                                                .w_full()
                                                .h(px(52.))
                                                .px(px(16.))
                                                .border_b_1()
                                                .border_color(rgb(TC_PANEL_STROKE))
                                                .flex()
                                                .items_center()
                                                .gap(px(12.))
                                                .child(icons::sf_icon(
                                                    SfSymbol::MagnifyingGlass,
                                                    15.0,
                                                    TC_ACCENT,
                                                ))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(2.))
                                                        .child(
                                                            div()
                                                                .font(font("Geist Mono"))
                                                                .text_size(px(14.5))
                                                                .text_color(rgb(if self.command_query.is_empty() {
                                                                    TC_TEXT_FAINT
                                                                } else {
                                                                    TC_TEXT
                                                                }))
                                                                .child(if self.command_query.is_empty() {
                                                                    "Search web, enter URL, switch tabs, or run actions...".to_string()
                                                                } else {
                                                                    self.command_query.clone()
                                                                }),
                                                        )
                                                        // Glowing Cyan Caret!
                                                        .child(
                                                            div()
                                                                .w(px(2.))
                                                                .h(px(20.))
                                                                .rounded(px(1.))
                                                                .bg(rgb(TC_ACCENT)),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .font(font("Geist Mono"))
                                                        .text_size(px(11.0))
                                                        .text_color(rgb(TC_TEXT_FAINT))
                                                        .child("↵ select • esc close"),
                                                ),
                                        )
                                        // Candidates list
                                        .child(
                                            div()
                                                .w_full()
                                                .p(px(8.))
                                                .flex()
                                                .flex_col()
                                                .gap(px(3.))
                                                .children(candidates.into_iter().enumerate().map(
                                                    |(idx, cand)| {
                                                        let is_sel = idx == self.command_selected;
                                                        let cand_action = cand.action.clone();
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "browser-cmd-row-{idx}"
                                                            )))
                                                            .h(px(36.))
                                                            .px(px(10.))
                                                            .rounded(px(8.))
                                                            .bg(rgb(if is_sel {
                                                                TC_GLASS_BG
                                                            } else {
                                                                TC_SCRIM
                                                            }))
                                                            .when(is_sel, |row| {
                                                                row.border_1().border_color(rgb(TC_BORDER))
                                                            })
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .cursor_pointer()
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                this.dispatch_omnibar_action(cand_action.clone(), cx);
                                                                cx.notify();
                                                            }))
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .items_center()
                                                                    .gap(px(10.))
                                                                    .child(icons::sf_icon(
                                                                        cand.icon, 12.5, cand.icon_color,
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(12.5))
                                                                            .font_weight(FontWeight::MEDIUM)
                                                                            .text_color(rgb(if is_sel {
                                                                                TC_TEXT
                                                                            } else {
                                                                                TC_TEXT_DIM
                                                                            }))
                                                                            .child(cand.title),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .font(font("Geist Mono"))
                                                                            .text_size(px(10.5))
                                                                            .text_color(rgb(TC_TEXT_FAINT))
                                                                            .child(cand.subtitle),
                                                                    ),
                                                            )
                                                            .when(is_sel, |row| {
                                                                row.child(
                                                                    div()
                                                                        .font(font("Geist Mono"))
                                                                        .text_size(px(10.5))
                                                                        .text_color(rgb(TC_ACCENT))
                                                                        .child("↵ Enter"),
                                                                )
                                                            })
                                                    },
                                                )),
                                        )
                                        // Bottom Footer
                                        .child(
                                            div()
                                                .w_full()
                                                .h(px(28.))
                                                .px(px(12.))
                                                .bg(rgb(0x131315))
                                                .border_t_1()
                                                .border_color(rgb(TC_PANEL_STROKE))
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    div()
                                                        .font(font("Geist Mono"))
                                                        .text_size(px(10.0))
                                                        .text_color(rgb(TC_TEXT_FAINT))
                                                        .child("↑↓ navigate • ↵ select • esc close"),
                                                )
                                                .child(
                                                    div()
                                                        .font(font("Geist Mono"))
                                                        .text_size(px(10.0))
                                                        .text_color(rgb(TC_TEXT_FAINT))
                                                        .child("Bangs: !g google • !gh github • !rs docs.rs • !yt youtube • !w wiki"),
                                                ),
                                        ),
                                )
                        )
                    }),
            )
    }
}

pub fn open_browser_window(initial_url: Option<String>, cx: &mut App) {
    bind_browser_keys(cx);
    ensure_regular_activation_policy();

    let options = WindowOptions {
        app_id: Some("alpenglowed-browser".into()),
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Point::new(px(100.), px(60.)),
            size: Size {
                width: px(1060.),
                height: px(700.),
            },
        })),
        titlebar: Some(TitlebarOptions {
            title: Some("Alpenglow Browser".into()),
            appears_transparent: true,
            traffic_light_position: Some(Point::new(px(12.), px(12.))),
        }),
        window_min_size: Some(Size {
            width: px(520.),
            height: px(340.),
        }),
        kind: crepuscularity_gpui::WindowKind::Normal,
        is_movable: true,
        is_resizable: true,
        window_background: WindowBackgroundAppearance::Opaque,
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    };
    let _ = cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| StandaloneBrowserWindow::with_context(initial_url, window, cx));
        window.activate_window();
        view
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_domain_and_html_parser_extract_clean_blocks() {
        assert_eq!(slugify_domain("https://docs.rs/gpui"), "docs-rs");
        let html = "<html><head><title>Example Site</title></head><body><h1>Welcome to Example</h1><p>This is a minimal internal browser page with Web App installation.</p></body></html>";
        let page = parse_html_to_page("https://example.com", html);
        assert_eq!(page.title, "Example Site");
        assert!(page
            .summary_blocks
            .iter()
            .any(|b| b.contains("Welcome to Example")));
    }

    #[test]
    fn reader_keeps_utf8_offsets_when_matching_mixed_case_tags() {
        // Each İ grows by one byte when lowercased with Unicode rules.
        let visible = "İİ<TITLE>東京 Café</TITLE><P>雪が降っています</P><A href=\"/Café\">東京</A>";
        let html = format!("{visible}<ScRiPt>skip</ScRiPt>世<STYLE>skip</STYLE>界");
        let cleaned = strip_script_and_style(&html);
        assert_eq!(cleaned, format!("{visible}世界"));
        assert_eq!(
            extract_tag_content(&cleaned, "title").as_deref(),
            Some("東京 Café")
        );
        assert_eq!(
            extract_all_tag_contents(&cleaned, "p"),
            ["雪が降っています"]
        );
        assert_eq!(
            extract_page_links("https://example.org", &html),
            [("東京".to_string(), "https://example.org/Café".to_string())]
        );
    }

    fn test_web_app(title: &str, url: &str) -> io::Result<String> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "alpenglow-webapp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let dir = root.join("applications");
        let path = dir.join(webapp_desktop_path(url).file_name().unwrap());
        let result = write_web_app(&path, title, url);
        let created = dir.exists();
        let content = result.and_then(|()| std::fs::read_to_string(path));
        std::fs::remove_dir_all(root).unwrap();
        if matches!(&content, Err(err) if err.kind() == io::ErrorKind::InvalidInput) {
            assert!(!created, "invalid input created an applications directory");
        }
        content
    }

    #[test]
    fn install_web_app_writes_valid_freedesktop_desktop_file() {
        let content = test_web_app("Rust Docs", "https://docs.rs").unwrap();
        assert!(content.starts_with("[Desktop Entry]\n"));
        assert!(content.contains("\nName=Rust Docs\n"));
        assert!(content.contains("\nExec=alpenglowed open \"https://docs.rs/\"\n"));

        let fallback = test_web_app("\t ", "https://docs.rs/gpui").unwrap();
        assert!(fallback.contains("\nName=docs-rs\n"));
    }

    #[test]
    fn web_app_launchers_keep_distinct_hosts_and_ports_separate() {
        // With two 63-byte labels, the hosts first differ beyond the escaped slug limit.
        let label = "a-".repeat(31);
        let long = format!("https://{label}a.{label}a.example");
        let similar = format!("https://{label}a.{label}b.example");
        let with_port = format!("{long}:8443");
        let other_port = format!("{long}:8444");
        let mut paths = std::collections::HashSet::new();
        for url in [
            "https://foo-bar.example",
            "https://foo.bar.example",
            "https://foo_2dbar.example",
            "https://www.foo.bar.example",
            "https://foo.bar.example:8443",
            &long,
            &similar,
            &with_port,
            &other_port,
        ] {
            let path = webapp_desktop_path(url);
            assert!(path.file_name().unwrap().len() <= 255, "{url}");
            assert_eq!(webapp_desktop_path(&format!("{url}/page?q=1#part")), path);
            let id = path.file_stem().unwrap().to_str().unwrap();
            let entry = test_web_app("Example", url).unwrap();
            assert!(entry.contains(&format!("\nStartupWMClass={id}\n")), "{url}");
            assert!(paths.insert(path), "duplicate launcher for {url}");
        }
    }

    #[test]
    fn web_app_preserves_an_encoded_name_that_exactly_fits() {
        let label = "a".repeat(63);
        let tail = "b".repeat(34);
        let url = format!("https://{label}.{label}.{label}.b-{tail}");
        let expected = format!("alpenglow-webapp-{label}-{label}-{label}-b_2d{tail}.desktop");
        assert_eq!(expected.len(), 255);
        assert!(webapp_desktop_path(&url).ends_with(expected));
    }

    #[test]
    fn web_app_identity_uses_the_canonical_host_not_the_rest_of_the_url() {
        let path = webapp_desktop_path("https://foo.bar.example");
        for url in [
            "https://user@FOO.BAR.EXAMPLE:443/path",
            "https://foo.bar.example?query=1#section",
        ] {
            assert_eq!(webapp_desktop_path(url), path);
        }
    }

    #[test]
    fn web_app_escapes_desktop_values_and_one_literal_exec_argument() {
        let content = test_web_app(
            "Café\\n\nExec=extra\r[Other]\0",
            r#"http://localhost:8080/a%2Fb?q=one two&x="$5"&tag=`x`&path=\n%u#here"#,
        )
        .unwrap();
        assert!(content.contains("\nName=Café\\\\n Exec=extra [Other]\n"));
        let comment = concat!(
            "Comment=Web Application (http://localhost:8080/a%2Fb?",
            r"q=one%20two&x=%22$5%22&tag=`x`&path=\\n%u#here)"
        );
        assert!(content.lines().any(|line| line == comment));
        let commands: Vec<_> = content
            .lines()
            .filter(|line| line.starts_with("Exec="))
            .collect();
        assert_eq!(
            commands,
            [concat!(
                r#"Exec=alpenglowed open "http://localhost:8080/a%%2Fb?"#,
                r#"q=one%%20two&x=%%22\\$5%%22&tag=\\`x\\`&path=\\\\n%%u#here""#
            )]
        );
    }

    #[test]
    fn web_app_rejects_invalid_urls_before_writing() {
        for url in [
            "file:///tmp/page",
            "javascript:alert(1)",
            "ftp://example.org/",
            "https:example.org",
            "https:///path",
            r"https://\path",
            "https://",
            "https://bad host/",
            "http://example.org:bad/",
            "https://example.org/\nExec=extra",
            "https://example.org/\r[Other]",
            "https://example.org/\ttext",
            "https://example.org/\0text",
        ] {
            assert_eq!(
                test_web_app("Example", url).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{url:?}"
            );
        }
    }

    #[test]
    fn failed_install_keeps_the_error_after_closing_the_command_bar() {
        let mut win = StandaloneBrowserWindow::new(Some("file:///tmp/page".into()));
        assert!(win.execute_omnibar_action(OmnibarAction::CopyUrl).is_some());
        win.command_bar_open = true;
        assert!(win
            .execute_omnibar_action(OmnibarAction::InstallWebApp)
            .is_none());
        assert!(!win.command_bar_open);
        assert!(!win.copied_toast);
        let error = win.install_error.as_ref().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("HTTP(S)"));
        assert!(win.handle_escape());
        assert!(win.install_error.is_none());
    }

    #[test]
    fn detect_browser_engine_provides_package_manager_install_command() {
        let status = detect_browser_engine();
        assert!(!status.engine_name.is_empty());
        assert!(!status.install_command.is_empty());
    }

    #[test]
    fn initial_tab_names_the_quicklink_when_it_becomes_inactive() {
        let mut win =
            StandaloneBrowserWindow::new(Some("https://www.example.org/start?q=1".into()));
        win.switch_tab(1);
        assert_eq!(win.tabs[0].title, "example.org");
        assert_eq!(StandaloneBrowserWindow::new(None).tabs[0].title, "Docs.rs");
    }

    #[test]
    fn closing_an_inactive_tab_preserves_the_selected_page_and_draft() {
        let mut win = StandaloneBrowserWindow::new(None);
        win.switch_tab(1);
        win.toggle_url_editing();
        win.append_input("/draft");
        win.close_tab(0);
        assert_eq!(win.active_tab, 0);
        assert_eq!(win.active_url(), "https://github.com");
        assert!(win.tabs[0].is_active && !win.tabs[1].is_active);
        win.close_tab(1);
        win.close_tab(1); // A stale index must not reset the only remaining tab.
        assert_eq!(win.active_url(), "https://github.com");
        assert!(win.editing_url);
        assert_eq!(win.url_input, "https://github.com/draft");
    }

    #[test]
    fn command_and_address_input_never_compete_for_text() {
        let mut win = StandaloneBrowserWindow::new(None);
        win.toggle_url_editing();
        win.command_bar_shortcut();
        assert!(win.command_bar_open && !win.editing_url);
        assert!(win.append_input("example.org"));
        assert_eq!(win.command_query, "example.org");
        assert_eq!(win.url_input, "https://docs.rs");

        win.toggle_command_bar(); // The button hides and reopens the same query.
        assert!(!win.append_input("ignored"));
        win.toggle_command_bar();
        assert_eq!(win.command_query, "example.org");
        win.command_selected = 1;
        win.command_bar_shortcut();
        assert!(win.command_query.is_empty());
        assert_eq!(win.command_selected, 0);

        win.toggle_url_editing();
        win.toggle_command_bar();
        assert!(win.command_bar_open && !win.editing_url);
        win.toggle_url_editing();
        assert!(win.editing_url && !win.command_bar_open);
        assert!(win.append_input("/gpui"));
        assert_eq!(win.url_input, "https://docs.rs/gpui");
    }

    #[test]
    fn completed_redirect_link_and_history_moves_are_not_new_load_requests() {
        let mut win = StandaloneBrowserWindow::new(None);
        let id = win.tabs[0].id;
        assert_eq!(win.tabs[0].take_load_request(), Some("https://docs.rs"));
        win.navigate("https://example.org/start".into());
        // A queued observation cannot replace an explicit request awaiting paint.
        assert!(!win.complete_navigation(id, "https://docs.rs/".into(), None));
        assert_eq!(
            win.tabs[0].take_load_request(),
            Some("https://example.org/start")
        );
        assert_eq!(win.tabs[0].take_load_request(), None);

        let redirected = "https://example.org/home";
        let linked = "https://example.org/link#part";
        for (url, title) in [
            (redirected, "Home"),
            (linked, "Article"),
            (redirected, "Home"),
        ] {
            assert!(win.complete_navigation(id, url.into(), Some(title.into())));
            assert_eq!(win.active_url(), url);
            assert_eq!(win.tabs[0].title, title);
            assert_eq!(win.history[0], url);
            assert_eq!(win.tabs[0].take_load_request(), None);
        }
        assert_eq!(win.copy_url().text().as_deref(), Some(redirected));
        win.toggle_bookmark();
        assert!(win.bookmarks.iter().any(|url| url == redirected));

        assert!(win.complete_navigation(id, linked.into(), None));
        assert!(!win.is_bookmarked());
        assert!(!win.copied_toast);
        assert_eq!(win.tabs[0].title, "example.org");
        let visits = win.history.len();
        assert!(win.complete_navigation(id, linked.into(), Some("Article".into())));
        assert!(!win.complete_navigation(id, linked.into(), Some("Article".into())));
        assert_eq!(win.history.len(), visits);
        assert_eq!(win.tabs[0].take_load_request(), None);
    }

    #[test]
    fn late_completion_follows_its_tab_across_index_changes_and_ignores_closed_tabs() {
        let mut win = StandaloneBrowserWindow::new(None);
        win.switch_tab(1);
        let id = win.tabs[1].id;
        assert_eq!(win.tabs[1].take_load_request(), Some("https://github.com"));
        win.new_tab(Some(win.active_url())); // Same URL, different native page.
        win.close_tab(0);
        win.command_bar_shortcut();
        win.append_input("keep typing");
        assert!(win.complete_navigation(
            id,
            "https://github.com/rust-lang".into(),
            Some("Rust".into())
        ));
        assert_eq!(win.tabs[0].title, "Rust");
        assert_eq!(win.active_url(), "https://github.com");
        assert!(win.command_bar_open);
        assert_eq!(win.command_query, "keep typing");
        win.switch_tab(0);
        assert_eq!(win.active_url(), "https://github.com/rust-lang");
        assert_eq!(win.tabs[0].take_load_request(), None);
        win.close_tab(0);
        assert!(!win.complete_navigation(id, "https://late.example".into(), None));
        assert_eq!(win.active_url(), "https://www.rust-lang.org");
    }

    #[test]
    fn resetting_the_last_tab_discards_its_page_and_input() {
        let mut win = StandaloneBrowserWindow::new(Some("https://example.org".into()));
        win.close_tab(2);
        win.close_tab(1);
        let id = win.tabs[0].id;
        win.toggle_url_editing();
        win.close_tab(0);
        assert_eq!(win.tabs.len(), 1);
        assert!(!win.editing_url && win.tabs[0].is_active);
        assert_eq!(win.tabs[0].take_load_request(), Some("https://docs.rs"));
        assert!(!win.complete_navigation(id, "https://example.org/late".into(), None));
        assert_eq!(win.active_url(), "https://docs.rs");
    }

    #[test]
    fn standalone_browser_tab_management_and_navigation_works() {
        let mut win = StandaloneBrowserWindow::new(Some("https://docs.rs".to_string()));
        assert_eq!(win.tabs.len(), 3);
        assert_eq!(win.active_url(), "https://docs.rs");

        win.new_tab(Some("https://alpenglowed.dev".to_string()));
        assert_eq!(win.tabs.len(), 4);
        assert_eq!(win.active_tab, 3);
        assert_eq!(win.active_url(), "https://alpenglowed.dev");

        win.prev_tab();
        assert_eq!(win.active_tab, 2);

        win.next_tab();
        assert_eq!(win.active_tab, 3);

        win.close_tab(3);
        assert_eq!(win.tabs.len(), 3);
        assert_eq!(win.active_tab, 2);
    }

    #[test]
    fn standalone_browser_bookmarks_and_zoom_work() {
        let mut win = StandaloneBrowserWindow::new(Some("https://my-custom-site.org".to_string()));
        assert!(!win.is_bookmarked());

        win.toggle_bookmark();
        assert!(win.is_bookmarked());

        win.toggle_bookmark();
        assert!(!win.is_bookmarked());

        let initial_zoom = win.zoom;
        win.zoom_in();
        if NATIVE_WEBVIEW {
            assert!(win.zoom > initial_zoom);
        } else {
            // Nothing renders the page, so zoom must not pretend to change.
            assert!((win.zoom - initial_zoom).abs() < f64::EPSILON);
        }

        win.zoom_out();
        assert!((win.zoom - initial_zoom).abs() < f64::EPSILON);

        win.reset_zoom();
        assert!((win.zoom - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn standalone_browser_command_execution_resolves_bangs_and_urls() {
        let mut win = StandaloneBrowserWindow::new(Some("about:blank".to_string()));

        win.execute_command("!rs gpui");
        assert_eq!(
            win.active_url(),
            "https://docs.rs/releases/search?query=gpui"
        );

        win.execute_command("!gh warpdotdev");
        assert_eq!(win.active_url(), "https://github.com/search?q=warpdotdev");

        win.execute_command("alpenglowed.dev");
        assert_eq!(win.active_url(), "https://alpenglowed.dev");

        win.execute_command("https://crates.io");
        assert_eq!(win.active_url(), "https://crates.io");

        win.execute_command("simple search terms");
        assert_eq!(
            win.active_url(),
            "https://duckduckgo.com/?q=simple%20search%20terms"
        );

        let direct = "https://example.org/?a=1+2&b=%2B#section";
        for (query, expected) in [
            ("!cr a&b", "https://crates.io/search?q=a%26b"),
            ("!crate C++", "https://crates.io/search?q=C%2B%2B"),
            (
                "!w C++",
                "https://en.wikipedia.org/wiki/Special:Search?search=C%2B%2B",
            ),
            (
                "!so café & C++",
                "https://stackoverflow.com/search?q=caf%C3%A9%20%26%20C%2B%2B",
            ),
            ("!unknown a&b+c", "https://duckduckgo.com/?q=a%26b%2Bc"),
            ("a&b+c", "https://duckduckgo.com/?q=a%26b%2Bc"),
            (direct, direct),
        ] {
            win.execute_command(query);
            assert_eq!(win.active_url(), expected, "executing {query}");

            win.navigate("about:blank".to_string());
            win.command_query = query.to_string();
            let action = win.omnibar_candidates()[0].action.clone();
            assert!(win.execute_omnibar_action(action).is_none());
            assert_eq!(win.active_url(), expected, "selecting {query}");
        }
    }

    #[test]
    fn standalone_browser_omnibar_candidates_and_actions() {
        let mut win = StandaloneBrowserWindow::new(Some("https://example.org".to_string()));
        win.new_tab(Some("https://docs.rs".to_string()));
        win.new_tab(Some("https://github.com".to_string()));

        // Empty query candidates: should offer tab actions and quick navigation
        win.command_query.clear();
        let cands = win.omnibar_candidates();
        assert!(!cands.is_empty());
        assert!(cands.iter().any(|c| c.title == "New Tab"));
        assert_eq!(
            cands
                .iter()
                .any(|c| matches!(c.action, OmnibarAction::Reload)),
            cfg!(target_os = "macos")
        );
        assert!(cands.iter().any(|c| c.title == "Duplicate Tab"));
        assert!(cands.iter().any(|c| c.title.starts_with("Switch to Tab")));

        // Search bang !rs
        win.command_query = "!rs gpui".to_string();
        let cands = win.omnibar_candidates();
        assert_eq!(cands[0].title, "Search Docs.rs");
        match &cands[0].action {
            OmnibarAction::Navigate(url) => {
                assert_eq!(url, "https://docs.rs/releases/search?query=gpui");
            }
            _ => panic!("Expected Navigate action"),
        }

        // Direct domain query
        win.command_query = "alpenglowed.dev".to_string();
        let cands = win.omnibar_candidates();
        assert_eq!(cands[0].title, "Go to Website");

        // Tab filter query
        win.command_query = "example".to_string();
        let cands = win.omnibar_candidates();
        assert!(cands
            .iter()
            .any(|c| matches!(c.action, OmnibarAction::SwitchTab(_))));

        win.command_query = "rust & C++".to_string();
        let cands = win.omnibar_candidates();
        for (index, expected) in [
            "https://duckduckgo.com/?q=rust%20%26%20C%2B%2B",
            "https://docs.rs/releases/search?query=rust%20%26%20C%2B%2B",
            "https://github.com/search?q=rust%20%26%20C%2B%2B",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(win
                .execute_omnibar_action(cands[index].action.clone())
                .is_none());
            assert_eq!(win.active_url(), expected);
        }

        let literal = "https://example.org/it's?a=C++&b=$value#section";
        win.navigate(literal.to_string());
        win.command_bar_open = true;
        let copy = win
            .omnibar_candidates()
            .into_iter()
            .find(|c| c.title == "Copy URL")
            .unwrap();
        let item = win.execute_omnibar_action(copy.action).unwrap();
        assert_eq!(item.text().as_deref(), Some(literal));
        assert!(win.copied_toast);
        assert!(!win.command_bar_open);

        // Execute omnibar action: NewTab
        let tabs_before = win.tabs.len();
        assert!(win.execute_omnibar_action(OmnibarAction::NewTab).is_none());
        assert_eq!(win.tabs.len(), tabs_before + 1);

        // Execute omnibar action: SwitchTab(0)
        assert!(win
            .execute_omnibar_action(OmnibarAction::SwitchTab(0))
            .is_none());
        assert_eq!(win.active_tab, 0);

        // Execute omnibar action: DuplicateTab
        let tabs_before_dup = win.tabs.len();
        assert!(win
            .execute_omnibar_action(OmnibarAction::DuplicateTab)
            .is_none());
        assert_eq!(win.tabs.len(), tabs_before_dup + 1);

        // Execute omnibar action: CloseTab
        let tabs_before_close = win.tabs.len();
        assert!(win
            .execute_omnibar_action(OmnibarAction::CloseTab)
            .is_none());
        assert_eq!(win.tabs.len(), tabs_before_close - 1);
    }
}
