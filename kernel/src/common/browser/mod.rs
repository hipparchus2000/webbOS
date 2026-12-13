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
    /// Stage 77: decoded-image budget spent on this page
    /// (count + pixels), shared by the initial load and the
    /// post-load sweep for JS-added images so a timer cannot
    /// grow the page past the caps one img at a time.
    img_count: usize,
    img_pixels: usize,
    /// Stage 76 screen-reader focus index into a11y_items().
    pub a11y_focus: Option<usize>,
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
            img_count: 0,
            img_pixels: 0,
            a11y_focus: None,
        }
    }

    /// Navigate to URL
    pub fn navigate(&mut self, url: &str) -> Result<(), BrowserError> {
        println!("[browser] Navigating to: {}", url);
        // TK2-06: a new page starts at the top.
        self.scroll_y = 0.0;
        self.render_context.scroll_y = 0.0;
        self.a11y_focus = None;
        self.render_context.focus_path = None;
        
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
                self.document = None;
                self.render_context.layout_tree = None;
                self.js = None;
                self.animations.clear();
                self.img_count = 0;
                self.img_pixels = 0;
                let document = html::parse(&content)?;
                println!("[browser] navigate: parsed OK");
                let document = Arc::new(Mutex::new(document));
                self.document = Some(document.clone());
                // Fresh JS context per page, sharing the document.
                self.js = Some(js::JsContext::with_dom(document));
                // Stage 61 (fetch/XHR): the page URL is the base
                // for relative fetch() / XHR URLs.
                if let Some(js) = self.js.as_mut() {
                    js.base_url = String::from(url);
                }
                
                // Apply CSS if enabled
                if self.config.css_enabled {
                    println!("[browser] navigate: applying stylesheets...");
                    self.apply_stylesheets()?;
                    println!("[browser] navigate: stylesheets OK");
                }
                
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
            "file" => self.fetch_file(url),
            _ => Err(BrowserError::UnsupportedProtocol),
        }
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
        let request = crate::net::http::Request::get(&full).map(|mut r| {
            r.initiator = initiator.map(String::from);
            r.top_level = top_level;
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
    fn fetch_file(&self, url: &Url) -> Result<Vec<u8>, BrowserError> {
        let path = if url.path.is_empty() || url.path == "/" {
            // e.g. file://hello.html -> host is the file name
            if url.host.is_empty() {
                return Err(BrowserError::InvalidUrl);
            }
            alloc::format!("/{}", url.host)
        } else {
            url.path.clone()
        };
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
            if *is_module {
                if let Err(e) = ctx.run_as_module(script, url) {
                    println!("[browser] module script failed: {:?} ({})", e, url);
                }
            } else if let Err(e) = ctx.run(script) {
                println!("[browser] script failed: {:?}", e);
            }
        }
        ctx.fire_load();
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
    fn load_new_images(&mut self) -> bool {
        if !self.config.images_enabled {
            return false;
        }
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
        changed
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

    /// Perform layout
    fn layout(&mut self) -> Result<(), BrowserError> {
        if let Some(ref doc) = self.document {
            let tree = layout::layout(&doc.lock(), self.config.viewport_width, self.config.viewport_height)?;
            self.render_context.layout_tree = Some(tree);
        }
        Ok(())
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
        let handled = match self.js.as_mut() {
            Some(ctx) => ctx.dispatch_click(&path),
            None => false,
        };
        // Stage 77: click handlers may add/change imgs.
        self.load_new_images();
        let _ = self.layout();
        let _ = self.render();
        handled
    }

    /// Dispatch a click at page coordinates (x, y) in the rendered
    /// viewport (TK-22): find the deepest layout box containing the
    /// point, run its click handlers, then re-layout and re-render
    /// so DOM changes show up. Returns whether a handler ran.
    pub fn dispatch_click_at(&mut self, x: f32, y: f32) -> bool {
        let path = self
            .render_context
            .layout_tree
            .as_ref()
            .and_then(|tree| find_click_path(&tree.root, x, y, 0.0, 0.0));
        let Some(path) = path else {
            return false;
        };
        let handled = match self.js.as_mut() {
            Some(ctx) => ctx.dispatch_click(&path),
            None => false,
        };
        // Stage 77: click handlers may add/change imgs.
        self.load_new_images();
        let _ = self.layout();
        let _ = self.render();
        handled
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

        if let Some(ref tree) = self.render_context.layout_tree {
            if let Some(ref mut fb) = self.render_context.framebuffer {
                render::render_focus(
                    tree,
                    fb,
                    self.render_context.scroll_y,
                    self.render_context.focus_path.as_deref(),
                )?;
            }
        }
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
    Unknown = 255,
}

/// Global browser instance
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
/// callback that ran re-layouts and re-renders the page. No-op when
/// there is no page or no timer is due.
pub fn poll_timers() {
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
        // Stage 76: advance animated images whose frame is due.
        if browser.poll_animations() {
            dirty = true;
        }
        if dirty {
            let _ = browser.layout();
            let _ = browser.render();
        }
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
        println!("  WebAssembly: {}", if browser.config.wasm_enabled { "enabled" } else { "disabled" });
        
        if let Some(ref doc) = browser.document {
            println!("  Document elements: {}", doc.lock().element_count());
        }
    } else {
        println!("  Browser not initialized");
    }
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
