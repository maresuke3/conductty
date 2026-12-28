#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct BrowserBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// HTML プレビュー表示中の `EmbeddedBrowser::url`（http(s) ではないので External ボタンは出さない）
pub const HTML_URL: &str = "about:blank";

/// カスタムプロトコル（ローカル PDF / Markdown 画像配信用）のハンドラ型
#[allow(dead_code)]
pub type PreviewProtocolHandler = std::sync::Arc<
    dyn Fn(&str, Option<&str>) -> (u16, &'static str, Vec<(String, String)>, Vec<u8>)
        + Send
        + Sync
        + 'static,
>;

/// カスタムプロトコル（例: `conductty-preview`）の登録情報
#[allow(dead_code)]
#[derive(Clone)]
pub struct PreviewProtocol {
    pub scheme: &'static str,
    pub handler: PreviewProtocolHandler,
}

#[allow(dead_code)]
pub fn is_preview_scheme_url(scheme: &str, url: &str) -> bool {
    url.starts_with(&format!("{scheme}://localhost/"))
        || url.starts_with(&format!("http://{scheme}.localhost/"))
        || url.starts_with(&format!("https://{scheme}.localhost/"))
}

#[allow(dead_code)]
#[derive(Default)]
pub struct BrowserCallbacks {
    pub on_page_load: Option<Box<dyn Fn(bool, String) + 'static>>,
    pub on_title_changed: Option<Box<dyn Fn(String) + 'static>>,
    /// WebView にフォーカスがある間に押されたブラウザショートカット
    pub on_shortcut: Option<Box<dyn Fn(BrowserShortcut) + 'static>>,
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod imp {
    use std::sync::Arc;

    use super::{BrowserBounds, BrowserCallbacks, HTML_URL, PreviewProtocol};
    use winit::dpi::{LogicalSize, PhysicalPosition};
    use winit::event_loop::ActiveEventLoop;
    use winit::window::{Window, WindowAttributes, WindowId};
    use wry::{PageLoadEvent, WebView, WebViewBuilder};

    pub struct EmbeddedBrowser {
        // キーモニター → WebView → ホスト Window の順に破棄する
        #[cfg(target_os = "macos")]
        _key_monitor: Option<super::macos::KeyMonitorGuard>,
        webview: WebView,
        window: Arc<Window>,
        pub url: String,
    }

    impl EmbeddedBrowser {
        #[allow(dead_code)]
        pub fn open(
            event_loop: &ActiveEventLoop,
            parent: &Window,
            url: &str,
            bounds: BrowserBounds,
        ) -> Result<Self, String> {
            Self::open_with_callbacks(event_loop, parent, url, bounds, BrowserCallbacks::default())
        }

        pub fn open_with_callbacks(
            event_loop: &ActiveEventLoop,
            parent: &Window,
            url: &str,
            bounds: BrowserBounds,
            callbacks: BrowserCallbacks,
        ) -> Result<Self, String> {
            let safe_url = term_drawer::validate_http_url(url)?.to_string();
            let builder = WebViewBuilder::new().with_url(&safe_url);
            Self::create(
                event_loop, parent, bounds, builder, safe_url, callbacks, None,
            )
        }

        pub fn open_preview(
            event_loop: &ActiveEventLoop,
            parent: &Window,
            url: &str,
            bounds: BrowserBounds,
            callbacks: BrowserCallbacks,
            protocol: PreviewProtocol,
        ) -> Result<Self, String> {
            let safe_url = if super::is_preview_scheme_url(protocol.scheme, url) {
                url.to_string()
            } else {
                term_drawer::validate_http_url(url)?.to_string()
            };
            let builder = WebViewBuilder::new().with_url(&safe_url);
            Self::create(
                event_loop,
                parent,
                bounds,
                builder,
                safe_url,
                callbacks,
                Some(protocol),
            )
        }

        #[allow(dead_code)]
        pub fn open_html(
            event_loop: &ActiveEventLoop,
            parent: &Window,
            html: &str,
            bounds: BrowserBounds,
        ) -> Result<Self, String> {
            Self::open_html_with_callbacks(
                event_loop,
                parent,
                html,
                bounds,
                BrowserCallbacks::default(),
            )
        }

        pub fn open_html_with_protocol(
            event_loop: &ActiveEventLoop,
            parent: &Window,
            html: &str,
            bounds: BrowserBounds,
            callbacks: BrowserCallbacks,
            protocol: PreviewProtocol,
        ) -> Result<Self, String> {
            let builder = WebViewBuilder::new().with_html(html);
            Self::create(
                event_loop,
                parent,
                bounds,
                builder,
                HTML_URL.to_string(),
                callbacks,
                Some(protocol),
            )
        }

        pub fn open_html_with_callbacks(
            event_loop: &ActiveEventLoop,
            parent: &Window,
            html: &str,
            bounds: BrowserBounds,
            callbacks: BrowserCallbacks,
        ) -> Result<Self, String> {
            let builder = WebViewBuilder::new().with_html(html);
            Self::create(
                event_loop,
                parent,
                bounds,
                builder,
                HTML_URL.to_string(),
                callbacks,
                None,
            )
        }

        fn create(
            event_loop: &ActiveEventLoop,
            parent: &Window,
            bounds: BrowserBounds,
            builder: WebViewBuilder<'_>,
            url: String,
            callbacks: BrowserCallbacks,
            protocol: Option<PreviewProtocol>,
        ) -> Result<Self, String> {
            let scale = parent.scale_factor();
            let base = parent
                .inner_position()
                .unwrap_or(PhysicalPosition::new(0, 0));
            let pos = PhysicalPosition::new(
                base.x + (bounds.x * scale).round() as i32,
                base.y + (bounds.y * scale).round() as i32,
            );

            let width = bounds.width.max(100.0);
            let height = bounds.height.max(100.0);
            #[allow(unused_mut)]
            let mut attrs = WindowAttributes::default()
                .with_title("conductty preview")
                .with_decorations(false)
                .with_inner_size(LogicalSize::new(width, height))
                .with_position(pos);

            #[cfg(target_os = "macos")]
            {
                use winit::raw_window_handle::HasWindowHandle;
                if let Ok(handle) = parent.window_handle() {
                    // SAFETY: `parent` outlives window creation; handle is valid for AppKit.
                    attrs = unsafe { attrs.with_parent_window(Some(handle.as_raw())) };
                }
            }
            #[cfg(target_os = "windows")]
            {
                use winit::platform::windows::WindowAttributesExtWindows;
                use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(RawWindowHandle::Win32(win32)) =
                    parent.window_handle().map(|h| h.as_raw())
                {
                    attrs = attrs.with_owner_window(win32.hwnd.get() as _);
                }
            }

            let window = Arc::new(
                event_loop
                    .create_window(attrs)
                    .map_err(|e| format!("Preview ウィンドウ作成失敗: {e}"))?,
            );

            let nav_scheme = protocol.as_ref().map(|p| p.scheme);
            let mut builder = builder
                .with_focused(false)
                .with_bounds(child_rect(bounds))
                .with_navigation_handler(move |nav_url| allow_navigation(&nav_url, nav_scheme));

            if let Some(proto) = protocol {
                let handler = proto.handler;
                builder =
                    builder.with_custom_protocol(proto.scheme.to_string(), move |_id, req| {
                        let uri = req.uri().to_string();
                        let range = req.headers().get("range").and_then(|v| v.to_str().ok());
                        let (status, mime, headers, body) = handler(&uri, range);
                        let mut resp = wry::http::Response::builder()
                            .status(status)
                            .header("Content-Type", mime);
                        for (k, v) in headers {
                            resp = resp.header(k.as_str(), v.as_str());
                        }
                        resp.body(std::borrow::Cow::Owned(body))
                            .unwrap_or_else(|_| {
                                wry::http::Response::builder()
                                    .status(500)
                                    .body(std::borrow::Cow::Borrowed(b"Internal Error" as &[u8]))
                                    .expect("static 500 response")
                            })
                    });
            }

            if let Some(on_page_load) = callbacks.on_page_load {
                builder = builder.with_on_page_load_handler(move |event, loaded_url| {
                    let is_finished = matches!(event, PageLoadEvent::Finished);
                    on_page_load(is_finished, loaded_url);
                });
            }
            if let Some(on_title_changed) = callbacks.on_title_changed {
                builder = builder.with_document_title_changed_handler(move |title| {
                    on_title_changed(title);
                });
            }
            // macOS は NSEvent モニターがイベントを消費してページに届かないため JS IPC は使わない（二重発火防止）
            #[cfg(target_os = "windows")]
            if let Some(on_shortcut) = callbacks.on_shortcut {
                // shortcut: ページ JS も window.ipc を呼べるため偽装ショートカットを送れる。問題化したら WebView2 の AcceleratorKeyPressed に置き換える
                builder = builder
                    .with_initialization_script(super::windows::SHORTCUT_SCRIPT)
                    .with_ipc_handler(move |req| {
                        if let Some(shortcut) = super::ipc_key_shortcut(req.body()) {
                            on_shortcut(shortcut);
                        }
                    });
            }

            let webview = builder
                .build_as_child(&window)
                .map_err(|e| format!("WebView 起動失敗: {e}"))?;

            #[cfg(target_os = "macos")]
            let _key_monitor = callbacks.on_shortcut.and_then(|on_shortcut| {
                use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
                let Ok(RawWindowHandle::AppKit(handle)) =
                    window.window_handle().map(|h| h.as_raw())
                else {
                    return None;
                };
                super::macos::register(
                    handle.ns_view.as_ptr(),
                    std::rc::Rc::new(move |key_code, chars, flags| {
                        super::macos_key_shortcut(key_code, chars, flags)
                            .map(&on_shortcut)
                            .is_some()
                            || super::macos_edit_action(key_code, chars, flags)
                                .is_some_and(super::macos::send_action)
                    }),
                )
            });

            Ok(Self {
                #[cfg(target_os = "macos")]
                _key_monitor,
                window,
                webview,
                url,
            })
        }

        pub fn window_id(&self) -> WindowId {
            self.window.id()
        }

        /// ホストウィンドウを前面化し WebView にキーボードフォーカスを移す
        pub fn focus(&self) {
            self.window.focus_window();
            let _ = self.webview.focus();
        }

        pub fn sync_to_parent(&self, parent: &Window, bounds: BrowserBounds) {
            let scale = parent.scale_factor();
            if let Ok(base) = parent.inner_position() {
                let pos = PhysicalPosition::new(
                    base.x + (bounds.x * scale).round() as i32,
                    base.y + (bounds.y * scale).round() as i32,
                );
                self.window.set_outer_position(pos);
            }
            let _ = self.window.request_inner_size(LogicalSize::new(
                bounds.width.max(100.0),
                bounds.height.max(100.0),
            ));
            let _ = self.webview.set_bounds(child_rect(bounds));
            #[cfg(target_os = "macos")]
            ensure_child_above_parent(parent, &self.window);
        }

        pub fn load_url(&mut self, url: &str) {
            if let Ok(safe_url) = term_drawer::validate_http_url(url) {
                self.url = safe_url.to_string();
                let _ = self.webview.load_url(safe_url);
            }
        }

        pub fn load_preview_url(&mut self, scheme: &str, url: &str) {
            if super::is_preview_scheme_url(scheme, url) {
                self.url = url.to_string();
                let _ = self.webview.load_url(url);
            }
        }

        pub fn load_html(&mut self, html: &str) {
            self.url = HTML_URL.to_string();
            let _ = self.webview.load_html(html);
        }

        pub fn set_visible(&self, visible: bool) {
            self.window.set_visible(visible);
            let _ = self.webview.set_visible(visible);
        }

        pub fn go_back(&self) {
            let _ = self.webview.go_back();
        }

        pub fn go_forward(&self) {
            let _ = self.webview.go_forward();
        }

        pub fn reload(&self) {
            let _ = self.webview.reload();
        }

        pub fn can_go_back(&self) -> bool {
            self.webview.can_go_back().unwrap_or(false)
        }

        pub fn can_go_forward(&self) -> bool {
            self.webview.can_go_forward().unwrap_or(false)
        }

        pub fn current_url(&self) -> Option<String> {
            self.webview
                .url()
                .ok()
                .filter(|u| !u.is_empty())
                .or_else(|| (!self.url.is_empty()).then(|| self.url.clone()))
        }
    }

    #[cfg(target_os = "macos")]
    fn ensure_child_above_parent(parent: &Window, child: &Window) {
        use std::ffi::{c_char, c_void};
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        #[link(name = "objc", kind = "dylib")]
        unsafe extern "C" {
            fn sel_registerName(name: *const c_char) -> *mut c_void;
            fn objc_msgSend();
        }

        let (Ok(RawWindowHandle::AppKit(p_handle)), Ok(RawWindowHandle::AppKit(c_handle))) = (
            parent.window_handle().map(|h| h.as_raw()),
            child.window_handle().map(|h| h.as_raw()),
        ) else {
            return;
        };

        unsafe {
            let msg_ptr: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const c_void);
            let msg_add: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, isize) =
                std::mem::transmute(objc_msgSend as *const c_void);

            let sel_window = sel_registerName(c"window".as_ptr());
            let sel_parent_window = sel_registerName(c"parentWindow".as_ptr());
            let sel_add_child = sel_registerName(c"addChildWindow:ordered:".as_ptr());

            let parent_ns_win = msg_ptr(p_handle.ns_view.as_ptr(), sel_window);
            let child_ns_win = msg_ptr(c_handle.ns_view.as_ptr(), sel_window);
            if parent_ns_win.is_null() || child_ns_win.is_null() {
                return;
            }
            let current_parent = msg_ptr(child_ns_win, sel_parent_window);
            if current_parent != parent_ns_win {
                // NSWindowAbove = 1
                msg_add(parent_ns_win, sel_add_child, child_ns_win, 1);
            }
        }
    }

    /// HTML 文字列のロードは macOS で about:blank、Windows(WebView2) で data:text/html として通知される
    fn allow_navigation(url: &str, preview_scheme: Option<&str>) -> bool {
        url == HTML_URL
            || url.starts_with("data:text/html")
            || preview_scheme.is_some_and(|scheme| super::is_preview_scheme_url(scheme, url))
            || term_drawer::validate_http_url(url).is_ok()
    }

    fn child_rect(bounds: BrowserBounds) -> wry::Rect {
        wry::Rect {
            position: wry::dpi::LogicalPosition::new(0.0, 0.0).into(),
            size: wry::dpi::LogicalSize::new(bounds.width.max(100.0), bounds.height.max(100.0))
                .into(),
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod imp {
    use super::{BrowserBounds, BrowserCallbacks, PreviewProtocol};
    use winit::event_loop::ActiveEventLoop;
    use winit::window::{Window, WindowId};

    pub struct EmbeddedBrowser {
        pub url: String,
    }

    impl EmbeddedBrowser {
        #[allow(dead_code)]
        pub fn open(
            _event_loop: &ActiveEventLoop,
            _parent: &Window,
            _url: &str,
            _bounds: BrowserBounds,
        ) -> Result<Self, String> {
            Err("Embedded browser is not supported on this OS".to_string())
        }

        pub fn open_with_callbacks(
            _event_loop: &ActiveEventLoop,
            _parent: &Window,
            _url: &str,
            _bounds: BrowserBounds,
            _callbacks: BrowserCallbacks,
        ) -> Result<Self, String> {
            Err("Embedded browser is not supported on this OS".to_string())
        }

        pub fn open_preview(
            _event_loop: &ActiveEventLoop,
            _parent: &Window,
            _url: &str,
            _bounds: BrowserBounds,
            _callbacks: BrowserCallbacks,
            _protocol: PreviewProtocol,
        ) -> Result<Self, String> {
            Err("Embedded browser is not supported on this OS".to_string())
        }

        pub fn open_html_with_protocol(
            _event_loop: &ActiveEventLoop,
            _parent: &Window,
            _html: &str,
            _bounds: BrowserBounds,
            _callbacks: BrowserCallbacks,
            _protocol: PreviewProtocol,
        ) -> Result<Self, String> {
            Err("Embedded browser is not supported on this OS".to_string())
        }

        #[allow(dead_code)]
        pub fn open_html(
            _event_loop: &ActiveEventLoop,
            _parent: &Window,
            _html: &str,
            _bounds: BrowserBounds,
        ) -> Result<Self, String> {
            Err("Embedded browser is not supported on this OS".to_string())
        }

        pub fn open_html_with_callbacks(
            _event_loop: &ActiveEventLoop,
            _parent: &Window,
            _html: &str,
            _bounds: BrowserBounds,
            _callbacks: BrowserCallbacks,
        ) -> Result<Self, String> {
            Err("Embedded browser is not supported on this OS".to_string())
        }

        pub fn window_id(&self) -> WindowId {
            unreachable!()
        }

        pub fn focus(&self) {}

        pub fn sync_to_parent(&self, _parent: &Window, _bounds: BrowserBounds) {}

        pub fn load_url(&mut self, url: &str) {
            self.url = url.to_string();
        }

        pub fn load_preview_url(&mut self, _scheme: &str, url: &str) {
            self.url = url.to_string();
        }

        pub fn load_html(&mut self, _html: &str) {
            self.url = super::HTML_URL.to_string();
        }

        pub fn set_visible(&self, _visible: bool) {}

        pub fn go_back(&self) {}

        pub fn go_forward(&self) {}

        pub fn reload(&self) {}

        pub fn can_go_back(&self) -> bool {
            false
        }

        pub fn can_go_forward(&self) -> bool {
            false
        }

        pub fn current_url(&self) -> Option<String> {
            (!self.url.is_empty()).then(|| self.url.clone())
        }
    }
}

pub use imp::EmbeddedBrowser;

/// アドレスバー入力を URL または検索 URL に解決する純粋関数
pub fn resolve_browser_input(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(trimmed.to_string());
    }
    if is_domain_like(trimmed) {
        return Some(format!("https://{trimmed}"));
    }
    Some(format!(
        "https://www.google.com/search?q={}",
        percent_encode_query(trimmed)
    ))
}

fn is_domain_like(s: &str) -> bool {
    if s.chars().any(char::is_whitespace) || s.contains("://") {
        return false;
    }
    let authority = s.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.split_once(':').map_or(authority, |(h, _)| h);
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.contains('.')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                use std::fmt::Write;
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct FloatingBrowserTab<T = EmbeddedBrowser> {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub browser: Option<T>,
}

#[derive(Debug)]
pub struct FloatingBrowserManager<T = EmbeddedBrowser> {
    pub tabs: Vec<FloatingBrowserTab<T>>,
    pub active_idx: usize,
    next_id: u64,
}

impl<T> Default for FloatingBrowserManager<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> FloatingBrowserManager<T> {
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active_idx: 0,
            next_id: 1,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn active_tab(&self) -> Option<&FloatingBrowserTab<T>> {
        self.tabs.get(self.active_idx)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut FloatingBrowserTab<T>> {
        self.tabs.get_mut(self.active_idx)
    }

    pub fn tab_by_id_mut(&mut self, id: u64) -> Option<&mut FloatingBrowserTab<T>> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn new_tab(&mut self, url: String) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(FloatingBrowserTab {
            id,
            url,
            title: String::new(),
            can_go_back: false,
            can_go_forward: false,
            browser: None,
        });
        self.active_idx = self.tabs.len() - 1;
        id
    }

    /// ターミナルの Cmd+Click 等から URL を開く。現在のタブが空/about:blank なら再利用し、そうでなければ新規タブを開く。
    /// 戻り値は `(tab_id, reused)`。
    pub fn open_url_from_terminal(&mut self, url: String) -> (u64, bool) {
        if let Some(tab) = self.active_tab_mut()
            && is_blank_url(&tab.url)
        {
            tab.url = url;
            tab.title.clear();
            tab.can_go_back = false;
            tab.can_go_forward = false;
            return (tab.id, true);
        }
        let id = self.new_tab(url);
        (id, false)
    }

    pub fn close_tab(&mut self, idx: usize) -> Option<FloatingBrowserTab<T>> {
        if idx >= self.tabs.len() {
            return None;
        }
        let removed = self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.active_idx = 0;
        } else if idx < self.active_idx || self.active_idx >= self.tabs.len() {
            self.active_idx = self.active_idx.saturating_sub(1).min(self.tabs.len() - 1);
        }
        Some(removed)
    }

    #[cfg(test)]
    pub fn close_active_tab(&mut self) -> Option<FloatingBrowserTab<T>> {
        self.close_tab(self.active_idx)
    }

    pub fn switch_to(&mut self, idx: usize) -> bool {
        if idx < self.tabs.len() {
            self.active_idx = idx;
            true
        } else {
            false
        }
    }

    pub fn next_tab(&mut self) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }
        self.active_idx = (self.active_idx + 1) % self.tabs.len();
        true
    }

    pub fn prev_tab(&mut self) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }
        self.active_idx = (self.active_idx + self.tabs.len() - 1) % self.tabs.len();
        true
    }
}

pub fn is_blank_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.is_empty() || trimmed == HTML_URL
}

/// タブに表示するタイトルを返す（タイトル → ドメイン名 → "New Tab" の順でフォールバックし、最大文字数で省略）
pub fn tab_display_title(title: &str, url: &str, max_chars: usize) -> String {
    let raw = if !title.trim().is_empty() {
        title.trim().to_string()
    } else if !is_blank_url(url) {
        extract_domain(url).unwrap_or_else(|| url.trim().to_string())
    } else {
        "New Tab".to_string()
    };
    truncate_chars(&raw, max_chars)
}

fn extract_domain(url: &str) -> Option<String> {
    let after_scheme = url
        .trim()
        .split_once("://")
        .map_or(url.trim(), |(_, rest)| rest);
    let host_port = after_scheme.split(['/', '?', '#']).next()?;
    let host = host_port.split(':').next().unwrap_or(host_port);
    (!host.is_empty()).then(|| host.to_string())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserShortcut {
    Close,
    UnfocusUrlBar,
    FocusUrlBar,
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    Reload,
    Back,
    Forward,
}

/// フローティングブラウザ表示中の専用ショートカットを判定する純粋関数
pub fn floating_browser_shortcut(
    ev: &term_core::input::KeyEvent,
    url_focused: bool,
) -> Option<BrowserShortcut> {
    use term_core::input::{KeyCode, KeyEventKind};

    if ev.kind == KeyEventKind::Release {
        return None;
    }

    let mods = ev.mods;
    let cmd_or_ctrl = (mods.logo ^ mods.ctrl) && !mods.alt;
    let only_cmd = mods.logo && !mods.ctrl && !mods.alt;
    let only_alt = mods.alt && !mods.ctrl && !mods.logo;

    if ev.code == KeyCode::Escape && !mods.ctrl && !mods.alt && !mods.logo {
        return Some(if url_focused {
            BrowserShortcut::UnfocusUrlBar
        } else {
            BrowserShortcut::Close
        });
    }

    if (only_cmd || only_alt) && matches_char(ev, '/') {
        return Some(BrowserShortcut::FocusUrlBar);
    }

    if cmd_or_ctrl && !mods.shift && matches_char_ignore_case(ev, 'l') {
        return Some(BrowserShortcut::FocusUrlBar);
    }

    if cmd_or_ctrl && !mods.shift && matches_char_ignore_case(ev, 't') {
        return Some(BrowserShortcut::NewTab);
    }

    if cmd_or_ctrl && !mods.shift && matches_char_ignore_case(ev, 'w') {
        return Some(BrowserShortcut::CloseTab);
    }

    if mods.ctrl && !mods.logo && !mods.alt && ev.code == KeyCode::Tab {
        return Some(if mods.shift {
            BrowserShortcut::PrevTab
        } else {
            BrowserShortcut::NextTab
        });
    }

    if cmd_or_ctrl && !mods.shift && matches_char_ignore_case(ev, 'r') {
        return Some(BrowserShortcut::Reload);
    }

    if (only_cmd && !mods.shift && matches_char(ev, '['))
        || (only_alt && !mods.shift && ev.code == KeyCode::Left)
    {
        return Some(BrowserShortcut::Back);
    }

    if (only_cmd && !mods.shift && matches_char(ev, ']'))
        || (only_alt && !mods.shift && ev.code == KeyCode::Right)
    {
        return Some(BrowserShortcut::Forward);
    }

    None
}

/// WebView フォーカス中の入力は常に URL バー外なので `url_focused = false` で判定する
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn webview_key_shortcut(
    code: term_core::input::KeyCode,
    mods: term_core::input::Modifiers,
) -> Option<BrowserShortcut> {
    let ev = term_core::input::KeyEvent {
        code,
        mods,
        left_alt: mods.alt,
        unshifted: None,
        base_layout: None,
        kind: term_core::input::KeyEventKind::Press,
    };
    floating_browser_shortcut(&ev, false)
}

/// macOS の `NSEvent` (`keyCode` / `charactersIgnoringModifiers` / `modifierFlags`) をショートカットに変換する
#[cfg(any(target_os = "macos", test))]
pub fn macos_key_shortcut(
    key_code: u16,
    chars: Option<&str>,
    modifier_flags: usize,
) -> Option<BrowserShortcut> {
    use term_core::input::{KeyCode, Modifiers};
    // kVK_Tab / kVK_Escape / kVK_LeftArrow / kVK_RightArrow
    let code = match key_code {
        48 => KeyCode::Tab,
        53 => KeyCode::Escape,
        123 => KeyCode::Left,
        124 => KeyCode::Right,
        _ => KeyCode::Char(chars?.chars().next()?),
    };
    // NSEventModifierFlag{Shift,Control,Option,Command}
    let mods = Modifiers {
        shift: modifier_flags & (1 << 17) != 0,
        ctrl: modifier_flags & (1 << 18) != 0,
        alt: modifier_flags & (1 << 19) != 0,
        logo: modifier_flags & (1 << 20) != 0,
    };
    webview_key_shortcut(code, mods)
}

/// メニューバーの Edit メニューが無く WKWebView に Cmd+C 等が届かないため、
/// `firstResponder` へ送る編集アクションのセレクタ名（`copy:` 等）を判定する
#[cfg(any(target_os = "macos", test))]
pub fn macos_edit_action(
    key_code: u16,
    chars: Option<&str>,
    modifier_flags: usize,
) -> Option<&'static std::ffi::CStr> {
    // NSEventModifierFlag{Shift,Control,Option,Command}。CapsLock 等は見ない
    const SHIFT: usize = 1 << 17;
    const CTRL: usize = 1 << 18;
    const OPT: usize = 1 << 19;
    const CMD: usize = 1 << 20;
    let shift = match modifier_flags & (SHIFT | CTRL | OPT | CMD) {
        CMD => false,
        f if f == CMD | SHIFT => true,
        _ => return None,
    };
    let key = chars
        .and_then(|s| s.chars().next())
        .filter(char::is_ascii)
        .map(|c| c.to_ascii_lowercase())
        // 非 ASCII 配列（キリル文字等）は kVK_ANSI_{A,Z,X,C,V} の物理位置で判定
        .or(match key_code {
            0 => Some('a'),
            6 => Some('z'),
            7 => Some('x'),
            8 => Some('c'),
            9 => Some('v'),
            _ => None,
        })?;
    match (key, shift) {
        ('c', false) => Some(c"copy:"),
        ('v', false) => Some(c"paste:"),
        ('x', false) => Some(c"cut:"),
        ('a', false) => Some(c"selectAll:"),
        ('z', false) => Some(c"undo:"),
        ('z', true) => Some(c"redo:"),
        _ => None,
    }
}

/// WebView 内 keydown を通知する IPC ペイロード (`{key, ctrl, alt, shift, meta}`) をショートカットに変換する
#[cfg(any(target_os = "windows", test))]
pub fn ipc_key_shortcut(payload: &str) -> Option<BrowserShortcut> {
    use term_core::input::{KeyCode, Modifiers};

    #[derive(serde::Deserialize)]
    struct KeyPayload {
        key: String,
        ctrl: bool,
        alt: bool,
        shift: bool,
        meta: bool,
    }

    let p: KeyPayload = serde_json::from_str(payload).ok()?;
    let code = match p.key.as_str() {
        "Tab" => KeyCode::Tab,
        "Escape" => KeyCode::Escape,
        "ArrowLeft" => KeyCode::Left,
        "ArrowRight" => KeyCode::Right,
        key => {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => KeyCode::Char(c),
                _ => return None,
            }
        }
    };
    let mods = Modifiers {
        ctrl: p.ctrl,
        alt: p.alt,
        shift: p.shift,
        logo: p.meta,
    };
    webview_key_shortcut(code, mods)
}

fn matches_char(ev: &term_core::input::KeyEvent, target: char) -> bool {
    matches!(ev.code, term_core::input::KeyCode::Char(c) if c == target)
        || ev.unshifted == Some(target)
        || ev.base_layout == Some(target)
}

fn matches_char_ignore_case(ev: &term_core::input::KeyEvent, target: char) -> bool {
    let lower = target.to_ascii_lowercase();
    matches!(ev.code, term_core::input::KeyCode::Char(c) if c.to_ascii_lowercase() == lower)
        || ev
            .unshifted
            .is_some_and(|c| c.to_ascii_lowercase() == lower)
        || ev
            .base_layout
            .is_some_and(|c| c.to_ascii_lowercase() == lower)
}

#[cfg(test)]
mod tests {
    use super::{
        BrowserShortcut, FloatingBrowserManager, floating_browser_shortcut, resolve_browser_input,
        tab_display_title,
    };
    use term_core::input::{KeyCode, KeyEvent, KeyEventKind, Modifiers};

    fn key_ev(code: KeyCode, mods: Modifiers) -> KeyEvent {
        KeyEvent {
            code,
            mods,
            left_alt: mods.alt,
            unshifted: None,
            base_layout: None,
            kind: KeyEventKind::Press,
        }
    }

    #[test]
    fn resolve_browser_input_handles_urls_domains_and_search_queries() {
        assert_eq!(resolve_browser_input("   "), None);
        assert_eq!(
            resolve_browser_input("https://example.com/path?a=1"),
            Some("https://example.com/path?a=1".to_string())
        );
        assert_eq!(
            resolve_browser_input("http://localhost:3000"),
            Some("http://localhost:3000".to_string())
        );
        assert_eq!(
            resolve_browser_input("github.com/rust-lang"),
            Some("https://github.com/rust-lang".to_string())
        );
        assert_eq!(
            resolve_browser_input("  docs.rs/egui  "),
            Some("https://docs.rs/egui".to_string())
        );
        assert_eq!(
            resolve_browser_input("rust async trait"),
            Some("https://www.google.com/search?q=rust%20async%20trait".to_string())
        );
        assert_eq!(
            resolve_browser_input("c++"),
            Some("https://www.google.com/search?q=c%2B%2B".to_string())
        );
        assert_eq!(
            resolve_browser_input("日本語 検索"),
            Some(
                "https://www.google.com/search?q=%E6%97%A5%E6%9C%AC%E8%AA%9E%20%E6%A4%9C%E7%B4%A2"
                    .to_string()
            )
        );
    }

    #[test]
    fn floating_browser_manager_adds_switches_and_closes_tabs() {
        let mut mgr: FloatingBrowserManager<()> = FloatingBrowserManager::new();
        assert!(mgr.is_empty());

        let id1 = mgr.new_tab("https://example.com".to_string());
        let id2 = mgr.new_tab("https://github.com".to_string());
        let id3 = mgr.new_tab("https://docs.rs".to_string());
        assert_eq!(mgr.len(), 3);
        assert_eq!(mgr.active_idx, 2);
        assert_eq!(mgr.active_tab().unwrap().id, id3);

        assert!(mgr.next_tab());
        assert_eq!(mgr.active_idx, 0);
        assert_eq!(mgr.active_tab().unwrap().id, id1);

        assert!(mgr.prev_tab());
        assert_eq!(mgr.active_idx, 2);
        assert_eq!(mgr.active_tab().unwrap().id, id3);

        assert!(mgr.switch_to(1));
        assert_eq!(mgr.active_tab().unwrap().id, id2);

        // 先頭タブを閉じると active_idx がずれない
        mgr.close_tab(0);
        assert_eq!(mgr.len(), 2);
        assert_eq!(mgr.active_tab().unwrap().id, id2);

        // 残りをすべて閉じると空になる
        mgr.close_active_tab();
        assert_eq!(mgr.len(), 1);
        mgr.close_active_tab();
        assert!(mgr.is_empty());
    }

    #[test]
    fn floating_browser_manager_reuses_blank_tab_on_terminal_open() {
        let mut mgr: FloatingBrowserManager<()> = FloatingBrowserManager::new();
        let blank_id = mgr.new_tab("about:blank".to_string());
        let (opened_id, reused) = mgr.open_url_from_terminal("https://rust-lang.org".to_string());
        assert!(reused);
        assert_eq!(opened_id, blank_id);
        assert_eq!(mgr.len(), 1);
        assert_eq!(mgr.active_tab().unwrap().url, "https://rust-lang.org");

        let (second_id, reused2) = mgr.open_url_from_terminal("https://crates.io".to_string());
        assert!(!reused2);
        assert_ne!(second_id, blank_id);
        assert_eq!(mgr.len(), 2);
        assert_eq!(mgr.active_idx, 1);
    }

    #[test]
    fn tab_display_title_falls_back_to_domain_and_truncates() {
        assert_eq!(
            tab_display_title("Rust Programming", "https://rust-lang.org", 20),
            "Rust Programming"
        );
        assert_eq!(
            tab_display_title("", "https://github.com/rust-lang/rust", 20),
            "github.com"
        );
        assert_eq!(tab_display_title("", "about:blank", 20), "New Tab");
        assert_eq!(tab_display_title("", "", 20), "New Tab");
        assert_eq!(
            tab_display_title(
                "日本語のとても長いページタイトルです",
                "https://example.com",
                8
            ),
            "日本語のとても…"
        );
    }

    fn mods(ctrl: bool, alt: bool, shift: bool, logo: bool) -> Modifiers {
        Modifiers {
            ctrl,
            alt,
            shift,
            logo,
        }
    }

    #[test]
    fn floating_browser_shortcuts_cover_navigation_tabs_focus_and_close() {
        let none = mods(false, false, false, false);
        let cmd = mods(false, false, false, true);
        let ctrl = mods(true, false, false, false);
        let alt = mods(false, true, false, false);
        let ctrl_shift = mods(true, false, true, false);

        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Escape, none), true),
            Some(BrowserShortcut::UnfocusUrlBar)
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Escape, none), false),
            Some(BrowserShortcut::Close)
        );

        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Char('/'), cmd), false),
            Some(BrowserShortcut::FocusUrlBar)
        );
        // macOS Option+/ produces '÷' with unshifted '/'
        let mut opt_slash = key_ev(KeyCode::Char('÷'), alt);
        opt_slash.unshifted = Some('/');
        assert_eq!(
            floating_browser_shortcut(&opt_slash, false),
            Some(BrowserShortcut::FocusUrlBar)
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Char('l'), cmd), false),
            Some(BrowserShortcut::FocusUrlBar)
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Char('l'), ctrl), false),
            Some(BrowserShortcut::FocusUrlBar)
        );

        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Char('t'), cmd), false),
            Some(BrowserShortcut::NewTab)
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Char('w'), ctrl), false),
            Some(BrowserShortcut::CloseTab)
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Tab, ctrl), false),
            Some(BrowserShortcut::NextTab)
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Tab, ctrl_shift), false),
            Some(BrowserShortcut::PrevTab)
        );

        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Char('r'), cmd), false),
            Some(BrowserShortcut::Reload)
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Char('['), cmd), false),
            Some(BrowserShortcut::Back)
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Left, alt), false),
            Some(BrowserShortcut::Back)
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Char(']'), cmd), false),
            Some(BrowserShortcut::Forward)
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Right, alt), false),
            Some(BrowserShortcut::Forward)
        );

        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Char('a'), none), false),
            None
        );
        assert_eq!(
            floating_browser_shortcut(&key_ev(KeyCode::Char('c'), ctrl), false),
            None
        );
    }

    #[test]
    fn macos_key_shortcut_maps_native_keydown_to_shortcuts() {
        use super::macos_key_shortcut;
        const SHIFT: usize = 1 << 17;
        const CTRL: usize = 1 << 18;
        const OPT: usize = 1 << 19;
        const CMD: usize = 1 << 20;
        // 矢印キーに付く NumericPad / Function、CapsLock は無視される
        const ARROW: usize = (1 << 21) | (1 << 23);
        const CAPS: usize = 1 << 16;

        let cases: &[(u16, Option<&str>, usize, Option<BrowserShortcut>)] = &[
            (48, Some("\t"), CTRL, Some(BrowserShortcut::NextTab)),
            (48, Some("\t"), CTRL | SHIFT, Some(BrowserShortcut::PrevTab)),
            (44, Some("/"), CMD, Some(BrowserShortcut::FocusUrlBar)),
            (44, Some("/"), OPT, Some(BrowserShortcut::FocusUrlBar)),
            (37, Some("l"), CMD, Some(BrowserShortcut::FocusUrlBar)),
            (
                37,
                Some("l"),
                CTRL | CAPS,
                Some(BrowserShortcut::FocusUrlBar),
            ),
            (17, Some("t"), CMD, Some(BrowserShortcut::NewTab)),
            (17, Some("t"), CTRL, Some(BrowserShortcut::NewTab)),
            (13, Some("w"), CMD, Some(BrowserShortcut::CloseTab)),
            (13, Some("w"), CTRL, Some(BrowserShortcut::CloseTab)),
            (15, Some("r"), CMD, Some(BrowserShortcut::Reload)),
            (15, Some("r"), CTRL, Some(BrowserShortcut::Reload)),
            (33, Some("["), CMD, Some(BrowserShortcut::Back)),
            (30, Some("]"), CMD, Some(BrowserShortcut::Forward)),
            (
                123,
                Some("\u{f702}"),
                OPT | ARROW,
                Some(BrowserShortcut::Back),
            ),
            (
                124,
                Some("\u{f703}"),
                OPT | ARROW,
                Some(BrowserShortcut::Forward),
            ),
            (53, Some("\u{1b}"), 0, Some(BrowserShortcut::Close)),
            // WebView にそのまま渡すべき通常入力
            (0, Some("a"), 0, None),
            (8, Some("c"), CMD, None),
            (9, Some("v"), CMD, None),
            (37, Some("l"), 0, None),
            (48, Some("\t"), 0, None),
            (123, Some("\u{f702}"), ARROW, None),
            (53, Some("\u{1b}"), CMD, None),
            (0, None, CMD, None),
        ];
        for &(key_code, chars, flags, expected) in cases {
            assert_eq!(
                macos_key_shortcut(key_code, chars, flags),
                expected,
                "key_code={key_code} chars={chars:?} flags={flags:#x}"
            );
        }
    }

    #[test]
    fn macos_edit_action_maps_cmd_keys_to_responder_selectors() {
        use super::{macos_edit_action, macos_key_shortcut};
        const SHIFT: usize = 1 << 17;
        const CTRL: usize = 1 << 18;
        const OPT: usize = 1 << 19;
        const CMD: usize = 1 << 20;
        const CAPS: usize = 1 << 16;

        let cases: &[(u16, Option<&str>, usize, Option<&std::ffi::CStr>)] = &[
            (8, Some("c"), CMD, Some(c"copy:")),
            (9, Some("v"), CMD, Some(c"paste:")),
            (7, Some("x"), CMD, Some(c"cut:")),
            (0, Some("a"), CMD, Some(c"selectAll:")),
            (6, Some("z"), CMD, Some(c"undo:")),
            (6, Some("Z"), CMD | SHIFT, Some(c"redo:")),
            (8, Some("c"), CMD | CAPS, Some(c"copy:")),
            (8, Some("C"), CMD | CAPS, Some(c"copy:")),
            // 非 ASCII 配列では物理キー位置で判定する
            (8, Some("с"), CMD, Some(c"copy:")),
            (8, None, CMD, Some(c"copy:")),
            // Ctrl / Option 併用・修飾なし・Shift 付き（z 以外）は対象外
            (8, Some("c"), CMD | CTRL, None),
            (9, Some("v"), CMD | OPT, None),
            (8, Some("c"), CTRL, None),
            (8, Some("c"), 0, None),
            (9, Some("V"), CMD | SHIFT, None),
            (6, Some("z"), 0, None),
            // ブラウザショートカットのキーは編集アクションにしない
            (17, Some("t"), CMD, None),
            (13, Some("w"), CMD, None),
            (37, Some("l"), CMD, None),
            (44, Some("/"), CMD, None),
        ];
        for &(key_code, chars, flags, expected) in cases {
            assert_eq!(
                macos_edit_action(key_code, chars, flags),
                expected,
                "key_code={key_code} chars={chars:?} flags={flags:#x}"
            );
            if expected.is_some() {
                assert_eq!(macos_key_shortcut(key_code, chars, flags), None);
            }
        }
    }

    #[test]
    fn ipc_key_shortcut_parses_keydown_payload() {
        use super::ipc_key_shortcut;
        let p = |key: &str, ctrl: bool, alt: bool, shift: bool, meta: bool| {
            format!(r#"{{"key":"{key}","ctrl":{ctrl},"alt":{alt},"shift":{shift},"meta":{meta}}}"#)
        };
        let cases = [
            (
                p("Tab", true, false, false, false),
                Some(BrowserShortcut::NextTab),
            ),
            (
                p("Tab", true, false, true, false),
                Some(BrowserShortcut::PrevTab),
            ),
            (
                p("/", false, true, false, false),
                Some(BrowserShortcut::FocusUrlBar),
            ),
            (
                p("/", false, false, false, true),
                Some(BrowserShortcut::FocusUrlBar),
            ),
            (
                p("l", true, false, false, false),
                Some(BrowserShortcut::FocusUrlBar),
            ),
            (
                p("L", true, false, false, false),
                Some(BrowserShortcut::FocusUrlBar),
            ),
            (
                p("t", true, false, false, false),
                Some(BrowserShortcut::NewTab),
            ),
            (
                p("w", true, false, false, false),
                Some(BrowserShortcut::CloseTab),
            ),
            (
                p("r", true, false, false, false),
                Some(BrowserShortcut::Reload),
            ),
            (
                p("[", false, false, false, true),
                Some(BrowserShortcut::Back),
            ),
            (
                p("]", false, false, false, true),
                Some(BrowserShortcut::Forward),
            ),
            (
                p("ArrowLeft", false, true, false, false),
                Some(BrowserShortcut::Back),
            ),
            (
                p("ArrowRight", false, true, false, false),
                Some(BrowserShortcut::Forward),
            ),
            (
                p("Escape", false, false, false, false),
                Some(BrowserShortcut::Close),
            ),
            (p("a", false, false, false, false), None),
            (p("c", true, false, false, false), None),
            (p("ArrowLeft", false, false, false, false), None),
            (p("Enter", true, false, false, false), None),
            (r#"{"key":"t"}"#.to_string(), None),
            ("not json".to_string(), None),
        ];
        for (payload, expected) in cases {
            assert_eq!(ipc_key_shortcut(&payload), expected, "payload={payload}");
        }
    }
}
