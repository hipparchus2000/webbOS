//! WebbOS Browser Engine
//!
//! A lightweight web browser engine for WebbOS.
//! Supports HTML, CSS, JavaScript, and WebAssembly.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use alloc::sync::Arc;
use spin::Mutex;
use lazy_static::lazy_static;

pub mod html;
pub mod css;
pub mod js;
pub mod regex;
pub mod wasm;
pub mod layout;
pub mod render;
pub mod image;
pub mod vp8;
pub mod webm;
pub mod imdct_fft;
pub mod opus;
pub mod opus_range;
pub mod opus_celt_energy;
pub mod opus_celt_alloc;
pub mod opus_celt_rate;
pub mod opus_celt_pvq;
pub mod opus_celt_synth;
pub mod opus_silk;
pub mod opus_silk_synth;
pub mod opus_hybrid;
pub mod vorbis;
pub mod video;

use crate::println;

/// Browser configuration
pub struct BrowserConfig {
    /// User agent string
    pub user_agent: String,
    /// JavaScript enabled
    pub js_enabled: bool,
    /// WebAssembly enabled
    pub wasm_enabled: bool,
    /// Images enabled
    pub images_enabled: bool,
    /// CSS enabled
    pub css_enabled: bool,
    /// Default viewport width
    pub viewport_width: u32,
    /// Default viewport height
    pub viewport_height: u32,
}

impl BrowserConfig {
    /// Create default browser configuration
    pub fn default() -> Self {
        Self {
            user_agent: String::from("WebbOS/1.0 Browser"),
            js_enabled: true,
            wasm_enabled: true,
            images_enabled: true,
            css_enabled: true,
            viewport_width: 1024,
            viewport_height: 768,
        }
    }
}

/// Stage 76: one animated <img> (GIF/WebP) on the current
/// page. Frames are pre-composited by image::decode_animation;
/// poll_timers swaps the element's image when a frame comes
/// due and re-renders.
pub struct AnimState {
    /// DOM path of the <img> element.
    path: String,
    frames: Vec<Arc<image::Image>>,
    durations_ms: Vec<u32>,
    current: usize,
    /// Tick (1 ms) at which the next frame is due.
    next_due: u64,
    /// Loops remaining after the current one; None = forever.
    /// A loop_count of 0 in the file means forever; a finite
    /// count N plays the sequence N times in total, then
    /// stops on the last frame.
    loops_left: Option<u32>,
    finished: bool,
}

/// One <video> element on the current page (WebM/VP8).
/// The player's current key frame is mirrored into the
/// element's `image` slot, so layout/render treat it like
/// any replaced element; poll_timers advances playback.
pub struct VideoState {
    path: String,
    src: String,
    player: video::VideoPlayer,
    controls: bool,
}

/// Browser instance
pub struct Browser {
    /// Browser configuration
    pub config: BrowserConfig,
    /// Current document (shared with the JS context, so scripts
    /// mutate the live DOM by reference).
    pub document: Option<Arc<Mutex<html::Document>>>,
    /// JavaScript context for the current page, created on navigate
    /// and shared across all <script> blocks in order (TK-22), so
    /// functions and globals survive between scripts.
    pub js: Option<js::JsContext>,
    /// Current URL
    pub current_url: String,
    /// Page title
    pub title: String,
    /// TK2-06: vertical scroll offset of the rendered page, in px.
    /// The page framebuffer is viewport-sized, so content below the
    /// viewport is never rendered until a scroll re-renders the tree
    /// shifted up by this amount (see render()). Reset on navigate.
    pub scroll_y: f32,
    /// Render context
    pub render_context: render::RenderContext,
    /// Stage 76: animated images on the current page.
    pub animations: Vec<AnimState>,
    /// <video> players on the current page (max 2).
    pub videos: Vec<VideoState>,
    /// Slice 8: DOM path of the video owning the
    /// non-blocking audio sink (first playing Opus
    /// video; one sink, so a second video stays
    /// silent), the player audio_generation the sink
    /// was started for, frames the sink would not
    /// accept yet, last audio log tick, and whether
    /// sink start failed for this generation (no
    /// per-tick retry spam; retried on next
    /// play/seek).
    video_audio_owner: Option<String>,
    video_audio_generation: u64,
    video_audio_pending: Vec<i16>,
    video_audio_log_tick: u64,
    video_audio_failed: bool,
    /// Last seek-bar repaint tick (throttled: layout +
    /// render every tick starves audio feeding).
    video_repaint_tick: u64,
    /// Stage 77: decoded-image budget spent on this page
    /// (count + pixels), shared by the initial load and the
    /// post-load sweep for JS-added images so a timer cannot
    /// grow the page past the caps one img at a time.
    img_count: usize,
    img_pixels: usize,
    /// content: url(...) texts already attempted on this
    /// page (successes live in Document::fetched_images).
    content_img_attempted: Vec<String>,
    /// Stage 76 screen-reader focus index into a11y_items().
    pub a11y_focus: Option<usize>,
    /// Slice C (input/events): DOM path of the focused element
    /// (document.activeElement backing store), caret/selection
    /// in chars within its value/text, and whether the value
    /// changed since focus (for the `change` event).
    pub focus_path: Option<String>,
    caret: usize,
    sel_anchor: Option<usize>,
    edit_dirty: bool,
    hover_path: Option<String>,
    /// (path, button, x, y) of the current pointer press.
    pressed: Option<(String, u8, f32, f32)>,
    mouse_buttons: u8,
    mouse_pos: (f32, f32),
    /// (path, tick, detail) of the last click, for dblclick.
    last_click: Option<(String, u64, u32)>,
    /// Fullscreen present mode (element.requestFullscreen).
    pub fullscreen: bool,
    fullscreen_path: Option<String>,
    /// Page framebuffer changed since the desktop last drew it.
    page_dirty: bool,
    undo_stack: Vec<(String, String, String, usize, usize)>,
    redo_stack: Vec<(String, String, String, usize, usize)>,
    drag_path: Option<String>,
    dragging: bool,
    in_scroll_event: bool,
    request_depth: usize,
    /// OOM slice 2: DOM-structure signature at the last full
    /// hook install / image sweep. Typing mutates text, not
    /// structure, so the per-keystroke sweeps over every
    /// element (and every stylesheet's url()s) are skipped
    /// while the signature is unchanged. 0 = never installed.
    hooks_sig: u64,
    images_sig: u64,
    /// OOM slice 2: layout/render coalescing. While depth > 0
    /// (one key press: keydown/keypress/beforeinput/input,
    /// each of which used to lay out and render the whole
    /// page), requests only set the pending flag; the
    /// outermost scope flushes once.
    layout_defer_depth: usize,
    layout_pending: bool,
    /// Layout generation + scroll at the last sync_rects, so
    /// caret-only renders do not rewrite every element's
    /// rect properties.
    layout_gen: u64,
    rects_synced: (u64, u32),
}

/// One screen-reader stop on the page (Stage 76): role + spoken
/// text + DOM path (for the focus outline / Enter activation).
#[derive(Debug, Clone)]
pub struct A11yItem {
    pub role: &'static str,
    pub text: String,
    pub dom_path: String,
    /// Enter activates this item (link/button).
    pub activatable: bool,
}

static HEAP_WARNED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Toast once per warn-level crossing (reset when the heap
/// recovers to Ok, checked on navigate and in poll_timers).
fn warn_heap_pressure_once() {
    if !HEAP_WARNED.swap(true, core::sync::atomic::Ordering::Relaxed) {
        println!(
            "[browser] heap at warn watermark (free {} KB, largest free {} KB)",
            crate::mm::allocator::free_heap() / 1024,
            crate::mm::allocator::largest_free_block() / 1024
        );
        crate::bundle2::notify::post(
            "Browser",
            "Memory running low",
            "Save your work soon. Closing apps will free memory.",
        );
    }
}

impl Browser {
    /// Create new browser instance
    pub fn new() -> Self {
        let config = BrowserConfig::default();
        let mut render_context = render::RenderContext::new();
        // TK2-27: allocate the page framebuffer eagerly, here at
        // browser init (boot time), instead of on the first render.
        // The first navigation used to pay ~1 s for this 3 MB
        // allocation (heap page faults under QEMU/TCG), so the old
        // page stayed visible for 2.5–5 s after Go while the new one
        // was being built. The peak heap use is unchanged — the
        // framebuffer is kept for the browser's lifetime either way —
        // the cost just moves to boot, where nobody is waiting on a
        // navigation. The allocation is fallible (see
        // init_framebuffer): if the heap cannot take it yet, render()
        // retries lazily exactly as before.
        render_context.init_framebuffer(config.viewport_width, config.viewport_height);
        Self {
            config,
            document: None,
            js: None,
            current_url: String::new(),
            title: String::from("New Tab"),
            scroll_y: 0.0,
            render_context,
            animations: Vec::new(),
            videos: Vec::new(),
            video_audio_owner: None,
            video_audio_generation: 0,
            video_audio_pending: Vec::new(),
            video_audio_log_tick: 0,
            video_audio_failed: false,
            video_repaint_tick: 0,
            img_count: 0,
            img_pixels: 0,
            content_img_attempted: Vec::new(),
            a11y_focus: None,
            focus_path: None,
            caret: 0,
            sel_anchor: None,
            edit_dirty: false,
            hover_path: None,
            pressed: None,
            mouse_buttons: 0,
            mouse_pos: (0.0, 0.0),
            last_click: None,
            fullscreen: false,
            fullscreen_path: None,
            page_dirty: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            drag_path: None,
            dragging: false,
            in_scroll_event: false,
            request_depth: 0,
            hooks_sig: 0,
            images_sig: 0,
            layout_defer_depth: 0,
            layout_pending: false,
            layout_gen: 0,
            rects_synced: (0, 0),
        }
    }

    /// Navigate to URL
    pub fn navigate(&mut self, url: &str) -> Result<(), BrowserError> {
        println!("[browser] Navigating to: {}", url);
        // OOM slice 5 watermark gate. At refuse level, first
        // tear down the current page's JS and re-check:
        // navigating away is the recovery path and the old
        // page is usually the hog. Only if the heap is still
        // below the watermark do we refuse the load, leaving
        // the current document on screen (its JS is gone, so
        // it is a static shell — better than a panic that
        // loses everything). At warn level, toast once per
        // crossing and carry on.
        match crate::mm::heap_pressure() {
            crate::mm::HeapPressure::Refuse => {
                if let Some(js) = self.js.as_mut() {
                    let cleared = js.teardown();
                    println!(
                        "[browser] navigate: heap at refuse watermark, JS teardown cleared {} nodes, heap used {} KB",
                        cleared,
                        crate::mm::allocator::used_heap() / 1024
                    );
                    self.js = None;
                }
                if crate::mm::heap_pressure() == crate::mm::HeapPressure::Refuse {
                    println!(
                        "[browser] navigate refused: heap below watermark (free {} KB, largest free {} KB)",
                        crate::mm::allocator::free_heap() / 1024,
                        crate::mm::allocator::largest_free_block() / 1024
                    );
                    crate::bundle2::notify::post(
                        "Browser",
                        "Memory nearly full",
                        "New page not loaded. Save your work and close apps to free memory.",
                    );
                    return Err(BrowserError::OutOfMemory);
                }
            }
            crate::mm::HeapPressure::Warn => {
                warn_heap_pressure_once();
            }
            crate::mm::HeapPressure::Ok => {
                HEAP_WARNED.store(false, core::sync::atomic::Ordering::Relaxed);
                crate::mm::ensure_emergency_reserve();
            }
        }
        // TK2-06: a new page starts at the top.
        self.scroll_y = 0.0;
        self.render_context.scroll_y = 0.0;
        self.a11y_focus = None;
        self.render_context.focus_path = None;
        self.focus_path = None;
        self.caret = 0;
        self.sel_anchor = None;
        self.edit_dirty = false;
        self.hover_path = None;
        self.pressed = None;
        self.last_click = None;
        self.fullscreen = false;
        self.fullscreen_path = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.hooks_sig = 0;
        self.images_sig = 0;
        self.drag_path = None;
        self.dragging = false;
        
        // Parse URL
        let parsed_url = Url::parse(url)?;
        
        // Fetch resource. Stage 74: a navigation from the
        // address bar / history has no initiator page (there
        // is no link-click or form navigation in this engine
        // yet), so it is a first-party top-level context for
        // SameSite; a cross-site redirect hop rewrites that
        // inside the HTTP client.
        let content = self.fetch_ctx(&parsed_url, None, true)?;
        println!("[browser] navigate: fetched {} bytes", content.len());

        // The fetch succeeded and this is an HTML page: record it
        // now — execute_scripts() resolves relative <script src>
        // URLs against it (TK2-21). It used to be set only at the
        // end, after the scripts had already run.
        if parsed_url.content_type() == ContentType::Html {
            self.current_url = String::from(url);
        }
        
        // Parse based on content type
        match parsed_url.content_type() {
            ContentType::Html => {
                println!("[browser] navigate: parsing HTML...");
                // Free the old page (document, layout tree, JS
                // context) before parsing the new one: the heap is
                // tight once the 3MB page framebuffer is allocated
                // (~600KB free after hello.html), and the new parse
                // + JS engine + new layout must fit in it. The fetch
                // already succeeded, so a failure from here is a
                // failed navigation, not a lost page.
                // OOM slice 3: break the old page's JS cycles
                // before dropping the context, or they leak
                // (~11 MB per writer navigation measured).
                if let Some(js) = self.js.as_mut() {
                    let cleared = js.teardown();
                    println!(
                        "[browser] navigate: JS teardown cleared {} nodes, heap used {} KB",
                        cleared,
                        crate::mm::allocator::used_heap() / 1024
                    );
                }
                self.document = None;
                self.render_context.layout_tree = None;
                self.js = None;
                self.animations.clear();
                self.videos.clear();
                if self.video_audio_owner.is_some() {
                    crate::drivers::audio::stream_stop();
                    self.video_audio_owner = None;
                    self.video_audio_pending.clear();
                }
                self.img_count = 0;
                self.img_pixels = 0;
                layout::clear_background_images();
                self.content_img_attempted.clear();
                let document = html::parse(&content)?;
                println!("[browser] navigate: parsed OK");
                let document = Arc::new(Mutex::new(document));
                self.document = Some(document.clone());
                // Fresh JS context per page, sharing the document.
                self.js = Some(js::JsContext::with_dom(document));
                // Stage 61 (fetch/XHR): the page URL is the base
                // for relative fetch() / XHR URLs.
                if let Some(js) = self.js.as_mut() {
                    js.set_base_url(url);
                    // Store identity is verified against the
                    // installed code hash, not the page's say-so.
                    let hash = crate::crypto::sha256::hash(&content);
                    let mut hex = String::new();
                    for b in hash {
                        hex.push_str(&alloc::format!("{:02x}", b));
                    }
                    js.set_principal(
                        crate::platform::permissions::principal_for_url_with_hash(url, &hex),
                    );
                    js.viewport_width = self.config.viewport_width as f64;
                    js.viewport_height = self.config.viewport_height as f64;
                }
                
                // Apply CSS if enabled
                if self.config.css_enabled {
                    println!("[browser] navigate: applying stylesheets...");
                    self.apply_stylesheets()?;
                    println!("[browser] navigate: stylesheets OK");
                }
                
                // Slice C: install input/event hooks (focus,
                // requestFullscreen, activeElement, innerWidth,
                // dispatch machinery) before page scripts run,
                // so load-time calls work.
                self.install_hooks();
                // Fetch <iframe src> documents before scripts
                // run, so contentDocument is populated when
                // page script first reads it.
                self.load_iframes();
                // Execute JavaScript if enabled
                if self.config.js_enabled {
                    println!("[browser] navigate: executing scripts...");
                    self.execute_scripts()?;
                    println!("[browser] navigate: scripts OK");
                }
                
                // Stage 72/77: fetch + decode <img> images
                // (after scripts, so script-added imgs are
                // included; imgs added later by timers/clicks
                // or with a JS-changed src are swept up by
                // load_new_images from poll_timers / click
                // dispatch, animation registration included).
                if self.config.images_enabled {
                    self.load_new_images();
                }
                self.load_new_videos();
                // Iframes scripts added get their documents too.
                self.load_iframes();
                // Elements scripts created need hooks too, and
                // the window title follows <title>.
                self.install_hooks();
                self.sync_title();

                // Layout and render
                println!("[browser] navigate: layout...");
                self.layout()?;
                println!("[browser] navigate: layout OK, rendering...");
                self.render()?;
                println!("[browser] navigate: render OK");
            }
            ContentType::Css => {
                // CSS file - not a document
            }
            ContentType::JavaScript => {
                // JS file - execute it
                if self.config.js_enabled {
                    js::execute(&content)?;
                }
            }
            ContentType::Wasm => {
                // WebAssembly module
                if self.config.wasm_enabled {
                    wasm::load(&content)?;
                }
            }
            _ => {
                return Err(BrowserError::UnsupportedContentType);
            }
        }

        // Non-HTML navigations (CSS / JS / WASM) land here; HTML
        // set current_url earlier (TK2-21, above).
        self.current_url = String::from(url);
        Ok(())
    }

    /// Fetch a subresource (<script src>, <img>) for the
    /// current page: Stage 74 SameSite context is the page
    /// URL as initiator, not top-level.
    fn fetch(&self, url: &Url) -> Result<Vec<u8>, BrowserError> {
        let initiator = if self.current_url.is_empty() {
            None
        } else {
            Some(self.current_url.as_str())
        };
        self.fetch_ctx(url, initiator, false)
    }

    fn fetch_ctx(
        &self,
        url: &Url,
        initiator: Option<&str>,
        top_level: bool,
    ) -> Result<Vec<u8>, BrowserError> {
        match url.scheme.as_str() {
            "http" => self.fetch_http(url, false, initiator, top_level),
            "https" => self.fetch_http(url, true, initiator, top_level),
            "file" => self.fetch_file(url, top_level),
            _ => Err(BrowserError::UnsupportedProtocol),
        }
    }

    fn page_principal(&self) -> crate::platform::permissions::Principal {
        if let Some(js) = &self.js {
            return js.principal.clone();
        }
        crate::platform::permissions::principal_for_url(&self.current_url)
    }

    /// Fetch via HTTP/HTTPS using the kernel's HTTP client.
    ///
    /// The old version was a placeholder returning an empty page, so the
    /// browser could never load anything from the network.
    fn fetch_http(&self, url: &Url, tls: bool, initiator: Option<&str>, top_level: bool) -> Result<Vec<u8>, BrowserError> {
        // Stage 62: https now goes through the real TLS 1.3 client
        // (net::http::get -> request_https). The old code rejected
        // https here even after TLS landed in fetch()/XHR, so the
        // desktop browser could not navigate to an https: URL at all.
        // A TLS failure is a NetworkError, never a silent downgrade.
        let scheme = if tls { "https" } else { "http" };

        // Bring the network up if it isn't (DHCP, blocks up to ~10s).
        if !crate::net::get_config().is_configured() {
            println!("[browser] No IP yet, starting DHCP...");
            if !crate::net::dhcp::start_dhcp() {
                println!("[browser] DHCP failed");
                return Err(BrowserError::NetworkError);
            }
        }

        let mut full = if (tls && (url.port == 443 || url.port == 0))
            || (!tls && (url.port == 80 || url.port == 0))
        {
            alloc::format!("{}://{}{}", scheme, url.host, url.path)
        } else {
            alloc::format!("{}://{}:{}{}", scheme, url.host, url.port, url.path)
        };
        if !url.query.is_empty() {
            full = alloc::format!("{}?{}", full, url.query);
        }

        // Stage 74: build the request explicitly so the
        // SameSite context (initiator / top-level) travels
        // with it; http::get would default to a typed
        // navigation.
        let principal = if top_level {
            crate::platform::permissions::principal_for_url(&full)
        } else {
            self.page_principal()
        };
        let request = crate::net::http::Request::get(&full).map(|mut r| {
            r.initiator = initiator.map(String::from);
            r.top_level = top_level;
            r.principal = Some(principal);
            r.user_navigation = top_level;
            r
        });
        match request.and_then(|r| crate::net::http::request(&r)) {
            Ok(resp) => {
                // TK-20: an HTTP error status is a failure, not a page.
                // fetch_http used to return Ok(resp.body) for ANY status,
                // so the desktop browser rendered a 404 body exactly as
                // if it were the real page. Now the caller gets an error
                // and the old page / welcome screen stays up. (The
                // serial `fetch` command shows the status itself and is
                // unchanged; net::http::get is unchanged too.)
                if resp.status >= 400 {
                    println!("[browser] HTTP GET {} -> {} ({} bytes): error status, not rendering", full, resp.status, resp.body.len());
                    return Err(BrowserError::HttpStatus);
                }
                println!("[browser] HTTP GET {} -> {} ({} bytes)", full, resp.status, resp.body.len());
                Ok(resp.body)
            }
            Err(e) => {
                println!("[browser] HTTP GET {} failed: {:?}", full, e);
                Err(BrowserError::NetworkError)
            }
        }
    }

    /// Fetch local file from the boot disk (FAT32).
    /// `file:///hello.html` reads /hello.html; `file://hello.html`
    /// (host used as the name) is also accepted.
    fn fetch_file(&self, url: &Url, top_level: bool) -> Result<Vec<u8>, BrowserError> {
        let path = if url.path.is_empty() || url.path == "/" {
            // e.g. file://hello.html -> host is the file name
            if url.host.is_empty() {
                return Err(BrowserError::InvalidUrl);
            }
            alloc::format!("/{}", url.host)
        } else {
            url.path.clone()
        };
        if !top_level {
            let principal = self.page_principal();
            if let Err(e) =
                crate::platform::permissions::check_file_read(&principal, &path)
            {
                println!("[browser] fetch_file blocked: {}", e);
                return Err(BrowserError::NotFound);
            }
        }
        println!("[browser] fetch_file: {}", path);
        match crate::fs::boot_disk::read_file(&path) {
            Some(data) => {
                println!("[browser] fetch_file: {} bytes read", data.len());
                Ok(data)
            }
            None => {
                println!("[browser] fetch_file: not found: {}", path);
                Err(BrowserError::NotFound)
            }
        }
    }

    /// Apply stylesheets to document
    fn apply_stylesheets(&mut self) -> Result<(), BrowserError> {
        if let Some(ref doc) = self.document {
            css::apply_styles(&mut doc.lock())?;
        }
        Ok(())
    }

    /// Execute JavaScript in document, in order, in the page's
    /// shared context (TK-22). A failing script is logged and the
    /// next block still runs, like a real browser; the `load` event
    /// fires on `window` afterwards.
    ///
    /// TK2-21: `<script src="...">` used to be silently ignored —
    /// the parser captured `src` but this only ever ran `content`
    /// (empty for external scripts), with no fetch attempt and no
    /// log line. External scripts are now fetched (relative to the
    /// page URL in `current_url`) and run in order with the inline
    /// ones; a fetch failure is logged and the next script still
    /// runs. https: srcs fail the same way https: navigation does
    /// (no TLS in the browser fetch path yet) — loudly, not silently.
    fn execute_scripts(&mut self) -> Result<(), BrowserError> {
        let Some(doc_rc) = self.document.clone() else {
            return Ok(());
        };
        // Resolve and fetch every script body first: running a
        // script mutates the document (which would fight the borrow)
        // and fetch needs &self while the JS context needs &mut self.
        // Stage 63 (modules): keep each script's type and its URL
        // — a module script runs as a module under its own URL
        // (external: the resolved src; inline: the page URL with a
        // per-script fragment, so two inline modules do not share
        // one module record).
        let scripts: Vec<(Option<String>, Vec<u8>, bool)> = doc_rc
            .lock()
            .scripts
            .iter()
            .map(|s| (s.src.clone(), s.content.clone(), s.is_module))
            .collect();
        let mut bodies: Vec<(Vec<u8>, bool, String)> = Vec::new();
        let mut inline_n = 0usize;
        for (src, content, is_module) in &scripts {
            match src {
                Some(src) => {
                    let resolved = resolve_url(&self.current_url, src);
                    match Url::parse(&resolved).and_then(|u| self.fetch(&u)) {
                        Ok(bytes) => {
                            println!(
                                "[browser] script src fetched: {} ({} bytes)",
                                resolved,
                                bytes.len()
                            );
                            bodies.push((bytes, *is_module, resolved));
                        }
                        Err(e) => {
                            println!(
                                "[browser] script src failed: {} ({:?})",
                                resolved, e
                            );
                        }
                    }
                }
                None => {
                    let url = if *is_module {
                        inline_n += 1;
                        alloc::format!("{}#inline{}", self.current_url, inline_n)
                    } else {
                        self.current_url.clone()
                    };
                    bodies.push((content.clone(), *is_module, url));
                }
            }
        }
        let Some(ctx) = self.js.as_mut() else {
            return Ok(());
        };
        for (script, is_module, url) in &bodies {
            crate::drivers::timer::watchdog_kick();
            let t0 = crate::drivers::timer::elapsed_ms();
            println!("[browser] script run: {} bytes ({})", script.len(), url);
            if *is_module {
                if let Err(e) = ctx.run_as_module(script, url) {
                    println!("[browser] module script failed: {:?} ({})", e, url);
                }
            } else if let Err(e) = ctx.run(script) {
                println!("[browser] script failed: {:?}", e);
            }
            println!("[browser] script done: {} ms",
                     crate::drivers::timer::elapsed_ms() - t0);
            crate::drivers::timer::watchdog_kick();
        }
        let t0 = crate::drivers::timer::elapsed_ms();
        ctx.fire_load();
        println!("[browser] load handlers done: {} ms",
                 crate::drivers::timer::elapsed_ms() - t0);
        crate::drivers::timer::watchdog_kick();
        Ok(())
    }

    /// Stage 72/77: fetch and decode every <img src> that has
    /// not been attempted at its current src (PNG/JPEG/GIF/
    /// WebP; http/https/file/data: URLs), storing the decoded
    /// image on the element for layout/render and registering
    /// animations. Called once after scripts on navigate, then
    /// again after timer callbacks and click dispatch, so
    /// imgs JS adds later (or whose src JS changes) load too.
    /// Failures log, leave the alt-text fallback, and are
    /// recorded in `image_src` so they are not refetched on
    /// every sweep. Caps, shared across all sweeps of a page:
    /// 32 images, 2M decoded pixels. Returns whether any
    /// element's image changed (caller re-layouts/renders).
    /// Fetch every <iframe src> document not yet fetched at
    /// its current src, storing (body, content type) on the
    /// element for js::iframe_document. srcdoc/data:/about:
    /// are handled in the JS layer and skipped here. Caps:
    /// 8 iframes, 512 KiB each. Nested iframe scripts do not
    /// run (single JS context); the document is readable and
    /// writable from the parent, and contentWindow.postMessage
    /// delivers to listeners registered on it.
    fn load_iframes(&mut self) {
        let Some(doc_rc) = self.document.clone() else {
            return;
        };
        fn collect(elem: &html::Element, path: &str,
                   out: &mut Vec<(String, String)>)
        {
            if elem.tag == "iframe" && elem.iframe_content.is_none()
                && elem.get_attr("srcdoc").is_none()
            {
                if let Some(src) = elem.get_attr("src") {
                    let lower = src.to_ascii_lowercase();
                    if !src.is_empty() && !lower.starts_with("data:")
                        && !lower.starts_with("about:")
                    {
                        out.push((String::from(path),
                                  String::from(src)));
                    }
                }
            }
            for (i, child) in elem.children.iter().enumerate() {
                if let html::Node::Element(child_elem) = child {
                    let child_path = if path.is_empty() {
                        alloc::format!("{}", i)
                    } else {
                        alloc::format!("{}/{}", path, i)
                    };
                    collect(child_elem, &child_path, out);
                }
            }
        }
        let mut frames: Vec<(String, String)> = Vec::new();
        collect(&doc_rc.lock().root, "", &mut frames);
        for (path, src) in frames.iter().take(8) {
            let resolved = resolve_url(&self.current_url, src);
            let lower = resolved.to_ascii_lowercase();
            let content_type = if lower.ends_with(".xml") {
                "application/xml"
            } else if lower.ends_with(".xhtml")
                || lower.ends_with(".xht")
            {
                "application/xhtml+xml"
            } else {
                "text/html"
            };
            match Url::parse(&resolved).and_then(|u| self.fetch(&u)) {
                Ok(bytes) => {
                    let bytes = if bytes.len() > 512 * 1024 {
                        &bytes[..512 * 1024]
                    } else {
                        &bytes[..]
                    };
                    let body = String::from_utf8_lossy(bytes)
                        .into_owned();
                    println!("[browser] iframe fetched: {} ({} bytes, {})",
                             resolved, body.len(), content_type);
                    let mut doc = doc_rc.lock();
                    if let Some(elem) =
                        html::element_at_mut(&mut doc, path)
                    {
                        elem.iframe_content = Some((
                            body, String::from(content_type)));
                    }
                }
                Err(e) => {
                    println!("[browser] iframe fetch failed: {} ({:?})",
                             resolved, e);
                    // Record the attempt (empty body) so later
                    // sweeps do not refetch a broken src.
                    let mut doc = doc_rc.lock();
                    if let Some(elem) =
                        html::element_at_mut(&mut doc, path)
                    {
                        elem.iframe_content = Some((
                            String::new(),
                            String::from(content_type)));
                    }
                }
            }
        }
    }

    /// Fetch external CSS background/content images
    /// (url(...) in stylesheets and style attributes) the
    /// way <img> images are fetched, registering each under
    /// its written URL for layout to paint. Same caps as
    /// <img> (shared counters). Returns whether any image
    /// was newly loaded (caller re-layouts/renders).
    fn load_background_images(&mut self) -> bool {
        let Some(doc_rc) = self.document.clone() else {
            return false;
        };
        // (written url, base url) pairs, deduplicated by
        // written url (the registry key).
        let mut wanted: Vec<(String, String)> = Vec::new();
        {
            let doc = doc_rc.lock();
            for sheet in &doc.stylesheets {
                let base = match &sheet.href {
                    Some(href) => resolve_url(&self.current_url, href),
                    None => self.current_url.clone(),
                };
                for url in layout::extract_css_urls(&sheet.content) {
                    if !wanted.iter().any(|(u, _)| *u == url) {
                        wanted.push((url, base.clone()));
                    }
                }
            }
            fn scan(elem: &html::Element, base: &str,
                    wanted: &mut Vec<(String, String)>) {
                if let Some(style) = elem.get_attr("style") {
                    for url in layout::extract_css_urls(style) {
                        if !wanted.iter().any(|(u, _)| *u == url) {
                            wanted.push((url, String::from(base)));
                        }
                    }
                }
                if elem.tag == "style" {
                    for child in &elem.children {
                        if let html::Node::Text(t) = child {
                            for url in layout::extract_css_urls(t) {
                                if !wanted.iter().any(|(u, _)| *u == url) {
                                    wanted.push((url, String::from(base)));
                                }
                            }
                        }
                    }
                }
                for child in &elem.children {
                    if let html::Node::Element(e) = child {
                        scan(e, base, wanted);
                    }
                }
            }
            scan(&doc.root, &self.current_url.clone(), &mut wanted);
        }
        let mut changed = false;
        for (written, base) in wanted {
            if layout::background_image_attempted(&written) {
                continue;
            }
            // @font-face and media sources are not images;
            // do not fetch them as such (and do not record
            // an attempt, so a later real use still loads).
            let lower = written.to_ascii_lowercase();
            if [".woff", ".woff2", ".ttf", ".otf", ".eot",
                ".mp4", ".webm", ".mp3", ".ogg", ".wav"]
                .iter().any(|ext| lower.ends_with(ext))
            {
                continue;
            }
            if self.img_count >= 32 {
                layout::register_background_image(&written, None);
                continue;
            }
            let resolved = resolve_url(&base, &written);
            let bytes = Url::parse(&resolved)
                .and_then(|u| self.fetch(&u)).ok();
            let image = bytes
                .and_then(|b| image::decode(&b).ok())
                .and_then(|img| {
                    let pixels = (img.width as usize)
                        * (img.height as usize);
                    if self.img_pixels + pixels > 2_097_152 {
                        None
                    } else {
                        self.img_pixels += pixels;
                        self.img_count += 1;
                        println!(
                            "[browser] bg image decoded {}x{} src={}",
                            img.width, img.height, resolved
                        );
                        Some(Arc::new(img))
                    }
                });
            if image.is_some() {
                changed = true;
            }
            layout::register_background_image(&written, image);
        }
        changed
    }

    fn load_new_images(&mut self) -> bool {
        if !self.config.images_enabled {
            return false;
        }
        // Skip both sweeps when nothing image-shaped changed
        // (img srcs, inline styles, style texts, sheets).
        // Attempts are recorded by the sweeps themselves, so
        // an unchanged signature means nothing new to fetch.
        let sig = self.dom_signature(true);
        if sig == self.images_sig {
            return false;
        }
        self.images_sig = sig;
        let bg_changed = self.load_background_images();
        let Some(doc_rc) = self.document.clone() else {
            return false;
        };
        // Collect (dom_path, src) for stale imgs first:
        // fetching needs &self and must not hold the lock.
        fn collect(elem: &html::Element, path: &str, out: &mut Vec<(String, String)>) {
            if elem.tag == "img" {
                if let Some(src) = elem.get_attr("src") {
                    if !src.is_empty()
                        && elem.image_src.as_deref() != Some(src)
                    {
                        out.push((String::from(path), String::from(src)));
                    }
                }
            }
            for (i, child) in elem.children.iter().enumerate() {
                if let html::Node::Element(child_elem) = child {
                    let child_path = if path.is_empty() {
                        alloc::format!("{}", i)
                    } else {
                        alloc::format!("{}/{}", path, i)
                    };
                    collect(child_elem, &child_path, out);
                }
            }
        }
        let mut imgs: Vec<(String, String)> = Vec::new();
        collect(&doc_rc.lock().root, "", &mut imgs);
        let mut changed = false;
        for (path, src) in imgs.iter() {
            if self.img_count >= 32 {
                println!("[browser] img skipped (page image cap): {}", src);
                // Record the attempt so the cap does not make
                // every later sweep re-log the same skip.
                let mut doc = doc_rc.lock();
                if let Some(elem) = html::element_at_mut(&mut doc, path) {
                    elem.image_src = Some(src.clone());
                }
                continue;
            }
            // A src change retires any animation registered
            // for the old image at this path.
            self.animations.retain(|a| a.path != *path);
            let bytes: Option<Vec<u8>> = if let Some(rest) = src.strip_prefix("data:") {
                match rest.split_once(',') {
                    Some((meta, payload)) if meta.contains("base64") => {
                        Some(base64_decode(payload))
                    }
                    Some((_, payload)) => {
                        Some(percent_decode_bytes(payload))
                    }
                    _ => None,
                }
            } else {
                let resolved = resolve_url(&self.current_url, src);
                match Url::parse(&resolved).and_then(|u| self.fetch(&u)) {
                    Ok(b) => Some(b),
                    Err(e) => {
                        println!("[browser] img fetch failed: {} ({:?})", resolved, e);
                        None
                    }
                }
            };
            // Record the attempt whatever happens next.
            {
                let mut doc = doc_rc.lock();
                if let Some(elem) = html::element_at_mut(&mut doc, path) {
                    elem.image_src = Some(src.clone());
                    if bytes.is_none() && elem.image.is_some() {
                        elem.image = None;
                        changed = true;
                    }
                }
            }
            let Some(bytes) = bytes else { continue };
            // Stage 76: animated GIF/WebP first; stills fall
            // through to the single-image decode below.
            if let Some(anim) = image::decode_animation(&bytes) {
                let pixels = (anim.width as usize)
                    * (anim.height as usize)
                    * anim.frames.len();
                if self.img_pixels + pixels > 2_097_152 {
                    println!("[browser] img skipped (page pixel cap): {}", src);
                    continue;
                }
                self.img_pixels += pixels;
                self.img_count += 1;
                println!(
                    "[browser] img animated {} {}x{} frames={} loop={} src={}",
                    image::format_name(&bytes),
                    anim.width,
                    anim.height,
                    anim.frames.len(),
                    anim.loop_count,
                    src
                );
                let durations_ms: Vec<u32> =
                    anim.frames.iter().map(|f| f.duration_ms.max(20)).collect();
                let frames: Vec<Arc<image::Image>> =
                    anim.frames.into_iter().map(|f| Arc::new(f.image)).collect();
                {
                    let mut doc = doc_rc.lock();
                    if let Some(elem) = html::element_at_mut(&mut doc, path) {
                        elem.image = Some(frames[0].clone());
                        changed = true;
                    }
                }
                self.animations.push(AnimState {
                    path: String::from(path.as_str()),
                    next_due: crate::drivers::timer::ticks()
                        .saturating_add(durations_ms[0] as u64),
                    loops_left: if anim.loop_count == 0 {
                        None
                    } else {
                        Some(anim.loop_count - 1)
                    },
                    frames,
                    durations_ms,
                    current: 0,
                    finished: false,
                });
                continue;
            }
            match image::decode(&bytes) {
                Ok(img) => {
                    let pixels = (img.width as usize) * (img.height as usize);
                    if self.img_pixels + pixels > 2_097_152 {
                        println!("[browser] img skipped (page pixel cap): {}", src);
                        continue;
                    }
                    self.img_pixels += pixels;
                    self.img_count += 1;
                    println!(
                        "[browser] img decoded {} {}x{} px0={:08x} src={}",
                        image::format_name(&bytes),
                        img.width,
                        img.height,
                        img.pixels.first().copied().unwrap_or(0),
                        src
                    );
                    let mut doc = doc_rc.lock();
                    if let Some(elem) = html::element_at_mut(&mut doc, path) {
                        elem.image = Some(Arc::new(img));
                        changed = true;
                    }
                }
                Err(e) => {
                    println!("[browser] img decode failed: {} ({})", src, e);
                }
            }
        }
        // content: url(...) images: scan the document's
        // stylesheets and inline styles for declarations,
        // fetch each new URL (resolved against the page
        // URL; an external sheet's own base is not tracked),
        // and store it on the document for layout's replaced
        // boxes. Same count/pixel budget as <img>.
        let mut content_urls: Vec<String> = Vec::new();
        {
            let doc = doc_rc.lock();
            for sheet in &doc.stylesheets {
                for url in css::image_urls(&sheet.content) {
                    if !content_urls.contains(&url) {
                        content_urls.push(url);
                    }
                }
            }
            fn collect_inline(elem: &html::Element, out: &mut Vec<String>) {
                if let Some(style) = elem.get_attr("style") {
                    for url in css::image_urls(style) {
                        if !out.contains(&url) {
                            out.push(url);
                        }
                    }
                }
                for child in &elem.children {
                    if let html::Node::Element(e) = child {
                        collect_inline(e, out);
                    }
                }
            }
            collect_inline(&doc.root, &mut content_urls);
        }
        for url in content_urls {
            if self.content_img_attempted.contains(&url)
                || self.img_count >= 32
            {
                continue;
            }
            self.content_img_attempted.push(url.clone());
            let resolved = resolve_url(&self.current_url, &url);
            let bytes = match Url::parse(&resolved)
                .and_then(|u| self.fetch(&u))
            {
                Ok(b) => b,
                Err(e) => {
                    println!(
                        "[browser] content img fetch failed: {} ({:?})",
                        resolved, e);
                    continue;
                }
            };
            match image::decode(&bytes) {
                Ok(img) => {
                    let pixels =
                        (img.width as usize) * (img.height as usize);
                    if self.img_pixels + pixels > 2_097_152 {
                        println!(
                            "[browser] content img skipped (page pixel cap): {}",
                            url);
                        continue;
                    }
                    self.img_pixels += pixels;
                    self.img_count += 1;
                    doc_rc.lock().fetched_images
                        .push((url, Arc::new(img)));
                    changed = true;
                }
                Err(e) => {
                    println!(
                        "[browser] content img decode failed: {} ({})",
                        url, e);
                }
            }
        }
        changed || bg_changed
    }

    /// Stage 76: swap in the next frame of every animated
    /// image whose deadline has passed (catching up multiple
    /// frames if the loop was busy). Returns whether any
    /// frame changed, so the caller re-layouts/re-renders.
    fn poll_animations(&mut self) -> bool {
        if self.animations.is_empty() {
            return false;
        }
        let now = crate::drivers::timer::ticks();
        let Some(doc_rc) = self.document.clone() else {
            return false;
        };
        let mut changed = false;
        for anim in self.animations.iter_mut() {
            if anim.finished || now < anim.next_due {
                continue;
            }
            // Advance, possibly several frames.
            let mut guard = 0;
            while now >= anim.next_due && !anim.finished && guard < 1024 {
                guard += 1;
                if anim.current + 1 < anim.frames.len() {
                    anim.current += 1;
                } else {
                    match anim.loops_left {
                        None => anim.current = 0,
                        Some(0) => {
                            anim.finished = true;
                            break;
                        }
                        Some(n) => {
                            anim.loops_left = Some(n - 1);
                            anim.current = 0;
                        }
                    }
                }
                anim.next_due = anim
                    .next_due
                    .saturating_add(anim.durations_ms[anim.current] as u64);
                // If we fell far behind, do not burst through
                // whole loops: restart the schedule from now.
                if anim.next_due + 1000 < now {
                    anim.next_due = now.saturating_add(anim.durations_ms[anim.current] as u64);
                    break;
                }
            }
            let mut doc = doc_rc.lock();
            if let Some(elem) = html::element_at_mut(&mut doc, &anim.path) {
                elem.image = Some(anim.frames[anim.current].clone());
                changed = true;
                println!(
                    "[browser] anim {} frame {}/{}",
                    anim.path,
                    anim.current,
                    anim.frames.len()
                );
            }
        }
        changed
    }

    /// Fetch and start every <video src> (or first <source>
    /// child) not yet attempted at its current src. WebM/VP8
    /// only; other containers/codecs log the demuxer's named
    /// error and leave the element empty (poster/alt path).
    /// Caps: 2 videos per page, 16 MiB per file (heap).
    fn load_new_videos(&mut self) -> bool {
        let Some(doc_rc) = self.document.clone() else {
            return false;
        };
        fn collect(
            elem: &html::Element,
            path: &str,
            out: &mut Vec<(String, String, bool, bool, bool, bool)>,
        ) {
            if elem.tag == "video" {
                let src = elem.get_attr("src").map(String::from).or_else(|| {
                    elem.children.iter().find_map(|c| match c {
                        html::Node::Element(ce) if ce.tag == "source" => {
                            ce.get_attr("src").map(String::from)
                        }
                        _ => None,
                    })
                });
                if let Some(src) = src {
                    if !src.is_empty() {
                        out.push((
                            String::from(path),
                            src,
                            elem.get_attr("controls").is_some(),
                            elem.get_attr("autoplay").is_some(),
                            elem.get_attr("loop").is_some(),
                            elem.get_attr("muted").is_some(),
                        ));
                    }
                }
            }
            for (i, child) in elem.children.iter().enumerate() {
                if let html::Node::Element(child_elem) = child {
                    let child_path = if path.is_empty() {
                        alloc::format!("{}", i)
                    } else {
                        alloc::format!("{}/{}", path, i)
                    };
                    collect(child_elem, &child_path, out);
                }
            }
        }
        let mut found: Vec<(String, String, bool, bool, bool, bool)> = Vec::new();
        collect(&doc_rc.lock().root, "", &mut found);
        let mut changed = false;
        for (path, src, controls, autoplay, loop_, muted) in found {
            if self.videos.iter().any(|v| v.path == path && v.src == src) {
                continue;
            }
            self.videos.retain(|v| v.path != path);
            if self.videos.len() >= 2 {
                println!("[browser] video skipped (page cap): {}", src);
                continue;
            }
            let bytes: Option<Vec<u8>> = if let Some(rest) = src.strip_prefix("data:") {
                match rest.split_once(',') {
                    Some((meta, payload)) if meta.contains("base64") => {
                        Some(base64_decode(payload))
                    }
                    Some((_, payload)) => {
                        Some(percent_decode_bytes(payload))
                    }
                    _ => None,
                }
            } else {
                let resolved = resolve_url(&self.current_url, &src);
                match Url::parse(&resolved).and_then(|u| self.fetch(&u)) {
                    Ok(b) => Some(b),
                    Err(e) => {
                        println!("[browser] video fetch failed: {} ({:?})", resolved, e);
                        None
                    }
                }
            };
            let Some(bytes) = bytes else { continue };
            if bytes.len() > 16 * 1024 * 1024 {
                println!("[browser] video skipped (16 MiB cap): {} bytes", bytes.len());
                continue;
            }
            match video::VideoPlayer::new(bytes) {
                Ok(mut player) => {
                    player.loop_playback = loop_;
                    player.muted = muted;
                    println!(
                        "[browser] video loaded {} {}",
                        src,
                        player.status_line()
                    );
                    if autoplay {
                        player.play(crate::drivers::timer::ticks());
                    }
                    if let Some(img) = &player.current_image {
                        let mut doc = doc_rc.lock();
                        if let Some(elem) = html::element_at_mut(&mut doc, &path) {
                            elem.image = Some(img.clone());
                        }
                    }
                    self.videos.push(VideoState { path, src, player, controls });
                    changed = true;
                }
                Err(e) => {
                    println!("[browser] video rejected {}: {}", src, e);
                }
            }
        }
        if changed {
            self.sync_video_props();
        }
        changed
    }

    /// Mirror player state onto the JS wrapper properties
    /// (paused/currentTime/duration/videoWidth/videoHeight/
    /// ended/readyState) and the render controls overlay.
    fn sync_video_props(&mut self) {
        let mut overlays = alloc::collections::BTreeMap::new();
        // Snapshot first: set_wrapper_prop borrows self mutably.
        let snapshots: Vec<_> = self
            .videos
            .iter()
            .map(|v| {
                let p = &v.player;
                (
                    v.path.clone(),
                    v.controls,
                    p.is_paused(),
                    p.position_ms(),
                    p.duration_ms(),
                    p.width(),
                    p.height(),
                    p.state() == video::PlayState::Ended,
                    p.muted,
                    p.volume,
                    p.audio_codec().map(String::from),
                )
            })
            .collect();
        for (path, controls, paused, pos_ms, dur_ms, width, height, ended, muted, volume, has_audio) in snapshots {
            let pos_s = pos_ms as f64 / 1000.0;
            let dur_s = dur_ms as f64 / 1000.0;
            self.set_wrapper_prop(&path, "paused", js::Value::Boolean(paused));
            self.set_wrapper_prop(&path, "currentTime", js::Value::Number(pos_s));
            self.set_wrapper_prop(&path, "duration", js::Value::Number(dur_s));
            self.set_wrapper_prop(&path, "videoWidth", js::Value::Number(width as f64));
            self.set_wrapper_prop(&path, "videoHeight", js::Value::Number(height as f64));
            self.set_wrapper_prop(&path, "ended", js::Value::Boolean(ended));
            self.set_wrapper_prop(&path, "readyState", js::Value::Number(4.0));
            self.set_wrapper_prop(&path, "muted", js::Value::Boolean(muted));
            self.set_wrapper_prop(&path, "volume", js::Value::Number(volume as f64));
            let label = alloc::format!(
                "{}:{:02} / {}:{:02}{}",
                pos_ms / 60000,
                (pos_ms / 1000) % 60,
                dur_ms / 60000,
                (dur_ms / 1000) % 60,
                match has_audio.as_deref() {
                    Some("A_OPUS") => "  (Opus audio)",
                    Some("A_VORBIS") => "  (Vorbis audio)",
                    Some(_) => "  (silent: audio codec not decoded yet)",
                    None => "",
                }
            );
            overlays.insert(
                path,
                render::VideoOverlay {
                    paused,
                    seek_fraction: video::seek_fraction(pos_ms, dur_ms),
                    label,
                    controls,
                },
            );
        }
        render::set_video_overlays(overlays);
    }

    /// Slice 8: feed the non-blocking audio sink from
    /// the first playing, unmuted Opus/Vorbis video. The
    /// player's `take_audio` makes the A/V-sync
    /// decision (target buffer / hold / drop / pad);
    /// this only owns the sink lifecycle: start on
    /// play, flush+restart when the player's
    /// audio_generation changes (seek/loop), stop on
    /// pause/end/mute/navigation. If no sink exists
    /// (e.g. USB-only audio), playback stays silent
    /// and says so once per generation.
    fn poll_video_audio(&mut self, now: u64) {
        use crate::drivers::audio;
        let want = self
            .videos
            .iter()
            .find(|v| {
                !v.player.is_paused()
                    && v.player.has_audio()
                    && !v.player.muted
            })
            .map(|v| (v.path.clone(), v.player.audio_generation));
        let Some((path, generation)) = want else {
            if self.video_audio_owner.is_some() {
                let stats = self
                    .videos
                    .iter()
                    .find(|v| {
                        Some(v.path.as_str())
                            == self.video_audio_owner.as_deref()
                    })
                    .map(|v| v.player.audio_status_line())
                    .unwrap_or_default();
                audio::stream_stop();
                println!("[browser] video audio stopped {}", stats);
                self.video_audio_owner = None;
                self.video_audio_pending.clear();
                self.video_audio_failed = false;
            }
            return;
        };
        if self.video_audio_failed
            && self.video_audio_owner.as_deref() == Some(path.as_str())
            && self.video_audio_generation == generation
        {
            return; // already reported; retry next generation
        }
        if self.video_audio_owner.as_deref() != Some(path.as_str())
            || self.video_audio_generation != generation
            || !audio::stream_active()
        {
            match audio::stream_start() {
                Ok(backend) => {
                    let status = self
                        .videos
                        .iter()
                        .find(|v| v.path == path)
                        .map(|v| v.player.status_line())
                        .unwrap_or_default();
                    println!(
                        "[browser] video audio start backend={} {}",
                        backend, status
                    );
                    self.video_audio_failed = false;
                }
                Err(e) => {
                    println!("[browser] video audio silent: {}", e);
                    self.video_audio_failed = true;
                }
            }
            self.video_audio_owner = Some(path.clone());
            self.video_audio_generation = generation;
            self.video_audio_pending.clear();
            self.video_audio_log_tick = now;
            if self.video_audio_failed {
                return;
            }
        }
        // Frames the sink would not accept last tick go
        // first; only take a new chunk once they are in.
        if !self.video_audio_pending.is_empty() {
            let written = audio::stream_write(&self.video_audio_pending);
            self.video_audio_pending.drain(..written * 2);
            if !self.video_audio_pending.is_empty() {
                return;
            }
        }
        let buffered = audio::stream_buffered_frames();
        let chunk = self
            .videos
            .iter_mut()
            .find(|v| v.path == path)
            .map(|v| v.player.take_audio(buffered))
            .unwrap_or_default();
        if !chunk.is_empty() {
            let written = audio::stream_write(&chunk);
            if written * 2 < chunk.len() {
                self.video_audio_pending = chunk[written * 2..].to_vec();
            }
        }
        if now.wrapping_sub(self.video_audio_log_tick) >= 2000 {
            self.video_audio_log_tick = now;
            if let Some(v) = self.videos.iter().find(|v| v.path == path) {
                println!(
                    "[browser] video audio pos={}ms buffered={} sink_played={} {}",
                    v.player.position_ms(),
                    audio::stream_buffered_frames(),
                    audio::stream_played_frames(),
                    v.player.audio_status_line()
                );
            }
        }
    }

    /// Advance playing videos; swap in new key frames.
    fn poll_videos(&mut self) -> bool {
        let now = crate::drivers::timer::ticks();
        if self.videos.is_empty() {
            self.poll_video_audio(now);
            return false;
        }
        let Some(doc_rc) = self.document.clone() else {
            return false;
        };
        // JS `el.currentTime = t` lands on the wrapper
        // property; a jump from the player's position is a
        // seek request (sync_video_props writes it back).
        let seeks: Vec<(String, i64)> = self
            .videos
            .iter()
            .map(|v| (v.path.clone(), v.player.position_ms()))
            .collect();
        for (path, pos) in seeks {
            if let js::Value::Number(ct) = self.wrapper_prop(&path, "currentTime") {
                let target = (ct * 1000.0) as i64;
                if (target - pos).abs() > 350 {
                    for v in self.videos.iter_mut() {
                        if v.path == path {
                            v.player.seek_ms(target, now);
                            println!(
                                "[browser] video currentTime seek {}",
                                v.player.status_line()
                            );
                            if let Some(img) = &v.player.current_image {
                                let mut doc = doc_rc.lock();
                                if let Some(elem) =
                                    html::element_at_mut(&mut doc, &v.path)
                                {
                                    elem.image = Some(img.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut changed = false;
        for v in self.videos.iter_mut() {
            let was_playing = !v.player.is_paused();
            if v.player.poll(now) {
                if let Some(img) = &v.player.current_image {
                    let mut doc = doc_rc.lock();
                    if let Some(elem) = html::element_at_mut(&mut doc, &v.path) {
                        elem.image = Some(img.clone());
                    }
                }
                println!(
                    "[browser] video {} {}",
                    v.path,
                    v.player.status_line()
                );
                changed = true;
            } else if was_playing
                && now.wrapping_sub(self.video_repaint_tick) >= 200
            {
                // Position/seek bar moves even between
                // frames: repaint so controls stay honest,
                // throttled to 5 Hz — a full layout+render
                // every tick starves the audio sink feed
                // (slice 8) and frame decode alike.
                self.video_repaint_tick = now;
                changed = true;
            }
        }
        self.poll_video_audio(now);
        if changed {
            self.sync_video_props();
        }
        changed
    }

    /// Layout box rect (page coords) for a DOM path.
    fn box_rect(&self, path: &str) -> Option<(f32, f32, f32, f32)> {
        fn walk(
            b: &layout::LayoutBox,
            path: &str,
            ox: f32,
            oy: f32,
        ) -> Option<(f32, f32, f32, f32)> {
            let ax = b.x + ox;
            let ay = b.y + oy;
            if b.dom_path.as_deref() == Some(path) {
                return Some((ax, ay, b.width, b.height));
            }
            for c in &b.children {
                if let Some(r) = walk(c, path, ax, ay) {
                    return Some(r);
                }
            }
            None
        }
        let tree = self.render_context.layout_tree.as_ref()?;
        walk(&tree.root, path, 0.0, 0.0)
    }

    /// <video> click default action: controls bar hit-test
    /// (play/pause, seek), otherwise toggle play/pause.
    /// `x`,`y` are viewport coords; returns true if handled.
    fn video_click(&mut self, path: &str, x: f32, y: f32) -> bool {
        let Some(rect) = self.box_rect(path) else {
            return false;
        };
        let (bx, by, bw, bh) = rect;
        let rel_x = x - bx;
        let rel_y = (y + self.scroll_y) - by;
        let now = crate::drivers::timer::ticks();
        let mut action = String::new();
        for v in self.videos.iter_mut() {
            if v.path != path {
                continue;
            }
            if v.controls {
                match video::controls_hit(bw, bh, rel_x, rel_y) {
                    video::ControlHit::PlayPause => {
                        v.player.toggle(now);
                        action = alloc::format!("toggle {}", v.player.status_line());
                    }
                    video::ControlHit::Seek(frac) => {
                        let target = (frac * v.player.duration_ms() as f32) as i64;
                        v.player.seek_ms(target, now);
                        action = alloc::format!("seek {}", v.player.status_line());
                    }
                    video::ControlHit::None => {
                        v.player.toggle(now);
                        action = alloc::format!("toggle {}", v.player.status_line());
                    }
                }
            } else {
                v.player.toggle(now);
                action = alloc::format!("toggle {}", v.player.status_line());
            }
            if let Some(img) = &v.player.current_image {
                if let Some(doc_rc) = self.document.clone() {
                    let mut doc = doc_rc.lock();
                    if let Some(elem) = html::element_at_mut(&mut doc, &v.path) {
                        elem.image = Some(img.clone());
                    }
                }
            }
        }
        if action.is_empty() {
            return false;
        }
        println!("[browser] video click {} {}", path, action);
        self.sync_video_props();
        let _ = self.layout();
        let _ = self.render();
        true
    }

    /// Perform layout
    fn layout(&mut self) -> Result<(), BrowserError> {
        if let Some(ref doc) = self.document {
            let tree = layout::layout(&doc.lock(), self.config.viewport_width, self.config.viewport_height)?;
            self.render_context.layout_tree = Some(tree);
            self.layout_gen += 1;
        }
        Ok(())
    }

    /// Layout + render, coalesced while a defer scope is open
    /// (OOM slice 2). Callers that must paint immediately
    /// (navigate, scroll, resize) still call layout/render
    /// directly.
    fn request_layout_render(&mut self) {
        if self.layout_defer_depth > 0 {
            self.layout_pending = true;
            return;
        }
        let _ = self.layout();
        let _ = self.render();
    }
    fn begin_layout_defer(&mut self) {
        self.layout_defer_depth += 1;
    }
    fn end_layout_defer(&mut self) {
        self.layout_defer_depth = self.layout_defer_depth.saturating_sub(1);
        if self.layout_defer_depth == 0 && self.layout_pending {
            self.layout_pending = false;
            let _ = self.layout();
            let _ = self.render();
        }
    }


    /// Re-run layout + render (e.g. after the accessibility text
    /// scale changed — Stage 76 browser text scaling).
    pub fn relayout(&mut self) {
        let _ = self.layout();
        let _ = self.render();
        println!(
            "[browser] relayout text_scale={} content_height={:?}",
            crate::platform::text_scale(),
            self.content_height()
        );
    }

    /// Screen-reader stops on the current page, in document
    /// order: headings, links, buttons, form fields, images
    /// (alt text), and text blocks (paragraphs/list items/cells).
    /// aria-label wins over text content where present. Bounded
    /// (256 stops, 200 chars each) like everything else here.
    pub fn a11y_items(&self) -> Vec<A11yItem> {
        let mut out: Vec<A11yItem> = Vec::new();
        let Some(doc) = &self.document else {
            return out;
        };
        fn clean(text: &str) -> String {
            let mut s = String::new();
            let mut last_space = true;
            for ch in text.chars() {
                if ch.is_whitespace() {
                    if !last_space {
                        s.push(' ');
                        last_space = true;
                    }
                } else {
                    s.push(ch);
                    last_space = false;
                }
                if s.len() >= 200 {
                    break;
                }
            }
            String::from(s.trim())
        }
        fn walk(elem: &html::Element, path: &str, out: &mut Vec<A11yItem>) {
            if out.len() >= 256 {
                return;
            }
            let tag = elem.tag.as_str();
            if matches!(tag, "head" | "script" | "style" | "meta" | "link" | "title") {
                return;
            }
            let label = elem
                .get_attr("aria-label")
                .map(clean)
                .filter(|t| !t.is_empty());
            let text = label.unwrap_or_else(|| clean(&html::text_content(elem)));
            let item = match tag {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if !text.is_empty() => Some(A11yItem {
                    role: "heading",
                    text,
                    dom_path: String::from(path),
                    activatable: false,
                }),
                "a" if !text.is_empty() => Some(A11yItem {
                    role: "link",
                    text,
                    dom_path: String::from(path),
                    activatable: true,
                }),
                "button" if !text.is_empty() => Some(A11yItem {
                    role: "button",
                    text,
                    dom_path: String::from(path),
                    activatable: true,
                }),
                "input" => {
                    let name = elem
                        .get_attr("aria-label")
                        .or_else(|| elem.get_attr("placeholder"))
                        .or_else(|| elem.get_attr("name"))
                        .unwrap_or("text field");
                    Some(A11yItem {
                        role: "text field",
                        text: clean(name),
                        dom_path: String::from(path),
                        activatable: false,
                    })
                }
                "img" => {
                    let alt = elem.get_attr("alt").unwrap_or("");
                    if alt.is_empty() {
                        None
                    } else {
                        Some(A11yItem {
                            role: "image",
                            text: clean(alt),
                            dom_path: String::from(path),
                            activatable: false,
                        })
                    }
                }
                "p" | "li" | "td" | "th" | "blockquote" | "figcaption" if !text.is_empty() => {
                    Some(A11yItem {
                        role: "text",
                        text,
                        dom_path: String::from(path),
                        activatable: false,
                    })
                }
                _ => None,
            };
            if let Some(item) = item {
                out.push(item);
                // Headings/links/buttons/text blocks are leaves for
                // reading purposes; do not also emit their children.
                if matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "a" | "button" | "p" | "li" | "td" | "th") {
                    return;
                }
            }
            for (i, child) in elem.children.iter().enumerate() {
                if let html::Node::Element(child_elem) = child {
                    let child_path = if path.is_empty() {
                        alloc::format!("{}", i)
                    } else {
                        alloc::format!("{}/{}", path, i)
                    };
                    walk(child_elem, &child_path, out);
                }
            }
        }
        walk(&doc.lock().root, "", &mut out);
        out
    }

    /// Move screen-reader focus to the next stop (wrapping),
    /// outline it, and return its spoken description
    /// ("link: Example"). None when the page has no stops.
    pub fn a11y_focus_next(&mut self) -> Option<String> {
        let items = self.a11y_items();
        if items.is_empty() {
            return None;
        }
        let idx = match self.a11y_focus {
            Some(i) => (i + 1) % items.len(),
            None => 0,
        };
        self.a11y_focus = Some(idx);
        let item = &items[idx];
        self.render_context.focus_path = Some(item.dom_path.clone());
        let _ = self.render();
        let desc = alloc::format!("{}: {}", item.role, item.text);
        println!("[a11y] browser focus {}/{} {}", idx + 1, items.len(), desc);
        Some(desc)
    }

    /// Activate the focused stop (Enter): links/buttons dispatch
    /// their click handlers, then re-layout/render. Returns
    /// whether a handler ran.
    pub fn a11y_activate(&mut self) -> bool {
        let items = self.a11y_items();
        let Some(idx) = self.a11y_focus else {
            return false;
        };
        let Some(item) = items.get(idx) else {
            return false;
        };
        if !item.activatable {
            return false;
        }
        let path = item.dom_path.clone();
        println!("[a11y] activating {}: {}", item.role, item.text);
        self.set_focus(Some(path.clone()), false);
        let handled = self.dispatch_click_path(&path, 0.0, 0.0, 1).handled;
        handled
    }

    /// Dispatch a click at page coordinates (x, y) in the rendered
    /// viewport: full pointerdown/mousedown/focus/pointerup/
    /// mouseup/click sequence (slice C), with hit-testing in
    /// page coordinates (viewport y + scroll offset).
    pub fn dispatch_click_at(&mut self, x: f32, y: f32) -> bool {
        let down = self.pointer_down(x, y, 0, 0);
        let up = self.pointer_up(x, y, 0, 0);
        down.handled || up.handled
    }

    /// TK2-06: scroll the current page by `dy` px (positive = down),
    /// clamped so the bottom of the content can reach the bottom of
    /// the visible area (`visible_height` is the browser window's
    /// content height, 620 px — not the 768 px framebuffer, whose
    /// bottom rows the window never shows). Re-renders the layout
    /// tree shifted up by the new offset. Returns false when there is
    /// no page, the page fits, or the offset did not change (already
    /// at the top / bottom), so the caller can skip the redraw.
    pub fn scroll_by(&mut self, dy: i32, visible_height: u32) -> bool {
        let Some(tree) = self.render_context.layout_tree.as_ref() else {
            return false;
        };
        let content_h = tree.root.height;
        let max = (content_h - visible_height as f32).max(0.0);
        if max <= 0.0 {
            return false;
        }
        let new = (self.scroll_y + dy as f32).clamp(0.0, max);
        if (new - self.scroll_y).abs() < 0.5 {
            return false;
        }
        self.scroll_y = new;
        self.render_context.scroll_y = new;
        println!("[browser] scroll to {:.0} / {:.0}", new, max);
        let _ = self.render();
        self.sync_window_props();
        if !self.in_scroll_event {
            self.in_scroll_event = true;
            self.dispatch_rich(Target::Document, "scroll", Vec::new(), true);
            self.in_scroll_event = false;
        }
        true
    }

    /// Current page height (layout root), if a page is loaded.
    pub fn content_height(&self) -> Option<f32> {
        self.render_context
            .layout_tree
            .as_ref()
            .map(|tree| tree.root.height)
    }

    /// Render to framebuffer
    fn render(&mut self) -> Result<(), BrowserError> {
        // Initialize framebuffer if not already done
        if self.render_context.framebuffer.is_none() {
            println!("[browser] render: init framebuffer {}x{}...",
                self.config.viewport_width, self.config.viewport_height);
            self.render_context.init_framebuffer(
                self.config.viewport_width,
                self.config.viewport_height
            );
            println!("[browser] render: framebuffer ready");
        }

        // Slice C: the focus outline follows keyboard focus
        // unless the screen reader has its own stop outlined.
        if self.render_context.focus_path.is_none() {
            self.render_context.focus_path = self.focus_path.clone();
        }
        // Recorded canvas 2D ops by element path, replayed by
        // render at each <canvas> box.
        let canvas_ops: alloc::collections::BTreeMap<String, Vec<js::CanvasOp>> =
            match &self.js {
                Some(js) => js
                    .canvas_paths()
                    .into_iter()
                    .map(|path| {
                        let ops = js.canvas_ops(&path);
                        (path, ops)
                    })
                    .collect(),
                None => alloc::collections::BTreeMap::new(),
            };
        if let Some(ref tree) = self.render_context.layout_tree {
            if let Some(ref mut fb) = self.render_context.framebuffer {
                render::render_focus(
                    tree,
                    fb,
                    self.render_context.scroll_y,
                    self.render_context.focus_path.as_deref(),
                    &canvas_ops,
                )?;
            }
        }
        self.draw_caret();
        if self.rects_synced != (self.layout_gen, self.scroll_y.to_bits()) {
            self.sync_rects();
            self.rects_synced = (self.layout_gen, self.scroll_y.to_bits());
        }
        self.page_dirty = true;
        Ok(())
    }
}

/// Deepest layout box containing (x, y), as a DOM path. Box
/// coordinates are relative to their parent, so the ancestors'
/// offsets accumulate on the way down; children are tried first
/// (deepest wins), later siblings first.
fn find_click_path(b: &layout::LayoutBox, x: f32, y: f32, ox: f32, oy: f32) -> Option<String> {
    if b.box_type == layout::BoxType::None {
        return None;
    }
    let ax = b.x + ox;
    let ay = b.y + oy;
    for child in b.children.iter().rev() {
        if let Some(p) = find_click_path(child, x, y, ax, ay) {
            return Some(p);
        }
    }
    if x >= ax && x < ax + b.width && y >= ay && y < ay + b.height {
        return b.dom_path.clone();
    }
    None
}

/// Resolve a possibly-relative URL against a base page URL (TK2-21,
/// for `<script src>` and any later relative fetch). Absolute URLs
/// (with a scheme) pass through; `/abs/path` resolves against the
/// base's scheme + authority; `rel/path` resolves against the base's
/// directory. Stage 63 (modules): the result is dot-segment
/// normalised (`.` / `..` collapsed) — without it, a relative
/// import resolved against a URL that already contains a `.`
/// segment grows a longer URL every hop (`/p/./mod-f.js` →
/// `/p/././mod-f.js` → …), so a circular import never hits the
/// module cache and recurses until the stack overflows (GPF).
pub(crate) fn resolve_url(base: &str, src: &str) -> String {
    if src.contains("://") {
        return normalize_url(src);
    }
    // End of the base's authority (scheme://host[:port]).
    let authority_end = match base.find("://") {
        Some(i) => match base[i + 3..].find('/') {
            Some(j) => i + 3 + j,
            None => base.len(),
        },
        None => 0,
    };
    let joined = if src.starts_with('/') {
        alloc::format!("{}{}", &base[..authority_end], src)
    } else {
        match base.rfind('/') {
            Some(i) if i >= authority_end => {
                alloc::format!("{}{}", &base[..i + 1], src)
            }
            _ => alloc::format!("{}/{}", base.trim_end_matches('/'), src),
        }
    };
    normalize_url(&joined)
}

/// Collapse `.` and `..` path segments (RFC 3986 dot-segment
/// removal), leaving the scheme + authority untouched. A trailing
/// slash is preserved.
fn normalize_url(url: &str) -> String {
    let authority_end = match url.find("://") {
        Some(i) => match url[i + 3..].find('/') {
            Some(j) => i + 3 + j,
            None => return String::from(url),
        },
        None => 0,
    };
    let (head, path) = url.split_at(authority_end);
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "." => {}
            ".." => {
                // Pop the last real segment, never the leading
                // empty marker (cannot go above the root).
                if out.len() > 1 {
                    out.pop();
                }
            }
            "" => {
                // Empty segments come from `//` or a leading /
                // trailing `/`; keep exactly one leading marker
                // so an absolute path stays absolute.
                if out.is_empty() {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    let mut result = alloc::format!("{}{}", head, out.join("/"));
    if path.ends_with('/') && !result.ends_with('/') {
        result.push('/');
    }
    result
}

/// URL structure
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

impl Url {
    /// Parse URL string
    pub fn parse(url: &str) -> Result<Self, BrowserError> {
        // Simple URL parsing
        let parts: Vec<&str> = url.split("://").collect();
        if parts.len() != 2 {
            return Err(BrowserError::InvalidUrl);
        }
        
        let scheme = String::from(parts[0]);
        let rest = parts[1];

        // Parse host[:port] and path
        let (hostport, path) = if let Some(pos) = rest.find('/') {
            (String::from(&rest[..pos]), String::from(&rest[pos..]))
        } else {
            (String::from(rest), String::from("/"))
        };

        // Split path into path / query / fragment
        let (path, query, fragment) = {
            let (p, frag) = match path.find('#') {
                Some(i) => (String::from(&path[..i]), String::from(&path[i + 1..])),
                None => (path, String::new()),
            };
            let (p, q) = match p.find('?') {
                Some(i) => (String::from(&p[..i]), String::from(&p[i + 1..])),
                None => (p, String::new()),
            };
            (p, q, frag)
        };

        // Default port by scheme; an explicit :port overrides it. The old
        // code ignored :port entirely, so http://host:8080/ went to 80.
        let default_port = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            "ftp" => 21,
            _ => 0,
        };
        let (host, port) = match hostport.rfind(':') {
            Some(i) => {
                let h = String::from(&hostport[..i]);
                match hostport[i + 1..].parse::<u16>() {
                    Ok(p) => (h, p),
                    Err(_) => (hostport, default_port),
                }
            }
            None => (hostport, default_port),
        };

        Ok(Self {
            scheme,
            host,
            port,
            path,
            query,
            fragment,
        })
    }

    /// Get content type based on extension
    pub fn content_type(&self) -> ContentType {
        if self.path.ends_with(".html") || self.path.ends_with(".htm") {
            ContentType::Html
        } else if self.path.ends_with(".css") {
            ContentType::Css
        } else if self.path.ends_with(".js") {
            ContentType::JavaScript
        } else if self.path.ends_with(".wasm") {
            ContentType::Wasm
        } else {
            ContentType::Html // Default
        }
    }
}

/// Content types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    Html,
    Css,
    JavaScript,
    Wasm,
    Json,
    Text,
    Image,
    Unknown,
}

/// Browser error
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserError {
    Success = 0,
    InvalidUrl = 1,
    NetworkError = 2,
    ParseError = 3,
    UnsupportedProtocol = 4,
    UnsupportedContentType = 5,
    NotFound = 6,
    JsError = 7,
    WasmError = 8,
    // TK-20: the server answered with an HTTP error status (4xx/5xx).
    // The status code itself is logged by fetch_http; the variant only
    // needs to say "an error status, not a page" to the caller.
    HttpStatus = 9,
    // TK2-04: a script ran past the interpreter's step budget (e.g.
    // an infinite loop). A hard failure, not a catchable JS throw,
    // so the script block aborts and the desktop stays alive.
    JsTimeout = 10,
    // OOM slice 5: heap below the refuse watermark even
    // after tearing down the current page's JS.
    OutOfMemory = 11,
    Unknown = 255,
}

// Global browser instance
lazy_static! {
    static ref BROWSER: Mutex<Option<Browser>> = Mutex::new(None);
}

/// Initialize browser engine
pub fn init() {
    println!("[browser] Initializing browser engine...");

    println!("[browser] Creating browser instance...");
    let browser = Browser::new();
    println!("[browser] Browser instance created, storing...");
    *BROWSER.lock() = Some(browser);
    println!("[browser] Browser stored");

    // Initialize subsystems
    println!("[browser] Init HTML...");
    html::init();
    println!("[browser] Init CSS...");
    css::init();
    println!("[browser] Init JS...");
    js::init();
    println!("[browser] Init WASM...");
    wasm::init();
    println!("[browser] Init layout...");
    layout::init();
    println!("[browser] Init render...");
    render::init();

    println!("[browser] Browser engine initialized");
}

/// Navigate to URL
pub fn navigate(url: &str) -> Result<(), BrowserError> {
    if let Some(ref mut browser) = *BROWSER.lock() {
        browser.navigate(url)
    } else {
        Err(BrowserError::Unknown)
    }
}

/// Stage 61 — fire due JS timers on the current page (setTimeout /
/// setInterval). Called from the desktop and serial event loops; a
/// callback that ran re-layouts and re-renders the page. Returns
/// whether the page changed (desktop should repaint). No-op when
/// there is no page or no timer is due.
pub fn poll_timers() -> bool {
    // OOM slice 5: warn once per crossing even when the
    // user is not navigating, and re-acquire the emergency
    // reserve once the heap has recovered.
    match crate::mm::heap_pressure() {
        crate::mm::HeapPressure::Ok => {
            HEAP_WARNED.store(false, core::sync::atomic::Ordering::Relaxed);
            crate::mm::ensure_emergency_reserve();
        }
        _ => warn_heap_pressure_once(),
    }
    if let Some(ref mut browser) = *BROWSER.lock() {
        let mut dirty = false;
        if let Some(ctx) = browser.js.as_mut() {
            if ctx.pump_timers() {
                dirty = true;
            }
        }
        // Stage 77: timer callbacks may add/change imgs;
        // sweep before advancing animations so a just-added
        // animated img registers in the same tick.
        if dirty && browser.load_new_images() {
            dirty = true;
        }
        if dirty && browser.load_new_videos() {
            dirty = true;
        }
        // Stage 76: advance animated images whose frame is due.
        if browser.poll_animations() {
            dirty = true;
        }
        // Advance <video> playback (key frames + seek bar).
        if browser.poll_videos() {
            dirty = true;
        }
        if dirty {
            // New elements need input hooks; scripts may have
            // called focus()/requestFullscreen() from a timer.
            browser.install_hooks();
            browser.process_js_requests();
            let _ = browser.layout();
            let _ = browser.render();
        }
        dirty
    } else {
        false
    }
}

/// Re-layout + re-render the current page (text-scale change).
pub fn relayout() {
    if let Some(ref mut browser) = *BROWSER.lock() {
        browser.relayout();
    }
}

/// Screen-reader stops on the current page (Stage 76).
pub fn a11y_items() -> Vec<A11yItem> {
    match &*BROWSER.lock() {
        Some(browser) => browser.a11y_items(),
        None => Vec::new(),
    }
}

/// Advance screen-reader focus; returns the spoken description.
pub fn a11y_focus_next() -> Option<String> {
    match &mut *BROWSER.lock() {
        Some(browser) => browser.a11y_focus_next(),
        None => None,
    }
}

/// Activate the screen-reader focused element (Enter).
pub fn a11y_activate() -> bool {
    match &mut *BROWSER.lock() {
        Some(browser) => browser.a11y_activate(),
        None => false,
    }
}

/// Scroll the current page by `dy` px (TK2-06). Returns whether the
/// offset changed (i.e. a redraw is needed). `visible_height` is the
/// browser window's content height in px.
pub fn scroll_by(dy: i32, visible_height: u32) -> bool {
    if let Some(ref mut browser) = *BROWSER.lock() {
        browser.scroll_by(dy, visible_height)
    } else {
        false
    }
}

/// Current page height (layout root), if a page is loaded (TK2-06).
pub fn content_height() -> Option<f32> {
    if let Some(ref browser) = *BROWSER.lock() {
        browser.content_height()
    } else {
        None
    }
}

/// Dispatch a click at page coordinates in the rendered viewport
/// (TK-22). Used by the desktop browser window for clicks inside
/// the page area.
pub fn dispatch_click_at(x: f32, y: f32) -> bool {
    if let Some(ref mut browser) = *BROWSER.lock() {
        browser.dispatch_click_at(x, y)
    } else {
        false
    }
}

/// Get current page title
pub fn get_title() -> String {
    if let Some(ref browser) = *BROWSER.lock() {
        browser.title.clone()
    } else {
        String::new()
    }
}

/// Get current URL
pub fn current_url() -> String {
    if let Some(ref browser) = *BROWSER.lock() {
        browser.current_url.clone()
    } else {
        String::new()
    }
}

/// Call `f` with the rendered page (width, height, RGBA pixels) if a page
/// has been rendered. The browser lock is held while `f` runs, so `f`
/// should not call back into the browser. Used by the desktop to blit the
/// page into the browser window.
pub fn with_framebuffer<R, F: FnOnce(u32, u32, &[u32]) -> R>(f: F) -> Option<R> {
    let browser = BROWSER.lock();
    let browser = browser.as_ref()?;
    let fb = browser.render_context.framebuffer.as_ref()?;
    Some(f(fb.width, fb.height, &fb.data))
}

/// Print browser statistics
pub fn print_stats() {
    println!("Browser Engine:");
    
    if let Some(ref browser) = *BROWSER.lock() {
        println!("  Current URL: {}", browser.current_url);
        println!("  Title: {}", browser.title);
        println!("  Viewport: {}x{}", browser.config.viewport_width, browser.config.viewport_height);
        println!("  JavaScript: {}", if browser.config.js_enabled { "enabled" } else { "disabled" });
        println!("  {}", browser.state_line());
        println!("  WebAssembly: {}", if browser.config.wasm_enabled { "enabled" } else { "disabled" });
        
        if let Some(ref doc) = browser.document {
            println!("  Document elements: {}", doc.lock().element_count());
        }
    } else {
        println!("  Browser not initialized");
    }
}

/// Percent-decode a non-base64 data: URL payload
/// (data:image/svg+xml,%3Csvg...%3E).
fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |c: u8| -> Option<u8> {
                match c {
                    b'0'..=b'9' => Some(c - b'0'),
                    b'a'..=b'f' => Some(c - b'a' + 10),
                    b'A'..=b'F' => Some(c - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(h), Some(l)) =
                (hex(bytes[i + 1]), hex(bytes[i + 2]))
            {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Minimal base64 decoder for data: image URLs (Stage 72).
/// Ignores whitespace and padding; invalid chars are skipped.
fn base64_decode(s: &str) -> Vec<u8> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut nbits = 0u32;
    for c in s.bytes() {
        if c == b'=' {
            break;
        }
        if let Some(v) = val(c) {
            acc = (acc << 6) | v;
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                out.push((acc >> nbits) as u8);
            }
        }
    }
    out
}

// =====================================================================
// Slice C: input / events / desktop integration.
//
// The JS engine (js.rs) currently exposes only
// `JsContext::dispatch_event(target, type)` with an event object of
// {type, target} and no bubbling. Rather than wait for a richer
// native API, dispatch is implemented here on top of the existing
// listener storage (`__listeners_<type>` arrays + `on<type>`
// properties on the cached element/document/window wrappers):
// a small dispatcher function is installed once per page
// (`__lena_dispatch`) and invoked with a fully-populated event
// object built in Rust. It implements capture/target/bubble,
// stopPropagation/stopImmediatePropagation/preventDefault,
// listener entries that are functions, {fn|listener|handler,
// capture, once} objects, or handleEvent objects, and `on<type>`
// handlers returning false. Inline `on<type>="..."` attributes are
// compiled into property handlers on first dispatch.
//
// If js.rs later grows a native rich dispatch (e.g.
// `dispatch_event_rich(target, event_value, bubbles)`), swap
// `dispatch_rich` to call it and delete the snippet; the public
// API below is the contract the desktop and serial hooks use.
// =====================================================================

pub const MOD_SHIFT: u8 = 0x01;
pub const MOD_CTRL: u8 = 0x02;
pub const MOD_ALT: u8 = 0x04;
pub const MOD_META: u8 = 0x08;

/// Outcome of one dispatched event.
#[derive(Debug, Clone, Default)]
pub struct EventResult {
    pub handled: bool,
    pub default_prevented: bool,
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum Target {
    Element(String),
    Document,
    Window,
}

fn ancestor_paths(path: &str) -> Vec<String> {
    let mut out = vec![String::from(path)];
    let mut cur = String::from(path);
    while let Some(i) = cur.rfind('/') {
        cur.truncate(i);
        out.push(cur.clone());
    }
    if !path.is_empty() {
        out.push(String::new());
    }
    out
}

fn char_count(s: &str) -> usize {
    s.chars().count()
}
fn slice_chars(s: &str, a: usize, b: usize) -> String {
    s.chars().skip(a).take(b.saturating_sub(a)).collect()
}
fn byte_at_char(s: &str, n: usize) -> usize {
    s.char_indices().nth(n).map(|(i, _)| i).unwrap_or(s.len())
}

/// The dispatcher + hook functions installed once per page.
/// ES5-ish on purpose (the engine's sweet spot).
const INSTALL_JS: &str = r#"
// OOM slice 3: dispatcher helpers live at window level and
// the event methods are shared `this`-based functions. The
// old dispatcher declared entryFn/entryCapture/fire inside
// itself and created preventDefault/stopPropagation closures
// capturing its call scope (which held the event): scope ->
// nested functions -> captured scope, plus event ->
// preventDefault -> scope -> event. Every dispatched event
// leaked its dispatcher scope. Nothing here captures a
// per-event scope now.
window.__lena_ev_prevent_default = function() {
  if (this && this.cancelable) { this.defaultPrevented = true; }
};
window.__lena_ev_stop = function() { if (this) { this.__stop = true; } };
window.__lena_ev_stop_imm = function() {
  if (this) { this.__stop = true; this.__stopImm = true; }
};
window.__lena_entry_fn = function(e) {
  if (typeof e === 'function') { return e; }
  if (e && typeof e === 'object') {
    if (typeof e.fn === 'function') { return e.fn; }
    if (typeof e.listener === 'function') { return e.listener; }
    if (typeof e.handler === 'function') { return e.handler; }
    if (typeof e.callback === 'function') { return e.callback; }
    if (typeof e.handleEvent === 'function') { return e.handleEvent; }
  }
  return null;
};
window.__lena_entry_capture = function(e) {
  if (e && typeof e === 'object') {
    if (e.capture) { return true; }
    if (e.options && e.options.capture) { return true; }
  }
  return false;
};
window.__lena_fire = function(ev, node, phase) {
  ev.currentTarget = node;
  ev.eventPhase = phase;
  var key = '__listeners_' + ev.type;
  var list = node[key];
  if (list && list.length) {
    var copy = [];
    for (var i = 0; i < list.length; i++) { copy.push(list[i]); }
    for (var j = 0; j < copy.length; j++) {
      if (ev.__stopImm) { break; }
      var entry = copy[j];
      var cap = window.__lena_entry_capture(entry);
      if (phase === 1 && !cap) { continue; }
      if (phase === 3 && cap) { continue; }
      var fn = window.__lena_entry_fn(entry);
      if (!fn) { continue; }
      ev.__handled = ev.__handled + 1;
      try {
        var r = fn.call(node, ev);
        if (r === false) { ev.preventDefault(); }
      } catch (err) {
        console.log('Uncaught in ' + ev.type + ' handler: ' + err);
      }
      if (entry && typeof entry === 'object' && entry.once) {
        var kept = [];
        for (var k = 0; k < list.length; k++) {
          if (list[k] !== entry) { kept.push(list[k]); }
        }
        node[key] = kept;
        list = kept;
      }
    }
  }
  if (phase !== 1 && !ev.__stopImm) {
    var prop = node['on' + ev.type];
    if (typeof prop === 'function') {
      ev.__handled = ev.__handled + 1;
      try {
        var r2 = prop.call(node, ev);
        if (r2 === false) { ev.preventDefault(); }
      } catch (err2) {
        console.log('Uncaught in on' + ev.type + ' handler: ' + err2);
      }
    }
  }
};
window.__lena_dispatch = function(path, ev, bubbles) {
  ev.__handled = 0;
  if (!ev.preventDefault) {
    ev.preventDefault = window.__lena_ev_prevent_default;
    ev.stopPropagation = window.__lena_ev_stop;
    ev.stopImmediatePropagation = window.__lena_ev_stop_imm;
  }
  var n = path.length;
  if (bubbles) {
    for (var a = n - 1; a >= 1; a--) {
      window.__lena_fire(ev, path[a], 1);
      if (ev.__stop) { ev.currentTarget = null; ev.eventPhase = 0; return ev.__handled; }
    }
  }
  window.__lena_fire(ev, path[0], 2);
  if (bubbles && !ev.__stop) {
    for (var b = 1; b < n; b++) {
      window.__lena_fire(ev, path[b], 3);
      if (ev.__stop) { break; }
    }
  }
  ev.currentTarget = null;
  ev.eventPhase = 0;
  return ev.__handled;
};
window.__lena_req_push = function(kind, el, a, b) {
  if (!window.__lena_req) { window.__lena_req = []; }
  window.__lena_req.push({kind: kind, el: el, a: a, b: b});
};
window.__lena_fn_focus = function() { window.__lena_req_push('focus', this, null, null); };
window.__lena_fn_blur = function() { window.__lena_req_push('blur', this, null, null); };
window.__lena_fn_click = function() { window.__lena_req_push('click', this, null, null); };
window.__lena_fn_fullscreen = function() { window.__lena_req_push('fullscreen', this, null, null); return (typeof Promise !== 'undefined') ? Promise.resolve() : undefined; };
window.__lena_fn_scroll_into_view = function() { window.__lena_req_push('scrollIntoView', this, null, null); };
window.__lena_fn_set_selection = function(a, b) { window.__lena_req_push('setSelectionRange', this, a, b); };
window.__lena_fn_select = function() { window.__lena_req_push('select', this, null, null); };
window.__lena_fn_dispatch_event = function(ev) {
  window.__lena_req_push('dispatch', this, ev, null);
  return true;
};
window.__lena_fn_rect = function() {
  if (this.__lena_rect) { return this.__lena_rect; }
  return {x:0, y:0, width:0, height:0, top:0, left:0, right:0, bottom:0};
};
window.__lena_fn_submit = function() { window.__lena_req_push('submit', this, null, null); };
window.__lena_fn_play = function() { window.__lena_req_push('videoPlay', this, null, null); return (typeof Promise !== 'undefined') ? Promise.resolve() : undefined; };
window.__lena_fn_pause = function() { window.__lena_req_push('videoPause', this, null, null); };
window.__lena_fn_can_play = function(t) {
  t = String(t || '').toLowerCase();
  if (t.indexOf('video/webm') === 0) {
    if (t.indexOf('vp9') >= 0 || t.indexOf('av01') >= 0 || t.indexOf('avc') >= 0) { return ''; }
    // VP8 video is decoded; Opus/Vorbis audio is inventoried
    // but silent for now, so audio codecs alone are 'maybe'.
    if (t.indexOf('vp8') >= 0) { return 'probably'; }
    return 'maybe';
  }
  return '';
};
window.__lena_fn_reset = function() { window.__lena_req_push('reset', this, null, null); };
window.__lena_fn_exit_fullscreen = function() { window.__lena_req_push('exitFullscreen', null, null, null); return (typeof Promise !== 'undefined') ? Promise.resolve() : undefined; };
window.__lena_fn_has_focus = function() { return true; };
window.__lena_fn_scroll_to = function(x, y) { window.__lena_req_push('scrollTo', null, x, y); };
window.__lena_fn_scroll_by = function(x, y) { window.__lena_req_push('scrollBy', null, x, y); };
if (typeof window.requestAnimationFrame !== 'function') {
  window.requestAnimationFrame = function(cb) {
    return setTimeout(function() { cb(Date.now()); }, 16);
  };
  window.cancelAnimationFrame = function(id) { clearTimeout(id); };
}
if (typeof window.performance === 'undefined') {
  window.performance = { now: function() { return Date.now(); } };
}
"#;

impl Browser {
    // ---- DOM snapshots -------------------------------------------------
    fn elem_snapshot(&self, path: &str) -> Option<(String, Vec<(String, String)>, String)> {
        let doc_rc = self.document.as_ref()?;
        let doc = doc_rc.lock();
        let e = html::element_at(&doc, path)?;
        Some((e.tag.clone(), e.attributes.clone(), html::text_content(e)))
    }
    fn tag_of(&self, path: &str) -> Option<String> {
        // Direct lookup, not elem_snapshot: that clones the
        // attribute list and the whole subtree text, and
        // tag_of is called per element in sweeps and per
        // ancestor in editing checks (OOM slice 2).
        let doc_rc = self.document.as_ref()?;
        let doc = doc_rc.lock();
        html::element_at(&doc, path).map(|e| e.tag.clone())
    }
    fn attr_of(&self, path: &str, name: &str) -> Option<String> {
        let doc_rc = self.document.as_ref()?;
        let doc = doc_rc.lock();
        html::element_at(&doc, path)
            .and_then(|e| e.get_attr(name).map(String::from))
    }
    fn has_attr(&self, path: &str, name: &str) -> bool {
        self.attr_of(path, name).is_some()
    }
    fn is_disabled(&self, path: &str) -> bool {
        self.has_attr(path, "disabled")
    }
    fn input_type(&self, path: &str) -> String {
        self.attr_of(path, "type")
            .unwrap_or_else(|| String::from("text"))
            .to_ascii_lowercase()
    }
    fn is_content_editable(&self, path: &str) -> bool {
        for p in ancestor_paths(path) {
            if let Some(v) = self.attr_of(&p, "contenteditable") {
                let v = v.to_ascii_lowercase();
                return v.is_empty() || v == "true" || v == "plaintext-only";
            }
        }
        false
    }
    /// Text-editable kind: "input" | "textarea" | "contenteditable".
    fn text_edit_kind(&self, path: &str) -> Option<&'static str> {
        if self.is_disabled(path) || self.has_attr(path, "readonly") {
            return None;
        }
        match self.tag_of(path).as_deref() {
            Some("textarea") => Some("textarea"),
            Some("input") => match self.input_type(path).as_str() {
                "text" | "search" | "password" | "email" | "url" | "tel"
                | "number" | "date" | "time" | "month" | "week" | "color" => Some("input"),
                _ => None,
            },
            _ if self.is_content_editable(path) => Some("contenteditable"),
            _ => None,
        }
    }
    fn is_focusable(&self, path: &str) -> bool {
        if self.is_disabled(path) {
            return false;
        }
        if let Some(ti) = self.attr_of(path, "tabindex") {
            if let Ok(n) = ti.trim().parse::<i32>() {
                return n >= 0;
            }
        }
        match self.tag_of(path).as_deref() {
            Some("a") | Some("area") => self.has_attr(path, "href"),
            Some("button") | Some("select") | Some("textarea") => true,
            Some("input") => self.input_type(path) != "hidden",
            _ => self.is_content_editable(path),
        }
    }
    fn all_paths(&self) -> Vec<String> {
        fn walk(e: &html::Element, path: &str, out: &mut Vec<String>) {
            out.push(String::from(path));
            for (i, c) in e.children.iter().enumerate() {
                if let html::Node::Element(ce) = c {
                    let cp = if path.is_empty() {
                        alloc::format!("{}", i)
                    } else {
                        alloc::format!("{}/{}", path, i)
                    };
                    walk(ce, &cp, out);
                }
            }
        }
        let mut out = Vec::new();
        if let Some(doc_rc) = &self.document {
            walk(&doc_rc.lock().root, "", &mut out);
        }
        out
    }
    fn focusable_paths(&self) -> Vec<String> {
        let mut positive: Vec<(i32, usize, String)> = Vec::new();
        let mut normal: Vec<String> = Vec::new();
        for (idx, p) in self.all_paths().into_iter().enumerate() {
            if !self.is_focusable(&p) {
                continue;
            }
            match self.attr_of(&p, "tabindex").and_then(|t| t.trim().parse::<i32>().ok()) {
                Some(n) if n > 0 => positive.push((n, idx, p)),
                _ => normal.push(p),
            }
        }
        positive.sort_by_key(|(n, idx, _)| (*n, *idx));
        positive.into_iter().map(|(_, _, p)| p).chain(normal).collect()
    }
    fn body_path(&self) -> Option<String> {
        let doc_rc = self.document.as_ref()?;
        html::find_first_tag(&doc_rc.lock(), "body")
    }
    fn value_of(&self, path: &str) -> String {
        match self.tag_of(path).as_deref() {
            Some("textarea") => self
                .attr_of(path, "value")
                .unwrap_or_else(|| self.elem_snapshot(path).map(|(_, _, t)| t).unwrap_or_default()),
            Some("select") => self.attr_of(path, "value").unwrap_or_else(|| {
                self.select_options(path)
                    .first()
                    .map(|(v, _)| v.clone())
                    .unwrap_or_default()
            }),
            Some("input") => self.attr_of(path, "value").unwrap_or_default(),
            _ => self.elem_snapshot(path).map(|(_, _, t)| t).unwrap_or_default(),
        }
    }
    fn set_value(&mut self, path: &str, value: &str) {
        let tag = self.tag_of(path).unwrap_or_default();
        if let Some(doc_rc) = self.document.clone() {
            let mut doc = doc_rc.lock();
            if let Some(e) = html::element_at_mut(&mut doc, path) {
                match tag.as_str() {
                    "textarea" => {
                        html::set_attr(e, "value", value);
                        html::set_text_content(e, value);
                    }
                    "input" | "select" => html::set_attr(e, "value", value),
                    _ => html::set_text_content(e, value),
                }
            }
        }
        self.sync_selection_props();
    }
    fn select_options(&self, path: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Some(doc_rc) = &self.document {
            let doc = doc_rc.lock();
            if let Some(e) = html::element_at(&doc, path) {
                for c in &e.children {
                    if let html::Node::Element(ce) = c {
                        if ce.tag == "option" {
                            let text = html::text_content(ce);
                            let v = ce.get_attr("value").map(String::from).unwrap_or_else(|| text.clone());
                            out.push((v, text));
                        }
                    }
                }
            }
        }
        out
    }
    fn checked_of(&mut self, path: &str) -> bool {
        // Attr-backed, matching the native `checked` getter;
        // JS writes to el.checked update the attribute too.
        self.has_attr(path, "checked")
    }
    fn set_checked(&mut self, path: &str, on: bool) {
        if let Some(doc_rc) = self.document.clone() {
            let mut doc = doc_rc.lock();
            if let Some(e) = html::element_at_mut(&mut doc, path) {
                if on {
                    html::set_attr(e, "checked", "");
                } else {
                    e.attributes.retain(|(k, _)| k != "checked");
                }
            }
        }
    }

    fn sync_title(&mut self) {
        if let Some(doc_rc) = &self.document {
            let doc = doc_rc.lock();
            if let Some(p) = html::find_first_tag(&doc, "title") {
                if let Some(e) = html::element_at(&doc, &p) {
                    let t = html::text_content(e);
                    if !t.trim().is_empty() {
                        self.title = String::from(t.trim());
                    }
                }
            }
        }
    }

    // ---- hook installation ---------------------------------------------
    fn wrapper_prop(&mut self, path: &str, name: &str) -> js::Value {
        match self.js.as_mut() {
            Some(ctx) => match ctx.element_wrapper(path) {
                js::Value::Object(o) => o.lock().get(name),
                _ => js::Value::Undefined,
            },
            None => js::Value::Undefined,
        }
    }
    fn set_wrapper_prop(&mut self, path: &str, name: &str, v: js::Value) {
        if let Some(ctx) = self.js.as_mut() {
            if let js::Value::Object(o) = ctx.element_wrapper(path) {
                o.lock().set(name, v);
            }
        }
    }
    fn global_value(&mut self, name: &str) -> js::Value {
        match self.js.as_mut() {
            Some(ctx) => ctx.get(name),
            None => js::Value::Undefined,
        }
    }
    fn document_value(&mut self) -> js::Value {
        self.global_value("document")
    }
    fn window_value(&mut self) -> js::Value {
        self.global_value("window")
    }
    fn set_obj_prop(v: &js::Value, name: &str, val: js::Value) {
        if let js::Value::Object(o) = v {
            o.lock().set(name, val);
        }
    }

    /// Install the dispatcher and per-element/document/window hook
    /// properties (focus/blur/click/requestFullscreen/
    /// getBoundingClientRect/dispatchEvent, activeElement,
    /// innerWidth/scrollY, form submit/reset, initial form-control
    /// properties). Idempotent; called on navigate, after scripts,
    /// after timer/dispatch DOM changes.
    /// Hash of the DOM structure the hook install and image
    /// sweep depend on: element tags in document order (with
    /// nesting), form-control `type`s, img `src`s, inline
    /// `style` attributes and `<style>` texts. Text content
    /// is deliberately excluded — typing changes text every
    /// keystroke and neither sweep cares.
    fn dom_signature(&self, images: bool) -> u64 {
        fn mix(h: &mut u64, bytes: &[u8]) {
            for &b in bytes {
                *h ^= b as u64;
                *h = h.wrapping_mul(0x100000001b3);
            }
            *h ^= 0xff;
            *h = h.wrapping_mul(0x100000001b3);
        }
        fn walk(elem: &html::Element, images: bool, h: &mut u64) {
            mix(h, elem.tag.as_bytes());
            if let Some(t) = elem.get_attr("type") {
                mix(h, t.as_bytes());
            }
            if images {
                if elem.tag == "img" {
                    if let Some(src) = elem.get_attr("src") {
                        mix(h, src.as_bytes());
                    }
                }
                if let Some(style) = elem.get_attr("style") {
                    mix(h, style.as_bytes());
                }
                if elem.tag == "style" {
                    for child in &elem.children {
                        if let html::Node::Text(t) = child {
                            mix(h, t.as_bytes());
                        }
                    }
                }
            }
            for child in &elem.children {
                if let html::Node::Element(e) = child {
                    walk(e, images, h);
                }
            }
            mix(h, b"</>");
        }
        let mut h: u64 = 0xcbf29ce484222325;
        if let Some(doc_rc) = &self.document {
            let doc = doc_rc.lock();
            if images {
                for sheet in &doc.stylesheets {
                    mix(&mut h, sheet.content.as_bytes());
                }
            }
            walk(&doc.root, images, &mut h);
        }
        h
    }

    pub fn install_hooks(&mut self) {
        if self.js.is_none() {
            return;
        }
        // Skip the per-element sweep when the DOM structure
        // is unchanged since the last install (the typing
        // case). Honest limit: a script that deletes a hook
        // property (el.focus) does not get it restored until
        // the structure next changes.
        let sig = self.dom_signature(false);
        if sig == self.hooks_sig
            && matches!(self.global_value("__lena_dispatch"), js::Value::Function(_))
        {
            self.sync_window_props();
            return;
        }
        self.hooks_sig = sig;
        if !matches!(self.global_value("__lena_dispatch"), js::Value::Function(_)) {
            if let Some(ctx) = self.js.as_mut() {
                let _ = ctx.run(INSTALL_JS.as_bytes());
            }
        }
        // Hook function values created by INSTALL_JS.
        let fns: Vec<(&str, js::Value)> = [
            ("requestFullscreen", "__lena_fn_fullscreen"),
            ("focus", "__lena_fn_focus"),
            ("blur", "__lena_fn_blur"),
            ("click", "__lena_fn_click"),
            ("scrollIntoView", "__lena_fn_scroll_into_view"),
            ("setSelectionRange", "__lena_fn_set_selection"),
            ("select", "__lena_fn_select"),
            ("getBoundingClientRect", "__lena_fn_rect"),
        ]
        .iter()
        .map(|(name, g)| (*name, self.global_value(g)))
        .collect();
        let submit_fn = self.global_value("__lena_fn_submit");
        let reset_fn = self.global_value("__lena_fn_reset");
        for path in self.all_paths() {
            for (name, f) in &fns {
                if matches!(self.wrapper_prop(&path, name), js::Value::Undefined) {
                    self.set_wrapper_prop(&path, name, f.clone());
                }
            }
            let tag = self.tag_of(&path).unwrap_or_default();
            if tag == "video" || tag == "audio" {
                for (name, g) in [
                    ("play", "__lena_fn_play"),
                    ("pause", "__lena_fn_pause"),
                    ("canPlayType", "__lena_fn_can_play"),
                ] {
                    if matches!(self.wrapper_prop(&path, name), js::Value::Undefined) {
                        let f = self.global_value(g);
                        self.set_wrapper_prop(&path, name, f);
                    }
                }
            }
            if tag == "form" {
                for (name, f) in [("submit", &submit_fn), ("requestSubmit", &submit_fn), ("reset", &reset_fn)] {
                    if matches!(self.wrapper_prop(&path, name), js::Value::Undefined) {
                        self.set_wrapper_prop(&path, name, f.clone());
                    }
                }
            }
            // Record the initial value once per element (form
            // reset). checked/disabled/type/name/selection are
            // native attr-backed getters in js.rs — do not shadow
            // them with stored properties.
            if matches!(tag.as_str(), "input" | "textarea" | "select" | "button")
                && matches!(self.wrapper_prop(&path, "__lena_synced"), js::Value::Undefined)
            {
                let initial = self.value_of(&path);
                self.set_wrapper_prop(&path, "__lena_initial_value", js::Value::String(initial.clone()));
                let len = char_count(&initial) as f64;
                self.set_wrapper_prop(&path, "__sel_start", js::Value::Number(len));
                self.set_wrapper_prop(&path, "__sel_end", js::Value::Number(len));
                self.set_wrapper_prop(&path, "__lena_synced", js::Value::Boolean(true));
            }
        }
        // document / window hooks.
        let doc = self.document_value();
        let exit_fs = self.global_value("__lena_fn_exit_fullscreen");
        let has_focus = self.global_value("__lena_fn_has_focus");
        if let js::Value::Object(o) = &doc {
            let mut o = o.lock();
            if matches!(o.get("exitFullscreen"), js::Value::Undefined) {
                o.set("exitFullscreen", exit_fs);
            }
            if matches!(o.get("hasFocus"), js::Value::Undefined) {
                o.set("hasFocus", has_focus);
            }
            if matches!(o.get("fullscreenElement"), js::Value::Undefined) {
                o.set("fullscreenElement", js::Value::Null);
            }
        }
        let win = self.window_value();
        let scroll_to = self.global_value("__lena_fn_scroll_to");
        let scroll_by = self.global_value("__lena_fn_scroll_by");
        if let js::Value::Object(o) = &win {
            let mut o = o.lock();
            if matches!(o.get("scrollTo"), js::Value::Undefined) {
                o.set("scrollTo", scroll_to);
            }
            if matches!(o.get("scrollBy"), js::Value::Undefined) {
                o.set("scrollBy", scroll_by);
            }
            o.set("devicePixelRatio", js::Value::Number(1.0));
        }
        self.sync_window_props();
        self.sync_active_element();
    }

    fn sync_window_props(&mut self) {
        let win = self.window_value();
        Self::set_obj_prop(&win, "innerWidth", js::Value::Number(self.config.viewport_width as f64));
        Self::set_obj_prop(&win, "innerHeight", js::Value::Number(self.config.viewport_height as f64));
        Self::set_obj_prop(&win, "scrollX", js::Value::Number(0.0));
        Self::set_obj_prop(&win, "scrollY", js::Value::Number(self.scroll_y as f64));
        Self::set_obj_prop(&win, "pageXOffset", js::Value::Number(0.0));
        Self::set_obj_prop(&win, "pageYOffset", js::Value::Number(self.scroll_y as f64));
    }
    fn sync_active_element(&mut self) {
        // document.activeElement is synthesized in js.rs from
        // its active_path, which set_focus keeps in sync via
        // JsContext::set_focus_path. Nothing stored here (a
        // stored property would shadow the native getter).
    }
    /// Adopt a focus change made JS-side through the native
    /// el.focus()/blur() (elements created since the last hook
    /// install, or native dispatchEvent handlers), so keyboard
    /// input follows document.activeElement.
    fn sync_focus_from_js(&mut self) {
        let doc = self.document_value();
        let active = match self.js.as_mut() {
            Some(ctx) => ctx.get_member(&doc, "activeElement").unwrap_or(js::Value::Null),
            None => return,
        };
        let path = self.path_of_wrapper(&active);
        let path = path.filter(|p| Some(p) != self.body_path().as_ref());
        if path != self.focus_path {
            if let Some(p) = &path {
                if self.is_focusable(p) || self.text_edit_kind(p).is_some() {
                    self.focus_path = path.clone();
                    self.caret = char_count(&self.value_of(p));
                    self.sel_anchor = None;
                    self.edit_dirty = false;
                    self.render_context.focus_path = path.clone();
                    self.sync_selection_props();
                }
            } else if self.focus_path.is_some() {
                self.focus_path = None;
                self.render_context.focus_path = self.a11y_focus_path();
            }
        }
    }
    fn sync_selection_props(&mut self) {
        if let Some(p) = self.focus_path.clone() {
            let (a, b) = self.selection_range();
            self.set_wrapper_prop(&p, "__sel_start", js::Value::Number(a as f64));
            self.set_wrapper_prop(&p, "__sel_end", js::Value::Number(b as f64));
        }
    }
    fn selection_range(&self) -> (usize, usize) {
        match self.sel_anchor {
            Some(a) => (a.min(self.caret), a.max(self.caret)),
            None => (self.caret, self.caret),
        }
    }

    /// Refresh getBoundingClientRect/offset*/client* backing
    /// values from the layout tree (viewport coordinates).
    fn sync_rects(&mut self) {
        if self.js.is_none() {
            return;
        }
        fn walk(
            b: &layout::LayoutBox,
            ox: f32,
            oy: f32,
            out: &mut Vec<(String, f32, f32, f32, f32)>,
        ) {
            let ax = b.x + ox;
            let ay = b.y + oy;
            if let Some(p) = &b.dom_path {
                if b.width > 0.0 || b.height > 0.0 {
                    out.push((p.clone(), ax, ay, b.width, b.height));
                }
            }
            for c in &b.children {
                walk(c, ax, ay, out);
            }
        }
        let mut rects = Vec::new();
        if let Some(tree) = &self.render_context.layout_tree {
            walk(&tree.root, 0.0, -self.scroll_y, &mut rects);
        }
        // Deepest/last box for a path wins (text boxes share the
        // parent path and come after it).
        for (path, x, y, w, h) in rects {
            // Reuse the existing __lena_rect object and skip
            // property writes whose value is unchanged: most
            // elements do not move when one character is typed,
            // and each write was a BTreeMap insert with a fresh
            // key string (OOM slice 2).
            let existing = self.wrapper_prop(&path, "__lena_rect");
            let rect = match &existing {
                js::Value::Object(_) => existing.clone(),
                _ => js::Value::Object(Arc::new(Mutex::new(js::JsObject::new()))),
            };
            let mut changed = !matches!(existing, js::Value::Object(_));
            for (k, v) in [
                ("x", x), ("y", y), ("width", w), ("height", h),
                ("left", x), ("top", y), ("right", x + w), ("bottom", y + h),
            ] {
                let cur = match &rect {
                    js::Value::Object(o) => o.lock().get(k),
                    _ => js::Value::Undefined,
                };
                if !matches!(cur, js::Value::Number(n) if n == v as f64) {
                    Self::set_obj_prop(&rect, k, js::Value::Number(v as f64));
                    changed = true;
                }
            }
            if changed {
                self.set_wrapper_prop(&path, "__lena_rect", rect);
                self.set_wrapper_prop(&path, "offsetWidth", js::Value::Number(w as f64));
                self.set_wrapper_prop(&path, "offsetHeight", js::Value::Number(h as f64));
                self.set_wrapper_prop(&path, "clientWidth", js::Value::Number(w as f64));
                self.set_wrapper_prop(&path, "clientHeight", js::Value::Number(h as f64));
                self.set_wrapper_prop(&path, "offsetLeft", js::Value::Number(x as f64));
                self.set_wrapper_prop(&path, "offsetTop", js::Value::Number((y + self.scroll_y) as f64));
            }
        }
    }

    /// Draw the text caret (and selection) over the rendered page
    /// for the focused editable element. Layout/render slices own
    /// the control chrome; this only adds the caret line.
    fn draw_caret(&mut self) {
        let Some(path) = self.focus_path.clone() else { return };
        if self.text_edit_kind(&path).is_none() {
            return;
        }
        let Some((bx, by, bw, bh, pad_l, font)) = self.box_geometry(&path) else { return };
        let value = self.value_of(&path);
        let (sel_a, sel_b) = self.selection_range();
        // Line containing the caret (textarea/contentEditable).
        let upto = slice_chars(&value, 0, self.caret.min(char_count(&value)));
        let line = upto.matches('\n').count();
        let line_start = upto.rfind('\n').map(|i| char_count(&upto[..i]) + 1).unwrap_or(0);
        let prefix = slice_chars(&value, line_start, self.caret.min(char_count(&value)));
        let masked = if self.tag_of(&path).as_deref() == Some("input")
            && self.input_type(&path) == "password"
        {
            "*".repeat(char_count(&prefix))
        } else {
            prefix
        };
        let text_w = layout::measure_text_width(&masked, font);
        let line_h = (font * 1.2).max(12.0);
        let cx = (bx + pad_l + text_w).min(bx + bw - 2.0);
        let cy = by + 2.0 + line as f32 * line_h;
        if cy > by + bh {
            return;
        }
        if let Some(fb) = self.render_context.framebuffer.as_mut() {
            if sel_b > sel_a {
                // Selection highlight on the caret line (approx).
                let sel_prefix = slice_chars(&value, line_start, sel_a.max(line_start));
                let sx = bx + pad_l + layout::measure_text_width(&sel_prefix, font);
                let sel_text = slice_chars(&value, sel_a, sel_b);
                let sw = layout::measure_text_width(&sel_text, font);
                fb.fill_rect(sx as i32, cy as i32, sw.max(2.0) as u32, line_h as u32, 0xFFBDD7FF);
            }
            fb.fill_rect(cx as i32, cy as i32, 2, line_h as u32, 0xFF000000);
        }
    }
    /// (x, y viewport, w, h, padding-left, font-size) of an element box.
    fn box_geometry(&self, path: &str) -> Option<(f32, f32, f32, f32, f32, f32)> {
        fn find(
            b: &layout::LayoutBox,
            path: &str,
            ox: f32,
            oy: f32,
        ) -> Option<(f32, f32, f32, f32, f32, f32)> {
            let ax = b.x + ox;
            let ay = b.y + oy;
            for c in b.children.iter().rev() {
                if let Some(r) = find(c, path, ax, ay) {
                    return Some(r);
                }
            }
            if b.dom_path.as_deref() == Some(path) && (b.width > 0.0 || b.height > 0.0) && b.text.is_none() {
                return Some((ax, ay, b.width, b.height, b.padding.left, b.styles.font_size));
            }
            None
        }
        let tree = self.render_context.layout_tree.as_ref()?;
        find(&tree.root, path, 0.0, -self.scroll_y)
    }
    fn scroll_into_view(&mut self, path: &str) {
        if let Some((_, y, _, h, _, _)) = self.box_geometry(path) {
            let vh = self.config.viewport_height as f32;
            if y < 0.0 {
                self.scroll_by(y as i32 - 4, self.config.viewport_height);
            } else if y + h > vh {
                self.scroll_by((y + h - vh) as i32 + 4, self.config.viewport_height);
            }
        }
    }
}

impl Browser {
    // ---- rich event dispatch -------------------------------------------
    fn convert_inline_handler(&mut self, path: &str, type_: &str) {
        let attr = alloc::format!("on{}", type_);
        let Some(code) = self.attr_of(path, &attr) else { return };
        if code.trim().is_empty() {
            return;
        }
        let marker = alloc::format!("__lena_inline_{}", type_);
        if let js::Value::String(prev) = self.wrapper_prop(path, &marker) {
            if prev == code {
                return;
            }
        }
        // Only compile when there is no property handler already
        // (a JS assignment wins over the attribute, as in browsers
        // once the attribute handler has been replaced).
        if matches!(self.wrapper_prop(path, &attr), js::Value::Function(_))
            && matches!(self.wrapper_prop(path, &marker), js::Value::Undefined)
        {
            return;
        }
        let wrapper = match self.js.as_mut() {
            Some(ctx) => ctx.element_wrapper(path),
            None => return,
        };
        if let Some(ctx) = self.js.as_mut() {
            ctx.define("__lena_node", wrapper);
            let src = alloc::format!(
                "__lena_node.{} = function(event) {{ {} }};",
                attr, code
            );
            if ctx.run(src.as_bytes()).is_ok() {
                // marker set below via wrapper prop
            } else {
                println!("[browser] inline {} handler failed to compile at {}", attr, path);
            }
            ctx.define("__lena_node", js::Value::Undefined);
        }
        self.set_wrapper_prop(path, &marker, js::Value::String(code));
    }

    fn dispatch_rich(
        &mut self,
        target: Target,
        type_: &str,
        props: Vec<(&str, js::Value)>,
        bubbles: bool,
    ) -> EventResult {
        self.dispatch_rich_event(target, type_, props, bubbles, None)
    }

    fn dispatch_rich_event(
        &mut self,
        target: Target,
        type_: &str,
        props: Vec<(&str, js::Value)>,
        bubbles: bool,
        existing_event: Option<js::Value>,
    ) -> EventResult {
        let target_path = match &target {
            Target::Element(p) => Some(p.clone()),
            _ => None,
        };
        if self.js.is_none() {
            return EventResult { handled: false, default_prevented: false, target: target_path };
        }
        if !matches!(self.global_value("__lena_dispatch"), js::Value::Function(_)) {
            self.install_hooks();
        }
        // Propagation path: target .. root, document, window.
        let mut nodes: Vec<js::Value> = Vec::new();
        match &target {
            Target::Element(p) => {
                for anc in ancestor_paths(p) {
                    self.convert_inline_handler(&anc, type_);
                    if let Some(ctx) = self.js.as_mut() {
                        nodes.push(ctx.element_wrapper(&anc));
                    }
                }
                nodes.push(self.document_value());
                nodes.push(self.window_value());
            }
            Target::Document => {
                nodes.push(self.document_value());
                nodes.push(self.window_value());
            }
            Target::Window => nodes.push(self.window_value()),
        }
        let event = existing_event.unwrap_or_else(|| {
            js::Value::Object(Arc::new(Mutex::new(js::JsObject::new())))
        });
        Self::set_obj_prop(&event, "type", js::Value::String(String::from(type_)));
        Self::set_obj_prop(&event, "target", nodes[0].clone());
        Self::set_obj_prop(&event, "srcElement", nodes[0].clone());
        Self::set_obj_prop(&event, "currentTarget", js::Value::Null);
        Self::set_obj_prop(&event, "bubbles", js::Value::Boolean(bubbles));
        Self::set_obj_prop(&event, "cancelable", js::Value::Boolean(true));
        Self::set_obj_prop(&event, "defaultPrevented", js::Value::Boolean(false));
        Self::set_obj_prop(&event, "isTrusted", js::Value::Boolean(true));
        Self::set_obj_prop(
            &event,
            "timeStamp",
            js::Value::Number(crate::drivers::timer::ticks() as f64),
        );
        for (k, v) in props {
            Self::set_obj_prop(&event, k, v);
        }
        let path_arr = js::Value::Array(Arc::new(Mutex::new(nodes)));
        // Direct call of the installed dispatcher (OOM slice
        // 2): no per-event tokenise/parse of a call snippet,
        // and no __lena_path/__lena_ev globals for the event
        // to be retained through.
        let dispatcher = self.global_value("__lena_dispatch");
        let window = self.window_value();
        if let Some(ctx) = self.js.as_mut() {
            ctx.needs_rerender = false;
            let _ = ctx.call_function_value(
                &dispatcher,
                window,
                vec![path_arr, event.clone(), js::Value::Boolean(bubbles)],
            );
        }
        let (handled, prevented) = match &event {
            js::Value::Object(o) => {
                let o = o.lock();
                (
                    matches!(o.get("__handled"), js::Value::Number(n) if n > 0.0),
                    matches!(o.get("defaultPrevented"), js::Value::Boolean(true)),
                )
            }
            _ => (false, false),
        };
        // DOM mutations from handlers repaint; new elements get
        // hooks; focus()/requestFullscreen()/dispatchEvent()
        // requests queued by handlers are honoured now.
        let dirty = self.js.as_ref().map(|c| c.needs_rerender).unwrap_or(false);
        if dirty {
            self.load_new_images();
            self.install_hooks();
            self.request_layout_render();
        }
        self.process_js_requests();
        EventResult { handled, default_prevented: prevented, target: target_path }
    }

    fn path_of_wrapper(&mut self, v: &js::Value) -> Option<String> {
        // The wrapper carries its DOM path (DomRef::Element);
        // the old implementation walked every path in the
        // document building wrapper values to compare
        // identity — per keystroke, via sync_focus_from_js.
        // Detached keys ("d3") are not document paths and
        // still return None, as before.
        let o = match v {
            js::Value::Object(o) => o,
            _ => return None,
        };
        let path = match &o.lock().dom {
            Some(js::DomRef::Element(p)) => p.clone(),
            _ => return None,
        };
        if path.is_empty() || path.as_bytes()[0].is_ascii_digit() {
            Some(path)
        } else {
            None
        }
    }

    /// Honour queued JS-side requests (focus/blur/click/
    /// requestFullscreen/scrollIntoView/setSelectionRange/select/
    /// dispatchEvent/form submit+reset/window scroll). These are
    /// deferred to just after the current handler/timer returns,
    /// so e.g. dispatchEvent is not re-entrant.
    pub fn process_js_requests(&mut self) {
        if self.request_depth > 8 {
            return;
        }
        let reqs = match self.window_value() {
            js::Value::Object(o) => {
                let mut o = o.lock();
                let r = o.get("__lena_req");
                o.set("__lena_req", js::Value::Array(Arc::new(Mutex::new(Vec::new()))));
                match r {
                    js::Value::Array(a) => a.lock().clone(),
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        };
        if reqs.is_empty() {
            return;
        }
        self.request_depth += 1;
        for req in reqs {
            let (kind, el, a, b) = match &req {
                js::Value::Object(o) => {
                    let o = o.lock();
                    (
                        o.get("kind").to_string(),
                        o.get("el"),
                        o.get("a"),
                        o.get("b"),
                    )
                }
                _ => continue,
            };
            let path = self.path_of_wrapper(&el);
            match kind.as_str() {
                "focus" => {
                    if let Some(p) = path {
                        self.set_focus(Some(p), false);
                    }
                }
                "blur" => {
                    if path.is_some() && path == self.focus_path {
                        self.set_focus(None, false);
                    }
                }
                "click" => {
                    if let Some(p) = path {
                        self.dispatch_click_path(&p, 0.0, 0.0, 1);
                    }
                }
                "fullscreen" => self.set_fullscreen(true, path),
                "exitFullscreen" => self.set_fullscreen(false, None),
                "scrollIntoView" => {
                    if let Some(p) = path {
                        self.scroll_into_view(&p);
                    }
                }
                "setSelectionRange" => {
                    if path.is_some() && path == self.focus_path {
                        let start = a.to_number().max(0.0) as usize;
                        let end = b.to_number().max(0.0) as usize;
                        self.sel_anchor = Some(start);
                        self.caret = end;
                        self.sync_selection_props();
                        let _ = self.render();
                    }
                }
                "select" => {
                    if let Some(p) = path {
                        self.set_focus(Some(p.clone()), false);
                        let len = char_count(&self.value_of(&p));
                        self.sel_anchor = Some(0);
                        self.caret = len;
                        self.sync_selection_props();
                        let _ = self.render();
                    }
                }
                "dispatch" => {
                    if let Some(p) = path {
                        let (ty, bubbles) = match &a {
                            js::Value::Object(o) => {
                                let o = o.lock();
                                (
                                    o.get("type").to_string(),
                                    matches!(o.get("bubbles"), js::Value::Boolean(true)),
                                )
                            }
                            _ => (String::new(), true),
                        };
                        if !ty.is_empty() && ty != "undefined" {
                            self.dispatch_rich_event(
                                Target::Element(p),
                                &ty,
                                Vec::new(),
                                bubbles,
                                Some(a),
                            );
                        }
                    }
                }
                "submit" => {
                    if let Some(p) = path {
                        self.submit_form(&p);
                    }
                }
                "videoPlay" | "videoPause" => {
                    if let Some(p) = path {
                        let now = crate::drivers::timer::ticks();
                        for v in self.videos.iter_mut() {
                            if v.path == p {
                                if kind == "videoPlay" {
                                    v.player.play(now);
                                } else {
                                    v.player.pause();
                                }
                                println!(
                                    "[browser] video {} {}",
                                    kind,
                                    v.player.status_line()
                                );
                            }
                        }
                        self.sync_video_props();
                        let _ = self.layout();
                        let _ = self.render();
                    }
                }
                "reset" => {
                    if let Some(p) = path {
                        self.reset_form(&p);
                    }
                }
                "scrollTo" => {
                    let y = b.to_number();
                    if y.is_finite() {
                        let dy = y as i32 - self.scroll_y as i32;
                        self.scroll_by(dy, self.config.viewport_height);
                    }
                }
                "scrollBy" => {
                    let y = b.to_number();
                    if y.is_finite() {
                        self.scroll_by(y as i32, self.config.viewport_height);
                    }
                }
                _ => {}
            }
        }
        self.request_depth -= 1;
    }

    // ---- focus ----------------------------------------------------------
    /// Move keyboard focus (None = body). Fires change (if the
    /// value was edited), blur/focusout, focus/focusin.
    pub fn set_focus(&mut self, path: Option<String>, _caret_to_end: bool) -> bool {
        let path = path.filter(|p| self.is_focusable(p) || self.text_edit_kind(p).is_some());
        if path == self.focus_path {
            return false;
        }
        let old = self.focus_path.clone();
        if let Some(old_p) = &old {
            if self.edit_dirty && self.text_edit_kind(old_p).is_some() {
                self.dispatch_rich(Target::Element(old_p.clone()), "change", Vec::new(), true);
            }
        }
        // Blur/focus events + document.activeElement backing are
        // native in js.rs (set_focus_path); relatedTarget is the
        // one field it does not fill.
        if let Some(ctx) = self.js.as_mut() {
            ctx.set_focus_path(path.as_deref());
        }
        self.focus_path = path.clone();
        self.edit_dirty = false;
        self.sel_anchor = None;
        self.caret = match &path {
            Some(p) if self.text_edit_kind(p).is_some() => char_count(&self.value_of(p)),
            _ => 0,
        };
        self.render_context.focus_path = path.clone().or_else(|| self.a11y_focus_path());
        self.sync_selection_props();
        // A focus handler may have moved focus again JS-side.
        self.sync_focus_from_js();
        if let Some(p) = &self.focus_path.clone() {
            self.scroll_into_view(p);
            println!(
                "[browser] focus {} <{}>",
                p,
                self.tag_of(p).unwrap_or_default()
            );
        }
        let _ = self.render();
        true
    }
    fn a11y_focus_path(&self) -> Option<String> {
        let idx = self.a11y_focus?;
        self.a11y_items().get(idx).map(|i| i.dom_path.clone())
    }
    /// Tab / Shift+Tab traversal. Returns true if focus moved.
    pub fn focus_next(&mut self, reverse: bool) -> bool {
        let list = self.focusable_paths();
        if list.is_empty() {
            return false;
        }
        let next = match &self.focus_path {
            Some(cur) => match list.iter().position(|p| p == cur) {
                Some(i) => {
                    if reverse {
                        list[(i + list.len() - 1) % list.len()].clone()
                    } else {
                        list[(i + 1) % list.len()].clone()
                    }
                }
                None => list[0].clone(),
            },
            None => {
                if reverse {
                    list[list.len() - 1].clone()
                } else {
                    list[0].clone()
                }
            }
        };
        self.set_focus(Some(next), false);
        true
    }
    pub fn focused_path(&self) -> Option<String> {
        self.focus_path.clone()
    }
    pub fn is_editing(&self) -> bool {
        match &self.focus_path {
            Some(p) => self.text_edit_kind(p).is_some(),
            None => false,
        }
    }

    // ---- text editing ---------------------------------------------------
    fn push_undo(&mut self, path: &str, before: &str, after: &str, caret_before: usize) {
        self.undo_stack.push((
            String::from(path),
            String::from(before),
            String::from(after),
            caret_before,
            self.caret,
        ));
        if self.undo_stack.len() > 50 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }
    /// Insert text at the caret (replacing any selection) in the
    /// focused editable element. Fires beforeinput/input.
    pub fn insert_text(&mut self, text: &str, input_type: &str) -> bool {
        let Some(path) = self.focus_path.clone() else { return false };
        if self.text_edit_kind(&path).is_none() {
            return false;
        }
        let single_line = self.text_edit_kind(&path) == Some("input");
        let text: String = if single_line {
            text.chars().filter(|c| *c != '\n' && *c != '\r').collect()
        } else {
            String::from(text)
        };
        if text.is_empty() && input_type == "insertText" {
            return false;
        }
        let before_ev = self.dispatch_rich(
            Target::Element(path.clone()),
            "beforeinput",
            vec![
                ("data", js::Value::String(text.clone())),
                ("inputType", js::Value::String(String::from(input_type))),
            ],
            true,
        );
        if before_ev.default_prevented {
            return false;
        }
        let value = self.value_of(&path);
        let (a, b) = self.selection_range();
        let caret_before = self.caret;
        let mut new = slice_chars(&value, 0, a);
        new.push_str(&text);
        new.push_str(&slice_chars(&value, b, char_count(&value)));
        // maxlength
        if let Some(max) = self.attr_of(&path, "maxlength").and_then(|m| m.trim().parse::<usize>().ok()) {
            if char_count(&new) > max {
                new = slice_chars(&new, 0, max);
            }
        }
        self.caret = (a + char_count(&text)).min(char_count(&new));
        self.sel_anchor = None;
        self.set_value(&path, &new);
        self.edit_dirty = true;
        self.push_undo(&path, &value, &new, caret_before);
        self.dispatch_rich(
            Target::Element(path),
            "input",
            vec![
                ("data", js::Value::String(text)),
                ("inputType", js::Value::String(String::from(input_type))),
            ],
            true,
        );
        self.request_layout_render();
        true
    }
    fn delete_range(&mut self, a: usize, b: usize, input_type: &str) -> bool {
        let Some(path) = self.focus_path.clone() else { return false };
        if self.text_edit_kind(&path).is_none() || a >= b {
            return false;
        }
        let before_ev = self.dispatch_rich(
            Target::Element(path.clone()),
            "beforeinput",
            vec![
                ("data", js::Value::Null),
                ("inputType", js::Value::String(String::from(input_type))),
            ],
            true,
        );
        if before_ev.default_prevented {
            return false;
        }
        let value = self.value_of(&path);
        let caret_before = self.caret;
        let mut new = slice_chars(&value, 0, a);
        new.push_str(&slice_chars(&value, b, char_count(&value)));
        self.caret = a;
        self.sel_anchor = None;
        self.set_value(&path, &new);
        self.edit_dirty = true;
        self.push_undo(&path, &value, &new, caret_before);
        self.dispatch_rich(
            Target::Element(path),
            "input",
            vec![
                ("data", js::Value::Null),
                ("inputType", js::Value::String(String::from(input_type))),
            ],
            true,
        );
        self.request_layout_render();
        true
    }
    fn undo(&mut self, redo: bool) -> bool {
        let entry = if redo { self.redo_stack.pop() } else { self.undo_stack.pop() };
        let Some((path, before, after, caret_before, caret_after)) = entry else {
            return false;
        };
        if redo {
            self.set_value(&path, &after);
            self.caret = caret_after;
            self.undo_stack.push((path.clone(), before, after, caret_before, caret_after));
        } else {
            self.set_value(&path, &before);
            self.caret = caret_before;
            self.redo_stack.push((path.clone(), before, after, caret_before, caret_after));
        }
        self.focus_path = Some(path.clone());
        self.sel_anchor = None;
        self.edit_dirty = true;
        self.dispatch_rich(
            Target::Element(path),
            "input",
            vec![("inputType", js::Value::String(String::from(if redo { "historyRedo" } else { "historyUndo" })))],
            true,
        );
        self.request_layout_render();
        true
    }
    fn selected_text(&self) -> String {
        let Some(path) = &self.focus_path else { return String::new() };
        let (a, b) = self.selection_range();
        if a >= b {
            return String::new();
        }
        slice_chars(&self.value_of(path), a, b)
    }
    /// Copy (or cut) the focused editable selection to the system
    /// clipboard, firing copy/cut. Returns the text, if any.
    pub fn copy_selection(&mut self, cut: bool) -> Option<String> {
        let path = self.focus_path.clone()?;
        if self.text_edit_kind(&path).is_none() {
            return None;
        }
        let text = self.selected_text();
        if text.is_empty() {
            return None;
        }
        let data = self.clipboard_data_value(&text);
        let ev = self.dispatch_rich(
            Target::Element(path.clone()),
            if cut { "cut" } else { "copy" },
            vec![("clipboardData", data)],
            true,
        );
        if ev.default_prevented {
            return Some(text);
        }
        crate::platform::clipboard_set(&text);
        if cut {
            let (a, b) = self.selection_range();
            self.delete_range(a, b, "deleteByCut");
        }
        Some(text)
    }
    fn clipboard_data_value(&mut self, text: &str) -> js::Value {
        // {getData(type)->text, setData(type,data), types:[...]}
        // via a tiny snippet so the methods are real JS functions.
        if let Some(ctx) = self.js.as_mut() {
            ctx.define("__lena_clip_text", js::Value::String(String::from(text)));
            let _ = ctx.run(
                b"window.__lena_clip = { types: ['text/plain'], \
                  getData: function(t) { return window.__lena_clip_text; }, \
                  setData: function(t, d) { window.__lena_clip_text = d; } };",
            );
        }
        self.global_value("__lena_clip")
    }
    /// Paste text into the focused editable element (paste event
    /// first; a handler may preventDefault or rewrite the data).
    pub fn paste_text(&mut self, text: &str) -> bool {
        let Some(path) = self.focus_path.clone() else { return false };
        let data = self.clipboard_data_value(text);
        let ev = self.dispatch_rich(
            Target::Element(path),
            "paste",
            vec![("clipboardData", data)],
            true,
        );
        if ev.default_prevented {
            return ev.handled;
        }
        let final_text = match self.global_value("__lena_clip_text") {
            js::Value::String(s) => s,
            _ => String::from(text),
        };
        self.insert_text(&final_text, "insertFromPaste")
    }
}

impl Browser {
    // ---- pointer ---------------------------------------------------------
    fn hit_test(&self, x: f32, y: f32) -> Option<String> {
        let tree = self.render_context.layout_tree.as_ref()?;
        find_click_path(&tree.root, x, y + self.scroll_y, 0.0, 0.0)
            .or_else(|| self.body_path())
    }
    fn pointer_props(
        &self,
        x: f32,
        y: f32,
        button: i32,
        buttons: u8,
        detail: u32,
        mods: u8,
        related: Option<String>,
    ) -> Vec<(&'static str, js::Value)> {
        let mut props = vec![
            ("clientX", js::Value::Number(x as f64)),
            ("clientY", js::Value::Number(y as f64)),
            ("pageX", js::Value::Number(x as f64)),
            ("pageY", js::Value::Number((y + self.scroll_y) as f64)),
            ("screenX", js::Value::Number(x as f64)),
            ("screenY", js::Value::Number(y as f64)),
            ("offsetX", js::Value::Number(x as f64)),
            ("offsetY", js::Value::Number(y as f64)),
            ("button", js::Value::Number(button as f64)),
            ("buttons", js::Value::Number(buttons as f64)),
            ("detail", js::Value::Number(detail as f64)),
            ("shiftKey", js::Value::Boolean(mods & MOD_SHIFT != 0)),
            ("ctrlKey", js::Value::Boolean(mods & MOD_CTRL != 0)),
            ("altKey", js::Value::Boolean(mods & MOD_ALT != 0)),
            ("metaKey", js::Value::Boolean(mods & MOD_META != 0)),
            ("pointerId", js::Value::Number(1.0)),
            ("pointerType", js::Value::String(String::from("mouse"))),
            ("isPrimary", js::Value::Boolean(true)),
        ];
        if let Some(r) = related {
            // relatedTarget wrapper filled by caller via a second
            // dispatch prop replacement is awkward; store path and
            // let dispatch resolve it below.
            props.push(("__related_path", js::Value::String(r)));
        }
        props
    }
    fn resolve_related(&mut self, props: &mut Vec<(&'static str, js::Value)>) {
        for (k, v) in props.iter_mut() {
            if *k == "__related_path" {
                if let js::Value::String(p) = v.clone() {
                    *k = "relatedTarget";
                    *v = match self.js.as_mut() {
                        Some(ctx) => ctx.element_wrapper(&p),
                        None => js::Value::Null,
                    };
                }
            }
        }
    }
    fn dispatch_pointer(
        &mut self,
        type_: &str,
        path: &str,
        x: f32,
        y: f32,
        button: i32,
        buttons: u8,
        detail: u32,
        mods: u8,
        related: Option<String>,
    ) -> EventResult {
        let bubbles = !matches!(type_, "mouseenter" | "mouseleave" | "pointerenter" | "pointerleave");
        let mut props = self.pointer_props(x, y, button, buttons, detail, mods, related);
        self.resolve_related(&mut props);
        self.dispatch_rich(Target::Element(String::from(path)), type_, props, bubbles)
    }

    fn update_hover(&mut self, x: f32, y: f32, mods: u8) -> Option<String> {
        let hit = self.hit_test(x, y);
        if hit != self.hover_path {
            let old = self.hover_path.take();
            if let Some(old_p) = &old {
                self.dispatch_pointer("pointerout", old_p, x, y, -1, self.mouse_buttons, 0, mods, hit.clone());
                self.dispatch_pointer("mouseout", old_p, x, y, -1, self.mouse_buttons, 0, mods, hit.clone());
                // mouseleave on ancestors of old not containing hit
                for anc in ancestor_paths(old_p) {
                    let still = hit
                        .as_ref()
                        .map(|h| ancestor_paths(h).contains(&anc))
                        .unwrap_or(false);
                    if !still {
                        self.dispatch_pointer("pointerleave", &anc, x, y, -1, self.mouse_buttons, 0, mods, hit.clone());
                        self.dispatch_pointer("mouseleave", &anc, x, y, -1, self.mouse_buttons, 0, mods, hit.clone());
                    }
                }
            }
            if let Some(new_p) = &hit {
                self.dispatch_pointer("pointerover", new_p, x, y, -1, self.mouse_buttons, 0, mods, old.clone());
                self.dispatch_pointer("mouseover", new_p, x, y, -1, self.mouse_buttons, 0, mods, old.clone());
                for anc in ancestor_paths(new_p).into_iter().rev() {
                    let was = old
                        .as_ref()
                        .map(|o| ancestor_paths(o).contains(&anc))
                        .unwrap_or(false);
                    if !was {
                        self.dispatch_pointer("pointerenter", &anc, x, y, -1, self.mouse_buttons, 0, mods, old.clone());
                        self.dispatch_pointer("mouseenter", &anc, x, y, -1, self.mouse_buttons, 0, mods, old.clone());
                    }
                }
            }
            self.hover_path = hit.clone();
        }
        hit
    }

    /// Pointer press at viewport coords. button: 0 left, 1 middle,
    /// 2 right (DOM numbering). Fires pointerdown/mousedown, then
    /// the focus/caret default action unless prevented.
    pub fn pointer_down(&mut self, x: f32, y: f32, button: u8, mods: u8) -> EventResult {
        self.sync_focus_from_js();
        self.mouse_pos = (x, y);
        self.mouse_buttons |= 1 << button;
        let Some(hit) = self.update_hover(x, y, mods) else {
            return EventResult::default();
        };
        let detail = self.click_detail(&hit);
        let r1 = self.dispatch_pointer("pointerdown", &hit, x, y, button as i32, self.mouse_buttons, detail, mods, None);
        let r2 = self.dispatch_pointer("mousedown", &hit, x, y, button as i32, self.mouse_buttons, detail, mods, None);
        self.pressed = Some((hit.clone(), button, x, y));
        if button == 0 && !r1.default_prevented && !r2.default_prevented {
            // Focus the nearest focusable ancestor-or-self; a press
            // on plain content blurs.
            let focus_target = ancestor_paths(&hit)
                .into_iter()
                .find(|p| self.is_focusable(p) || self.text_edit_kind(p).is_some());
            match focus_target {
                Some(p) => {
                    if self.focus_path.as_deref() != Some(p.as_str()) {
                        self.set_focus(Some(p.clone()), false);
                    }
                    if self.text_edit_kind(&p).is_some() {
                        self.caret_from_click(&p, x, y);
                        self.sel_anchor = Some(self.caret);
                        self.sync_selection_props();
                        let _ = self.render();
                    }
                }
                None => {
                    if self.focus_path.is_some() {
                        self.set_focus(None, false);
                    }
                }
            }
        }
        EventResult {
            handled: r1.handled || r2.handled,
            default_prevented: r1.default_prevented || r2.default_prevented,
            target: Some(hit),
        }
    }
    fn caret_from_click(&mut self, path: &str, x: f32, _y: f32) {
        let Some((bx, _, _, _, pad_l, font)) = self.box_geometry(path) else { return };
        let value = self.value_of(path);
        let rel = (x - bx - pad_l).max(0.0);
        let mut best = char_count(&value);
        for i in 0..=char_count(&value) {
            let w = layout::measure_text_width(&slice_chars(&value, 0, i), font);
            if w >= rel {
                best = i;
                break;
            }
        }
        self.caret = best;
    }
    fn click_detail(&self, path: &str) -> u32 {
        let now = crate::drivers::timer::ticks();
        match &self.last_click {
            Some((p, t, d)) if p == path && now.saturating_sub(*t) < 500 => (*d % 3) + 1,
            _ => 1,
        }
    }

    /// Pointer move: hover enter/leave, pointermove/mousemove,
    /// HTML5 drag (draggable elements), text-selection drag.
    pub fn pointer_move(&mut self, x: f32, y: f32, buttons: u8, mods: u8) -> EventResult {
        let moved = (x - self.mouse_pos.0).abs() >= 1.0 || (y - self.mouse_pos.1).abs() >= 1.0;
        self.mouse_pos = (x, y);
        self.mouse_buttons = buttons;
        let Some(hit) = self.update_hover(x, y, mods) else {
            return EventResult::default();
        };
        if !moved {
            return EventResult { target: Some(hit), ..Default::default() };
        }
        // HTML5 drag start / dragover.
        if let Some((pressed_path, 0, px, py)) = self.pressed.clone() {
            if !self.dragging
                && ((x - px).abs() > 4.0 || (y - py).abs() > 4.0)
                && self.attr_of(&pressed_path, "draggable").map(|v| v == "true").unwrap_or(false)
            {
                self.dragging = true;
                self.drag_path = Some(pressed_path.clone());
                let dt = self.data_transfer_value();
                self.dispatch_rich(
                    Target::Element(pressed_path),
                    "dragstart",
                    vec![("dataTransfer", dt)],
                    true,
                );
            }
            if self.dragging {
                let dt = self.data_transfer_value();
                self.dispatch_rich(
                    Target::Element(hit.clone()),
                    "dragover",
                    vec![
                        ("dataTransfer", dt),
                        ("clientX", js::Value::Number(x as f64)),
                        ("clientY", js::Value::Number(y as f64)),
                    ],
                    true,
                );
            } else if buttons & 1 != 0 {
                // Text selection drag in the focused editable.
                if let Some(fp) = self.focus_path.clone() {
                    if self.text_edit_kind(&fp).is_some() && self.sel_anchor.is_some() {
                        self.caret_from_click(&fp, x, y);
                        self.sync_selection_props();
                        let _ = self.render();
                    }
                }
            }
        }
        let r1 = self.dispatch_pointer("pointermove", &hit, x, y, -1, buttons, 0, mods, None);
        let r2 = self.dispatch_pointer("mousemove", &hit, x, y, -1, buttons, 0, mods, None);
        EventResult {
            handled: r1.handled || r2.handled,
            default_prevented: r1.default_prevented || r2.default_prevented,
            target: Some(hit),
        }
    }
    fn data_transfer_value(&mut self) -> js::Value {
        if let Some(ctx) = self.js.as_mut() {
            let _ = ctx.run(
                b"if (!window.__lena_dt) { window.__lena_dt = { data: {}, types: [], \
                  dropEffect: 'none', effectAllowed: 'all', \
                  setData: function(t, d) { this.data[t] = d; }, \
                  getData: function(t) { return this.data[t] || ''; }, \
                  clearData: function() { this.data = {}; } }; }",
            );
        }
        self.global_value("__lena_dt")
    }

    /// Pointer release: pointerup/mouseup, then click (left,
    /// on the common ancestor of press/release targets),
    /// dblclick, contextmenu (right), drop/dragend.
    pub fn pointer_up(&mut self, x: f32, y: f32, button: u8, mods: u8) -> EventResult {
        self.mouse_pos = (x, y);
        self.mouse_buttons &= !(1 << button);
        let hit = self.hit_test(x, y);
        let pressed = self.pressed.take();
        let Some(hit) = hit else {
            return EventResult::default();
        };
        let detail = self.click_detail(&hit);
        let r1 = self.dispatch_pointer("pointerup", &hit, x, y, button as i32, self.mouse_buttons, detail, mods, None);
        let r2 = self.dispatch_pointer("mouseup", &hit, x, y, button as i32, self.mouse_buttons, detail, mods, None);
        let mut handled = r1.handled || r2.handled;
        let mut prevented = r1.default_prevented || r2.default_prevented;
        if self.dragging {
            let dt = self.data_transfer_value();
            let drop = self.dispatch_rich(
                Target::Element(hit.clone()),
                "drop",
                vec![
                    ("dataTransfer", dt.clone()),
                    ("clientX", js::Value::Number(x as f64)),
                    ("clientY", js::Value::Number(y as f64)),
                ],
                true,
            );
            handled |= drop.handled;
            if let Some(dp) = self.drag_path.take() {
                self.dispatch_rich(
                    Target::Element(dp),
                    "dragend",
                    vec![("dataTransfer", dt)],
                    true,
                );
            }
            self.dragging = false;
            return EventResult { handled, default_prevented: prevented, target: Some(hit) };
        }
        if button == 2 {
            let r = self.dispatch_pointer("contextmenu", &hit, x, y, 2, self.mouse_buttons, detail, mods, None);
            handled |= r.handled;
            prevented |= r.default_prevented;
        }
        if button == 0 {
            if let Some((pressed_path, 0, _, _)) = pressed {
                // Click target: deepest common ancestor.
                let hit_anc = ancestor_paths(&hit);
                let click_path = ancestor_paths(&pressed_path)
                    .into_iter()
                    .find(|p| hit_anc.contains(p))
                    .unwrap_or_else(|| hit.clone());
                let r = self.dispatch_click_path(&click_path, x, y, detail);
                handled |= r.handled;
                prevented |= r.default_prevented;
                self.last_click = Some((click_path.clone(), crate::drivers::timer::ticks(), detail));
                if detail == 2 {
                    let r = self.dispatch_pointer("dblclick", &click_path, x, y, 0, self.mouse_buttons, detail, mods, None);
                    handled |= r.handled;
                }
            }
        }
        if button == 1 {
            // Middle click: auxclick.
            let r = self.dispatch_pointer("auxclick", &hit, x, y, 1, self.mouse_buttons, detail, mods, None);
            handled |= r.handled;
        }
        EventResult { handled, default_prevented: prevented, target: Some(hit) }
    }

    /// Dispatch `click` on an element and run its default action
    /// (checkbox/radio toggle, label activation, link navigation,
    /// form submit/reset) unless preventDefault was called.
    pub fn dispatch_click_path(&mut self, path: &str, x: f32, y: f32, detail: u32) -> EventResult {
        let r = self.dispatch_pointer("click", path, x, y, 0, self.mouse_buttons, detail, 0, None);
        if !r.default_prevented {
            self.click_default_action_at(path, x, y);
        }
        r
    }
    fn click_default_action_at(&mut self, path: &str, x: f32, y: f32) {
        // Walk up: the clicked node may be inside a button/link/label.
        for anc in ancestor_paths(path) {
            let tag = self.tag_of(&anc).unwrap_or_default();
            match tag.as_str() {
                "input" => {
                    match self.input_type(&anc).as_str() {
                        "checkbox" => {
                            let on = !self.checked_of(&anc);
                            self.set_checked(&anc, on);
                            self.dispatch_rich(Target::Element(anc.clone()), "input", Vec::new(), true);
                            self.dispatch_rich(Target::Element(anc), "change", Vec::new(), true);
                            let _ = self.layout();
                            let _ = self.render();
                        }
                        "radio" => {
                            // Uncheck same-name radios in the page.
                            let name = self.attr_of(&anc, "name").unwrap_or_default();
                            for p in self.all_paths() {
                                if p != anc
                                    && self.tag_of(&p).as_deref() == Some("input")
                                    && self.input_type(&p) == "radio"
                                    && self.attr_of(&p, "name").unwrap_or_default() == name
                                    && !name.is_empty()
                                {
                                    self.set_checked(&p, false);
                                }
                            }
                            self.set_checked(&anc, true);
                            self.dispatch_rich(Target::Element(anc.clone()), "input", Vec::new(), true);
                            self.dispatch_rich(Target::Element(anc), "change", Vec::new(), true);
                            let _ = self.layout();
                            let _ = self.render();
                        }
                        "submit" | "image" => {
                            if let Some(form) = self.form_of(&anc) {
                                self.submit_form(&form);
                            }
                        }
                        "reset" => {
                            if let Some(form) = self.form_of(&anc) {
                                self.reset_form(&form);
                            }
                        }
                        "button" => {}
                        _ => {}
                    }
                    return;
                }
                "button" => {
                    let ty = self
                        .attr_of(&anc, "type")
                        .unwrap_or_else(|| String::from("submit"))
                        .to_ascii_lowercase();
                    if ty == "submit" {
                        if let Some(form) = self.form_of(&anc) {
                            self.submit_form(&form);
                        }
                    } else if ty == "reset" {
                        if let Some(form) = self.form_of(&anc) {
                            self.reset_form(&form);
                        }
                    }
                    return;
                }
                "a" => {
                    if let Some(href) = self.attr_of(&anc, "href") {
                        self.follow_link(&href);
                    }
                    return;
                }
                "label" => {
                    let control = match self.attr_of(&anc, "for") {
                        Some(id) => {
                            let doc_rc = self.document.clone();
                            doc_rc.and_then(|d| html::find_by_id(&d.lock(), &id))
                        }
                        None => self
                            .all_paths()
                            .into_iter()
                            .find(|p| {
                                p.starts_with(&alloc::format!("{}/", anc))
                                    && matches!(self.tag_of(p).as_deref(), Some("input") | Some("select") | Some("textarea") | Some("button"))
                            }),
                    };
                    if let Some(c) = control {
                        self.set_focus(Some(c.clone()), false);
                        self.dispatch_click_path(&c, 0.0, 0.0, 1);
                    }
                    return;
                }
                "video" => {
                    self.video_click(&anc, x, y);
                    return;
                }
                _ => {}
            }
        }
    }
    fn form_of(&self, path: &str) -> Option<String> {
        ancestor_paths(path)
            .into_iter()
            .find(|p| self.tag_of(p).as_deref() == Some("form"))
    }
    fn follow_link(&mut self, href: &str) {
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') {
            return; // fragment: no navigation (anchor scroll TODO)
        }
        if let Some(code) = href.strip_prefix("javascript:") {
            if let Some(ctx) = self.js.as_mut() {
                let _ = ctx.run(code.as_bytes());
            }
            self.install_hooks();
            let _ = self.layout();
            let _ = self.render();
            return;
        }
        if href.starts_with("mailto:") || href.starts_with("tel:") {
            println!("[browser] link not followed: {}", href);
            return;
        }
        let url = resolve_url(&self.current_url, href);
        println!("[browser] following link: {}", url);
        if let Err(e) = self.navigate(&url) {
            println!("[browser] link navigation failed: {:?}", e);
        }
    }
    /// Fire `submit` on a form; unless prevented, navigate to its
    /// action with a GET query built from named controls (POST is
    /// logged and treated as GET — no form POST in the engine yet).
    pub fn submit_form(&mut self, form: &str) {
        let r = self.dispatch_rich(Target::Element(String::from(form)), "submit", Vec::new(), true);
        if r.default_prevented {
            return;
        }
        let action = self.attr_of(form, "action").unwrap_or_default();
        if action.is_empty() {
            println!("[browser] form submit with no action (staying on page)");
            return;
        }
        let mut pairs: Vec<String> = Vec::new();
        for p in self.all_paths() {
            if !p.starts_with(&alloc::format!("{}/", form)) {
                continue;
            }
            let tag = self.tag_of(&p).unwrap_or_default();
            if !matches!(tag.as_str(), "input" | "select" | "textarea") {
                continue;
            }
            let Some(name) = self.attr_of(&p, "name") else { continue };
            if tag == "input" {
                match self.input_type(&p).as_str() {
                    "checkbox" | "radio" => {
                        if !self.checked_of(&p) {
                            continue;
                        }
                    }
                    "submit" | "button" | "reset" | "image" | "file" => continue,
                    _ => {}
                }
            }
            pairs.push(alloc::format!(
                "{}={}",
                js::pct_encode(&name),
                js::pct_encode(&self.value_of(&p))
            ));
        }
        let base = resolve_url(&self.current_url, &action);
        let url = if pairs.is_empty() {
            base
        } else if base.contains('?') {
            alloc::format!("{}&{}", base, pairs.join("&"))
        } else {
            alloc::format!("{}?{}", base, pairs.join("&"))
        };
        println!("[browser] form submit -> {}", url);
        if let Err(e) = self.navigate(&url) {
            println!("[browser] form navigation failed: {:?}", e);
        }
    }
    pub fn reset_form(&mut self, form: &str) {
        let r = self.dispatch_rich(Target::Element(String::from(form)), "reset", Vec::new(), true);
        if r.default_prevented {
            return;
        }
        for p in self.all_paths() {
            if !p.starts_with(&alloc::format!("{}/", form)) {
                continue;
            }
            if matches!(self.tag_of(&p).as_deref(), Some("input") | Some("textarea") | Some("select")) {
                if let js::Value::String(initial) = self.wrapper_prop(&p, "__lena_initial_value") {
                    self.set_value(&p, &initial);
                }
                let checked = self.has_attr(&p, "checked");
                self.set_checked(&p, checked);
            }
        }
        let _ = self.layout();
        let _ = self.render();
    }

    /// Wheel at viewport coords: dispatch `wheel`, then scroll
    /// unless prevented. delta_y positive = scroll down (px).
    pub fn wheel_at(&mut self, x: f32, y: f32, delta_x: f32, delta_y: f32, mods: u8) -> EventResult {
        let hit = self.hit_test(x, y).unwrap_or_default();
        let mut props = self.pointer_props(x, y, -1, self.mouse_buttons, 0, mods, None);
        props.push(("deltaX", js::Value::Number(delta_x as f64)));
        props.push(("deltaY", js::Value::Number(delta_y as f64)));
        props.push(("deltaZ", js::Value::Number(0.0)));
        props.push(("deltaMode", js::Value::Number(0.0)));
        let r = self.dispatch_rich(Target::Element(hit), "wheel", props, true);
        if !r.default_prevented && delta_y != 0.0 {
            self.scroll_by(delta_y as i32, self.config.viewport_height);
        }
        r
    }

    // ---- fullscreen / viewport -------------------------------------------
    pub fn set_fullscreen(&mut self, on: bool, path: Option<String>) {
        if on == self.fullscreen {
            return;
        }
        self.fullscreen = on;
        self.fullscreen_path = if on { path.clone() } else { None };
        let doc = self.document_value();
        let el = match &self.fullscreen_path {
            Some(p) => match self.js.as_mut() {
                Some(ctx) => ctx.element_wrapper(p),
                None => js::Value::Null,
            },
            None => js::Value::Null,
        };
        Self::set_obj_prop(&doc, "fullscreenElement", el);
        println!("[browser] fullscreen {}", if on { "on" } else { "off" });
        self.dispatch_rich(Target::Document, "fullscreenchange", Vec::new(), true);
        self.page_dirty = true;
    }
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }
    /// Resize the page viewport (desktop content area). Reallocates
    /// the framebuffer, re-layouts, fires window `resize`.
    pub fn set_viewport(&mut self, w: u32, h: u32) {
        let w = w.clamp(320, 1920);
        let h = h.clamp(240, 1200);
        if w == self.config.viewport_width && h == self.config.viewport_height {
            return;
        }
        self.config.viewport_width = w;
        self.config.viewport_height = h;
        if let Some(ctx) = self.js.as_mut() {
            ctx.viewport_width = w as f64;
            ctx.viewport_height = h as f64;
        }
        self.render_context.framebuffer = None;
        self.render_context.init_framebuffer(w, h);
        self.sync_window_props();
        if self.document.is_some() {
            let _ = self.layout();
            let _ = self.render();
            self.dispatch_rich(Target::Window, "resize", Vec::new(), false);
        }
        println!("[browser] viewport {}x{}", w, h);
    }
    pub fn viewport(&self) -> (u32, u32) {
        (self.config.viewport_width, self.config.viewport_height)
    }
    pub fn take_page_dirty(&mut self) -> bool {
        let d = self.page_dirty;
        self.page_dirty = false;
        d
    }
}

fn key_code_number(key: &str, text: Option<char>) -> u32 {
    match key {
        "Backspace" => 8,
        "Tab" => 9,
        "Enter" => 13,
        "Shift" => 16,
        "Control" => 17,
        "Alt" => 18,
        "Escape" => 27,
        " " | "Spacebar" => 32,
        "PageUp" => 33,
        "PageDown" => 34,
        "End" => 35,
        "Home" => 36,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Insert" => 45,
        "Delete" => 46,
        "Meta" => 91,
        _ => {
            if let Some(rest) = key.strip_prefix('F') {
                if let Ok(n) = rest.parse::<u32>() {
                    if (1..=12).contains(&n) {
                        return 111 + n;
                    }
                }
            }
            match text {
                Some(c) if c.is_ascii_alphabetic() => c.to_ascii_uppercase() as u32,
                Some(c) if c.is_ascii_digit() => c as u32,
                Some(c) => c as u32,
                None => 0,
            }
        }
    }
}

impl Browser {
    fn key_target(&self) -> Target {
        if let Some(p) = &self.focus_path {
            return Target::Element(p.clone());
        }
        match self.body_path() {
            Some(p) => Target::Element(p),
            None => Target::Document,
        }
    }
    fn dispatch_key_type(
        &mut self,
        type_: &str,
        key: &str,
        code: &str,
        text: Option<char>,
        mods: u8,
        repeat: bool,
    ) -> EventResult {
        let kc = key_code_number(key, text);
        let props = vec![
            ("key", js::Value::String(String::from(key))),
            ("code", js::Value::String(String::from(code))),
            ("keyCode", js::Value::Number(kc as f64)),
            ("which", js::Value::Number(kc as f64)),
            ("charCode", js::Value::Number(if type_ == "keypress" { text.map(|c| c as u32).unwrap_or(0) } else { 0 } as f64)),
            ("repeat", js::Value::Boolean(repeat)),
            ("shiftKey", js::Value::Boolean(mods & MOD_SHIFT != 0)),
            ("ctrlKey", js::Value::Boolean(mods & MOD_CTRL != 0)),
            ("altKey", js::Value::Boolean(mods & MOD_ALT != 0)),
            ("metaKey", js::Value::Boolean(mods & MOD_META != 0)),
            ("location", js::Value::Number(0.0)),
            ("isComposing", js::Value::Boolean(false)),
        ];
        let target = self.key_target();
        self.dispatch_rich(target, type_, props, true)
    }

    /// One physical key press/release. `key` is the DOM key name
    /// ("a", "A", "Enter", "ArrowLeft", " ", ...), `code` the
    /// physical code ("KeyA", "Digit1", "Space", ...), `text` the
    /// printable character it produces, if any. Dispatches
    /// keydown/keypress/keyup and runs the default action
    /// (text editing, Tab traversal, activation, scrolling,
    /// clipboard/undo shortcuts) unless prevented.
    /// Returns true when the desktop should repaint.
    pub fn dispatch_key_event(
        &mut self,
        key: &str,
        code: &str,
        text: Option<char>,
        mods: u8,
        down: bool,
        repeat: bool,
    ) -> bool {
        // One layout+render for the whole key press, not one
        // per dispatched event within it (OOM slice 2).
        self.begin_layout_defer();
        let r = self.dispatch_key_event_inner(key, code, text, mods, down, repeat);
        self.end_layout_defer();
        r
    }
    fn dispatch_key_event_inner(
        &mut self,
        key: &str,
        code: &str,
        text: Option<char>,
        mods: u8,
        down: bool,
        repeat: bool,
    ) -> bool {
        self.sync_focus_from_js();
        if !down {
            let r = self.dispatch_key_type("keyup", key, code, text, mods, repeat);
            // Space activates buttons/checkboxes on keyup.
            let mut acted = false;
            if key == " " && !r.default_prevented {
                if let Some(p) = self.focus_path.clone() {
                    let tag = self.tag_of(&p).unwrap_or_default();
                    let ty = self.input_type(&p);
                    if tag == "button"
                        || (tag == "input" && matches!(ty.as_str(), "checkbox" | "radio" | "submit" | "button" | "reset"))
                    {
                        self.dispatch_click_path(&p, 0.0, 0.0, 1);
                        acted = true;
                    }
                }
            }
            return r.handled || acted;
        }
        let r = self.dispatch_key_type("keydown", key, code, text, mods, repeat);
        if r.default_prevented {
            return true;
        }
        let ctrl = mods & (MOD_CTRL | MOD_META) != 0;
        let shift = mods & MOD_SHIFT != 0;
        if key == "F5" || (ctrl && text.map(|c| c.to_ascii_lowercase()) == Some('r')) {
            if !self.current_url.is_empty() {
                let url = self.current_url.clone();
                let _ = self.navigate(&url);
                return true;
            }
        }
        let focus = self.focus_path.clone();
        let editing = focus.as_ref().map(|p| self.text_edit_kind(p).is_some()).unwrap_or(false);

        // Clipboard / undo / select-all shortcuts.
        if ctrl {
            if let Some(c) = text.map(|c| c.to_ascii_lowercase()) {
                match c {
                    'a' if editing => {
                        if let Some(p) = &focus {
                            self.sel_anchor = Some(0);
                            self.caret = char_count(&self.value_of(p));
                            self.sync_selection_props();
                            let _ = self.render();
                        }
                        return true;
                    }
                    'c' => return self.copy_selection(false).is_some() || r.handled,
                    'x' => return self.copy_selection(true).is_some() || r.handled,
                    'v' => {
                        let text = crate::platform::clipboard_get();
                        if !text.is_empty() {
                            return self.paste_text(&text) || r.handled;
                        }
                        return r.handled;
                    }
                    'z' => return self.undo(shift) || r.handled,
                    'y' => return self.undo(true) || r.handled,
                    _ => return r.handled,
                }
            }
            return r.handled;
        }

        match key {
            "Tab" => {
                if self.focus_next(shift) {
                    return true;
                }
                return r.handled;
            }
            "Escape" => {
                if self.fullscreen {
                    self.set_fullscreen(false, None);
                    return true;
                }
                if editing {
                    self.set_focus(None, false);
                    return true;
                }
                return r.handled;
            }
            "Enter" => {
                if let Some(p) = &focus {
                    match self.text_edit_kind(p) {
                        Some("textarea") | Some("contenteditable") => {
                            return self.insert_text("\n", "insertLineBreak") || r.handled;
                        }
                        Some("input") => {
                            if self.edit_dirty {
                                self.dispatch_rich(Target::Element(p.clone()), "change", Vec::new(), true);
                                self.edit_dirty = false;
                            }
                            if let Some(form) = self.form_of(p) {
                                self.submit_form(&form);
                                return true;
                            }
                            return true;
                        }
                        _ => {}
                    }
                    let tag = self.tag_of(p).unwrap_or_default();
                    if matches!(tag.as_str(), "button" | "a" | "select")
                        || (tag == "input" && matches!(self.input_type(p).as_str(), "checkbox" | "radio" | "submit" | "button"))
                    {
                        self.dispatch_click_path(p, 0.0, 0.0, 1);
                        return true;
                    }
                }
                // Screen-reader stop activation (Stage 76 behaviour).
                if self.a11y_focus.is_some() && self.a11y_activate() {
                    return true;
                }
                return r.handled;
            }
            "Backspace" if editing => {
                let (a, b) = self.selection_range();
                if a < b {
                    return self.delete_range(a, b, "deleteContentBackward") || r.handled;
                }
                if self.caret > 0 {
                    let start = if mods & MOD_ALT != 0 {
                        self.word_boundary(-1)
                    } else {
                        self.caret - 1
                    };
                    return self.delete_range(start, self.caret, "deleteContentBackward") || r.handled;
                }
                return true;
            }
            "Delete" if editing => {
                let (a, b) = self.selection_range();
                if a < b {
                    return self.delete_range(a, b, "deleteContentForward") || r.handled;
                }
                let len = focus.as_ref().map(|p| char_count(&self.value_of(p))).unwrap_or(0);
                if self.caret < len {
                    let end = if mods & MOD_ALT != 0 { self.word_boundary(1) } else { self.caret + 1 };
                    return self.delete_range(self.caret, end, "deleteContentForward") || r.handled;
                }
                return true;
            }
            "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown"
            | "Home" | "End" | "PageUp" | "PageDown" => {
                return self.arrow_key(key, mods) || r.handled;
            }
            " " if !editing => {
                // Space scrolls (shift: up), unless a button-like
                // control is focused (activation on keyup).
                if let Some(p) = &focus {
                    let tag = self.tag_of(p).unwrap_or_default();
                    if tag == "button"
                        || (tag == "input" && matches!(self.input_type(p).as_str(), "checkbox" | "radio" | "submit" | "button" | "reset"))
                    {
                        return true;
                    }
                }
                let dy = if shift {
                    -(self.config.viewport_height as i32 - 60)
                } else {
                    self.config.viewport_height as i32 - 60
                };
                self.scroll_by(dy, self.config.viewport_height);
                return true;
            }
            _ => {}
        }

        // Printable text.
        if let Some(c) = text {
            if c >= ' ' && c != '\u{7f}' && mods & MOD_ALT == 0 {
                let kp = self.dispatch_key_type("keypress", key, code, text, mods, repeat);
                if kp.default_prevented {
                    return true;
                }
                if editing {
                    let mut buf = [0u8; 4];
                    let s = c.encode_utf8(&mut buf);
                    // Number inputs accept only numeric characters.
                    if let Some(p) = &focus {
                        if self.tag_of(p).as_deref() == Some("input")
                            && self.input_type(p) == "number"
                            && !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
                        {
                            return true;
                        }
                    }
                    return self.insert_text(s, "insertText") || r.handled;
                }
                // Type-ahead in a focused <select>.
                if let Some(p) = &focus {
                    if self.tag_of(p).as_deref() == Some("select") {
                        return self.select_type_ahead(p, c) || r.handled;
                    }
                }
                return r.handled || kp.handled;
            }
        }
        r.handled
    }
    fn word_boundary(&self, dir: i32) -> usize {
        let Some(p) = &self.focus_path else { return self.caret };
        let value: Vec<char> = self.value_of(p).chars().collect();
        let mut i = self.caret.min(value.len());
        if dir < 0 {
            while i > 0 && value[i - 1].is_whitespace() {
                i -= 1;
            }
            while i > 0 && !value[i - 1].is_whitespace() {
                i -= 1;
            }
        } else {
            while i < value.len() && !value[i].is_whitespace() {
                i += 1;
            }
            while i < value.len() && value[i].is_whitespace() {
                i += 1;
            }
        }
        i
    }
    fn arrow_key(&mut self, key: &str, mods: u8) -> bool {
        let shift = mods & MOD_SHIFT != 0;
        let focus = self.focus_path.clone();
        // select / range / number adjustment.
        if let Some(p) = &focus {
            let tag = self.tag_of(p).unwrap_or_default();
            if tag == "select" && matches!(key, "ArrowDown" | "ArrowUp" | "ArrowRight" | "ArrowLeft") {
                let delta = if matches!(key, "ArrowDown" | "ArrowRight") { 1 } else { -1 };
                return self.select_step(p, delta);
            }
            if tag == "input" && matches!(self.input_type(p).as_str(), "range" | "number")
                && matches!(key, "ArrowDown" | "ArrowUp" | "ArrowRight" | "ArrowLeft")
            {
                let delta = if matches!(key, "ArrowUp" | "ArrowRight") { 1.0 } else { -1.0 };
                return self.range_step(p, delta);
            }
        }
        let editing = focus.as_ref().map(|p| self.text_edit_kind(p).is_some()).unwrap_or(false);
        if editing {
            let p = focus.unwrap();
            let value = self.value_of(&p);
            let len = char_count(&value);
            if shift && self.sel_anchor.is_none() {
                self.sel_anchor = Some(self.caret);
            }
            if !shift && matches!(key, "ArrowLeft" | "ArrowRight") {
                let (a, b) = self.selection_range();
                if a < b {
                    self.caret = if key == "ArrowLeft" { a } else { b };
                    self.sel_anchor = None;
                    self.sync_selection_props();
                    let _ = self.render();
                    return true;
                }
            }
            let line_start = |caret: usize| -> usize {
                let upto = slice_chars(&value, 0, caret);
                upto.rfind('\n').map(|i| char_count(&upto[..i]) + 1).unwrap_or(0)
            };
            let line_end = |caret: usize| -> usize {
                let rest = slice_chars(&value, caret, len);
                rest.find('\n').map(|i| caret + char_count(&rest[..i])).unwrap_or(len)
            };
            self.caret = match key {
                "ArrowLeft" => {
                    if mods & MOD_ALT != 0 { self.word_boundary(-1) } else { self.caret.saturating_sub(1) }
                }
                "ArrowRight" => {
                    if mods & MOD_ALT != 0 { self.word_boundary(1) } else { (self.caret + 1).min(len) }
                }
                "ArrowUp" => {
                    let ls = line_start(self.caret);
                    if ls == 0 {
                        0
                    } else {
                        let col = self.caret - ls;
                        let prev_end = ls - 1;
                        let prev_start = line_start(prev_end);
                        (prev_start + col).min(prev_end)
                    }
                }
                "ArrowDown" => {
                    let le = line_end(self.caret);
                    if le >= len {
                        len
                    } else {
                        let col = self.caret - line_start(self.caret);
                        let next_start = le + 1;
                        (next_start + col).min(line_end(next_start))
                    }
                }
                "Home" => line_start(self.caret),
                "End" => line_end(self.caret),
                "PageUp" => 0,
                "PageDown" => len,
                _ => self.caret,
            };
            if !shift {
                self.sel_anchor = None;
            }
            self.sync_selection_props();
            let _ = self.render();
            return true;
        }
        // Not editing: scroll.
        let vh = self.config.viewport_height;
        let dy = match key {
            "ArrowDown" => 60,
            "ArrowUp" => -60,
            "PageDown" => vh as i32 - 60,
            "PageUp" => -(vh as i32 - 60),
            "Home" => -(self.scroll_y as i32),
            "End" => i32::MAX / 2,
            _ => 0,
        };
        if dy != 0 {
            self.scroll_by(dy, vh);
            return true;
        }
        false
    }
    fn select_step(&mut self, path: &str, delta: i32) -> bool {
        let options = self.select_options(path);
        if options.is_empty() {
            return false;
        }
        let cur = self.value_of(path);
        let idx = options.iter().position(|(v, _)| *v == cur).unwrap_or(0) as i32;
        let next = (idx + delta).clamp(0, options.len() as i32 - 1) as usize;
        if next as i32 == idx {
            return true;
        }
        self.set_value(path, &options[next].0.clone());
        self.set_wrapper_prop(path, "selectedIndex", js::Value::Number(next as f64));
        self.dispatch_rich(Target::Element(String::from(path)), "input", Vec::new(), true);
        self.dispatch_rich(Target::Element(String::from(path)), "change", Vec::new(), true);
        let _ = self.layout();
        let _ = self.render();
        true
    }
    fn select_type_ahead(&mut self, path: &str, c: char) -> bool {
        let options = self.select_options(path);
        let cur = self.value_of(path);
        let start = options.iter().position(|(v, _)| *v == cur).map(|i| i + 1).unwrap_or(0);
        for i in 0..options.len() {
            let (v, text) = &options[(start + i) % options.len()];
            if text.chars().next().map(|f| f.eq_ignore_ascii_case(&c)).unwrap_or(false) {
                self.set_value(path, &v.clone());
                self.dispatch_rich(Target::Element(String::from(path)), "input", Vec::new(), true);
                self.dispatch_rich(Target::Element(String::from(path)), "change", Vec::new(), true);
                let _ = self.layout();
                let _ = self.render();
                return true;
            }
        }
        false
    }
    fn range_step(&mut self, path: &str, delta: f64) -> bool {
        let cur: f64 = self.value_of(path).parse().unwrap_or(0.0);
        let step: f64 = self.attr_of(path, "step").and_then(|s| s.parse().ok()).unwrap_or(1.0);
        let min: f64 = self.attr_of(path, "min").and_then(|s| s.parse().ok()).unwrap_or(if self.input_type(path) == "range" { 0.0 } else { f64::MIN });
        let max: f64 = self.attr_of(path, "max").and_then(|s| s.parse().ok()).unwrap_or(if self.input_type(path) == "range" { 100.0 } else { f64::MAX });
        let next = (cur + delta * step).clamp(min, max);
        self.set_value(path, &alloc::format!("{}", next));
        self.dispatch_rich(Target::Element(String::from(path)), "input", Vec::new(), true);
        self.dispatch_rich(Target::Element(String::from(path)), "change", Vec::new(), true);
        let _ = self.layout();
        let _ = self.render();
        true
    }

    /// Type a string into the page (serial `browser type`):
    /// keydown/keypress/input/keyup per character.
    pub fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            let (key, code) = key_name_for_char(c);
            self.begin_layout_defer();
            self.dispatch_key_event(&key, &code, Some(c), 0, true, false);
            self.dispatch_key_event(&key, &code, Some(c), 0, false, false);
            self.end_layout_defer();
        }
    }
    /// Press a named key (serial `browser key`): "Enter", "Tab",
    /// "ArrowDown", "a", "ctrl+a", "shift+Tab", "F5", ...
    pub fn press_key_name(&mut self, name: &str) -> bool {
        let (key, code, text, mods) = parse_key_name(name);
        let down = self.dispatch_key_event(&key, &code, text, mods, true, false);
        let up = self.dispatch_key_event(&key, &code, text, mods, false, false);
        down || up
    }

    /// Evaluate JS in the page context (serial `browser eval`).
    /// A bare expression's value is returned as a string;
    /// statements run for effect and return "undefined".
    pub fn eval_js(&mut self, code: &str) -> String {
        if self.js.is_none() {
            return String::from("(no page)");
        }
        self.install_hooks();
        let trimmed = code.trim();
        let is_statement = trimmed.contains(';')
            || ["var ", "let ", "const ", "function", "if", "for", "while", "return", "{", "class "]
                .iter()
                .any(|p| trimmed.starts_with(p));
        let result = if is_statement {
            match self.js.as_mut() {
                Some(ctx) => match ctx.run(code.as_bytes()) {
                    Ok(()) => String::from("undefined"),
                    Err(e) => alloc::format!("error: {:?}", e),
                },
                None => String::from("(no page)"),
            }
        } else {
            let src = alloc::format!("window.__lena_eval_result = ({});", trimmed);
            let ran = match self.js.as_mut() {
                Some(ctx) => ctx.run(src.as_bytes()),
                None => return String::from("(no page)"),
            };
            match ran {
                Ok(()) => self.global_value("__lena_eval_result").to_string(),
                Err(e) => alloc::format!("error: {:?}", e),
            }
        };
        self.process_js_requests();
        self.install_hooks();
        let _ = self.layout();
        let _ = self.render();
        result
    }

    /// Write the page framebuffer as a binary PPM to the boot
    /// disk and print pixel stats (serial `browser shot`).
    pub fn shot_ppm(&mut self, path: &str) -> bool {
        let _ = self.render();
        let (w, h, stats, ppm) = match &self.render_context.framebuffer {
            Some(fb) => {
                let mut nonwhite = 0usize;
                let mut checksum: u64 = 0;
                for (i, px) in fb.data.iter().enumerate() {
                    if *px != 0xFFFFFFFF {
                        nonwhite += 1;
                    }
                    checksum = checksum.wrapping_add((*px as u64).wrapping_mul(i as u64 + 1));
                }
                let mut ppm = alloc::format!("P6\n{} {}\n255\n", fb.width, fb.height).into_bytes();
                ppm.reserve(fb.data.len() * 3);
                for px in &fb.data {
                    ppm.push((px >> 16) as u8);
                    ppm.push((px >> 8) as u8);
                    ppm.push(*px as u8);
                }
                (
                    fb.width,
                    fb.height,
                    alloc::format!("nonwhite={} checksum={:016x}", nonwhite, checksum),
                    ppm,
                )
            }
            None => {
                println!("[browser] shot: no framebuffer (no page rendered)");
                return false;
            }
        };
        let wrote = crate::fs::boot_disk::write_file(path, &ppm);
        println!(
            "[browser] shot {} {}x{} {} bytes={} wrote={} focus={:?} scroll={:.0} fullscreen={}",
            path, w, h, stats, ppm.len(), wrote, self.focus_path, self.scroll_y, self.fullscreen
        );
        wrote
    }
    pub fn state_line(&self) -> String {
        alloc::format!(
            "url={} title={} viewport={}x{} scroll={:.0} focus={:?} fullscreen={} hover={:?}",
            self.current_url,
            self.title,
            self.config.viewport_width,
            self.config.viewport_height,
            self.scroll_y,
            self.focus_path,
            self.fullscreen,
            self.hover_path
        )
    }
}

/// DOM key/code names for a printable character.
pub fn key_name_for_char(c: char) -> (String, String) {
    let code = if c.is_ascii_alphabetic() {
        alloc::format!("Key{}", c.to_ascii_uppercase())
    } else if c.is_ascii_digit() {
        alloc::format!("Digit{}", c)
    } else {
        match c {
            ' ' => String::from("Space"),
            '\n' | '\r' => String::from("Enter"),
            '\t' => String::from("Tab"),
            '-' | '_' => String::from("Minus"),
            '=' | '+' => String::from("Equal"),
            '[' | '{' => String::from("BracketLeft"),
            ']' | '}' => String::from("BracketRight"),
            ';' | ':' => String::from("Semicolon"),
            '\'' | '"' => String::from("Quote"),
            '`' | '~' => String::from("Backquote"),
            '\\' | '|' => String::from("Backslash"),
            ',' | '<' => String::from("Comma"),
            '.' | '>' => String::from("Period"),
            '/' | '?' => String::from("Slash"),
            _ => String::from("Unidentified"),
        }
    };
    let key = match c {
        '\n' | '\r' => String::from("Enter"),
        '\t' => String::from("Tab"),
        _ => alloc::format!("{}", c),
    };
    (key, code)
}

/// Parse a serial key name: [ctrl+][alt+][shift+][meta+]Key.
pub fn parse_key_name(name: &str) -> (String, String, Option<char>, u8) {
    let mut mods = 0u8;
    let mut rest = name.trim();
    loop {
        let lower = rest.to_ascii_lowercase();
        if let Some(r) = lower.strip_prefix("ctrl+") {
            mods |= MOD_CTRL;
            rest = &rest[rest.len() - r.len()..];
        } else if let Some(r) = lower.strip_prefix("alt+") {
            mods |= MOD_ALT;
            rest = &rest[rest.len() - r.len()..];
        } else if let Some(r) = lower.strip_prefix("shift+") {
            mods |= MOD_SHIFT;
            rest = &rest[rest.len() - r.len()..];
        } else if let Some(r) = lower.strip_prefix("meta+") {
            mods |= MOD_META;
            rest = &rest[rest.len() - r.len()..];
        } else {
            break;
        }
    }
    let named: &[(&str, &str, Option<char>)] = &[
        ("enter", "Enter", Some('\n')),
        ("return", "Enter", Some('\n')),
        ("tab", "Tab", Some('\t')),
        ("backspace", "Backspace", None),
        ("delete", "Delete", None),
        ("del", "Delete", None),
        ("escape", "Escape", None),
        ("esc", "Escape", None),
        ("space", " ", Some(' ')),
        ("arrowleft", "ArrowLeft", None),
        ("left", "ArrowLeft", None),
        ("arrowright", "ArrowRight", None),
        ("right", "ArrowRight", None),
        ("arrowup", "ArrowUp", None),
        ("up", "ArrowUp", None),
        ("arrowdown", "ArrowDown", None),
        ("down", "ArrowDown", None),
        ("home", "Home", None),
        ("end", "End", None),
        ("pageup", "PageUp", None),
        ("pagedown", "PageDown", None),
        ("insert", "Insert", None),
    ];
    let lower = rest.to_ascii_lowercase();
    for (n, key, text) in named {
        if lower == *n {
            let code = if *key == " " { "Space" } else { key };
            return (String::from(*key), String::from(code), *text, mods);
        }
    }
    if lower.starts_with('f') && lower.len() <= 3 {
        if let Ok(n) = lower[1..].parse::<u32>() {
            if (1..=12).contains(&n) {
                let k = alloc::format!("F{}", n);
                return (k.clone(), k, None, mods);
            }
        }
    }
    let mut chars = rest.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        let (key, code) = key_name_for_char(c);
        if c.is_ascii_uppercase() {
            mods |= MOD_SHIFT;
        }
        return (key, code, Some(c), mods);
    }
    (String::from(rest), String::from(rest), None, mods)
}

// ---- Slice C public API (desktop + serial) ------------------------------
pub fn pointer_down(x: f32, y: f32, button: u8, mods: u8) -> EventResult {
    match &mut *BROWSER.lock() {
        Some(b) => b.pointer_down(x, y, button, mods),
        None => EventResult::default(),
    }
}
pub fn pointer_move(x: f32, y: f32, buttons: u8, mods: u8) -> EventResult {
    match &mut *BROWSER.lock() {
        Some(b) => b.pointer_move(x, y, buttons, mods),
        None => EventResult::default(),
    }
}
pub fn pointer_up(x: f32, y: f32, button: u8, mods: u8) -> EventResult {
    match &mut *BROWSER.lock() {
        Some(b) => b.pointer_up(x, y, button, mods),
        None => EventResult::default(),
    }
}
pub fn wheel_at(x: f32, y: f32, delta_x: f32, delta_y: f32, mods: u8) -> EventResult {
    match &mut *BROWSER.lock() {
        Some(b) => b.wheel_at(x, y, delta_x, delta_y, mods),
        None => EventResult::default(),
    }
}
pub fn dispatch_key_event(
    key: &str,
    code: &str,
    text: Option<char>,
    mods: u8,
    down: bool,
    repeat: bool,
) -> bool {
    match &mut *BROWSER.lock() {
        Some(b) => b.dispatch_key_event(key, code, text, mods, down, repeat),
        None => false,
    }
}
pub fn type_text(text: &str) {
    if let Some(b) = &mut *BROWSER.lock() {
        b.type_text(text);
    }
}
pub fn press_key_name(name: &str) -> bool {
    match &mut *BROWSER.lock() {
        Some(b) => b.press_key_name(name),
        None => false,
    }
}
pub fn eval_js(code: &str) -> String {
    match &mut *BROWSER.lock() {
        Some(b) => b.eval_js(code),
        None => String::from("(browser not initialized)"),
    }
}
pub fn shot_ppm(path: &str) -> bool {
    match &mut *BROWSER.lock() {
        Some(b) => b.shot_ppm(path),
        None => false,
    }
}
pub fn state_line() -> String {
    match &*BROWSER.lock() {
        Some(b) => b.state_line(),
        None => String::from("(browser not initialized)"),
    }
}
pub fn focused_path() -> Option<String> {
    match &*BROWSER.lock() {
        Some(b) => b.focused_path(),
        None => None,
    }
}
pub fn is_editing() -> bool {
    match &*BROWSER.lock() {
        Some(b) => b.is_editing(),
        None => false,
    }
}
pub fn focus_next(reverse: bool) -> bool {
    match &mut *BROWSER.lock() {
        Some(b) => b.focus_next(reverse),
        None => false,
    }
}
pub fn blur() {
    if let Some(b) = &mut *BROWSER.lock() {
        b.set_focus(None, false);
    }
}
pub fn paste_text(text: &str) -> bool {
    match &mut *BROWSER.lock() {
        Some(b) => b.paste_text(text),
        None => false,
    }
}
pub fn copy_selection(cut: bool) -> Option<String> {
    match &mut *BROWSER.lock() {
        Some(b) => b.copy_selection(cut),
        None => None,
    }
}
pub fn is_fullscreen() -> bool {
    match &*BROWSER.lock() {
        Some(b) => b.is_fullscreen(),
        None => false,
    }
}
pub fn set_fullscreen(on: bool) {
    if let Some(b) = &mut *BROWSER.lock() {
        let p = b.focused_path();
        b.set_fullscreen(on, p);
    }
}
pub fn set_viewport(w: u32, h: u32) {
    if let Some(b) = &mut *BROWSER.lock() {
        b.set_viewport(w, h);
    }
}
pub fn viewport() -> (u32, u32) {
    match &*BROWSER.lock() {
        Some(b) => b.viewport(),
        None => (1024, 768),
    }
}
pub fn take_page_dirty() -> bool {
    match &mut *BROWSER.lock() {
        Some(b) => b.take_page_dirty(),
        None => false,
    }
}
