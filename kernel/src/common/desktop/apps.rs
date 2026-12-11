//! Native app windows for the graphical desktop.
//!
//! Stage 11: the 5 stub apps (Notepad, Terminal, Task Manager, User
//! Manager, Paint) existed only as HTML/CSS/JS strings in
//! `DesktopManager`. That content can never run as-is: the browser
//! engine's JS interpreter (`browser::js`) has no DOM, no `document` /
//! `window`, and no `postMessage`, so the apps' JS (`fs_list`,
//! `terminal_command`, `get_system_stats`, `list_users`) would have
//! nothing to call. Building a DOM + bridge would be a far larger job
//! than the apps themselves, so instead these apps live here as native
//! Rust windows in `DesktopUi`, the same pattern as the browser and
//! File Manager windows that already work. Each one talks directly to
//! the kernel service it needs (FAT32 boot disk, process table, user
//! manager) — nothing is faked: if a feature is not implemented, the
//! window says so instead of pretending.
//!
//! Window geometry is shared with `desktop::ui` (APP_X/APP_Y/APP_W/
//! APP_H); the drawing itself lives in `ui.rs`, this module owns the
//! per-app state and the actions behind the buttons/keys.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::println;

/// Which app a window is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppKind {
    Notepad,
    Terminal,
    TaskManager,
    UserManager,
    Paint,
}

impl AppKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "notepad" => Some(AppKind::Notepad),
            "terminal" => Some(AppKind::Terminal),
            "taskmanager" => Some(AppKind::TaskManager),
            "usermanager" => Some(AppKind::UserManager),
            "paint" => Some(AppKind::Paint),
            _ => None,
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            AppKind::Notepad => "Notepad",
            AppKind::Terminal => "Terminal",
            AppKind::TaskManager => "Task Manager",
            AppKind::UserManager => "User Manager",
            AppKind::Paint => "Paint",
        }
    }
}

/// One paint stroke segment (screen coords inside the canvas).
#[derive(Debug, Clone, Copy)]
pub struct Stroke {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub color: u32,
    pub size: i32,
}

/// State for one open app window. Only one app window is open at a
/// time (same as the browser / File Manager windows in `ui.rs`).
pub struct AppWindow {
    pub kind: AppKind,
    /// Top-left corner of the window on screen (TK-11: windows
    /// move). Defaults to (APP_X, APP_Y); the desktop updates it
    /// while dragging. Stroke coordinates are screen coordinates,
    /// so save_paint() maps through this origin.
    pub pos: (i32, i32),
    // Notepad
    pub note_text: String,
    pub note_file: String,
    pub note_status: String,
    /// Text as last saved (or loaded): Notepad is dirty while
    /// `note_text` differs (TK2-40 — close warns instead of
    /// silently discarding).
    pub note_saved: String,
    /// The unsaved-changes confirm dialog is up (TK2-40).
    pub confirm_close: bool,
    // Terminal
    pub term_lines: Vec<String>,
    pub term_input: String,
    /// TK2-42: lines scrolled up from the tail (0 = following the
    /// tail, as before). Set by the scroll keys / scrollbar; reset
    /// to 0 whenever a command runs, so new output is visible.
    pub term_scroll: usize,
    // Task Manager
    pub selected_pid: Option<u64>,
    pub task_status: String,
    // User Manager
    pub selected_user: Option<u32>,
    pub user_status: String,
    /// Add-user input stage: 0 = not adding, 1 = typing username,
    /// 2 = typing password.
    pub add_stage: u8,
    pub add_username: String,
    pub add_password: String,
    // Paint
    pub strokes: Vec<Stroke>,
    pub paint_color: u32,
    pub paint_size: i32,
    pub paint_status: String,
    /// Last canvas point while drawing (for drag segments).
    pub last_paint: Option<(i32, i32)>,
    /// Pixels of the saved painting, loaded from /paint.ppm
    /// (TK2-41): always 200x140, row-major 0xAARRGGBB, drawn under
    /// the strokes and used as the base for the next save. None when
    /// no saved painting was found or loaded.
    pub paint_bg: Option<Vec<u32>>,
}

impl AppWindow {
    pub fn new(kind: AppKind) -> Self {
        let mut w = Self {
            kind,
            pos: (APP_X, APP_Y),
            note_text: String::new(),
            note_file: String::from("/note.txt"),
            note_status: String::new(),
            note_saved: String::new(),
            confirm_close: false,
            term_lines: Vec::new(),
            term_input: String::new(),
            term_scroll: 0,
            selected_pid: None,
            task_status: String::new(),
            selected_user: None,
            user_status: String::new(),
            add_stage: 0,
            add_username: String::new(),
            add_password: String::new(),
            strokes: Vec::new(),
            paint_color: 0xFF000000,
            paint_size: 5,
            paint_status: String::new(),
            last_paint: None,
            paint_bg: None,
        };
        match kind {
            AppKind::Notepad => {
                // Load the saved note if one exists on the boot disk.
                if let Some(data) = crate::fs::boot_disk::read_file("/note.txt") {
                    w.note_text = String::from_utf8_lossy(&data).into_owned();
                    w.note_status = format!("Loaded /note.txt ({} bytes)", data.len());
                } else {
                    w.note_status = String::from("New file — /note.txt");
                }
                // TK2-40: what is on screen matches what is saved.
                w.note_saved = w.note_text.clone();
                println!("[apps] Notepad opened: {}", w.note_status);
            }
            AppKind::Terminal => {
                w.term_lines.push(String::from("WebbOS Terminal — type 'help'"));
                w.term_lines.push(String::from("Commands: help, echo, ls, cat, processes, users, info, clear"));
            }
            AppKind::TaskManager => {
                w.task_status = String::from("Click a row to select, End Task to kill it (not PID 0)");
            }
            AppKind::UserManager => {
                w.user_status = String::from("Click a row to select a user");
            }
            AppKind::Paint => {
                // TK2-41: reload the saved painting, if there is one,
                // so reopening Paint after saving does not start blank.
                w.load_paint();
            }
        }
        println!("[apps] Opened {}", kind.title());
        w
    }

    pub fn title(&self) -> &'static str {
        self.kind.title()
    }

    // ---- Notepad -------------------------------------------------

    /// True when the on-screen text differs from the last saved (or
    /// loaded) version (TK2-40).
    pub fn note_dirty(&self) -> bool {
        self.note_text != self.note_saved
    }

    pub fn save_note(&mut self) {
        let bytes = self.note_text.as_bytes();
        if crate::fs::boot_disk::write_file(&self.note_file, bytes) {
            self.note_status = format!("Saved {} ({} bytes)", self.note_file, bytes.len());
            // TK2-40: the saved copy now matches the screen.
            self.note_saved = self.note_text.clone();
            println!("[apps] Notepad saved {} ({} bytes)", self.note_file, bytes.len());
        } else {
            self.note_status = format!("Save FAILED: {}", self.note_file);
            println!("[apps] Notepad save FAILED {}", self.note_file);
        }
    }

    // ---- Terminal ------------------------------------------------

    /// Run one terminal command, appending its output to `term_lines`.
    /// A small subset of the serial shell, implemented against the same
    /// kernel services (not a copy of the serial output — the serial
    /// `process_command` prints straight to the serial port, which a
    /// window cannot capture).
    pub fn run_terminal_command(&mut self, cmd: &str) {
        // TK2-42: new output follows the tail — a scrolled-up view
        // snaps back so the command's output is visible.
        self.term_scroll = 0;
        let cmd = cmd.trim();
        self.term_lines.push(format!("$ {}", cmd));
        if cmd.is_empty() {
            return;
        }
        let mut parts = cmd.split_whitespace();
        let verb = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();
        match verb {
            "help" => {
                self.term_lines.push(String::from("help, echo <text>, ls [path], cat <file>"));
                self.term_lines.push(String::from("processes, users, info, clear"));
            }
            "echo" => {
                self.term_lines.push(rest.join(" "));
            }
            "ls" => {
                let path = rest.first().copied().unwrap_or("/");
                match crate::fs::boot_disk::list_dir(path) {
                    Some(names) => {
                        if names.is_empty() {
                            self.term_lines.push(String::from("(empty)"));
                        }
                        for n in names {
                            self.term_lines.push(format!("  {}", n));
                        }
                    }
                    None => self.term_lines.push(format!("ls: cannot list {}", path)),
                }
            }
            "cat" => match rest.first() {
                Some(path) => match crate::fs::boot_disk::read_file(path) {
                    Some(data) => {
                        let text = String::from_utf8_lossy(&data);
                        for line in text.lines() {
                            self.term_lines.push(line.to_string());
                        }
                        if text.is_empty() {
                            self.term_lines.push(String::from("(empty file)"));
                        }
                    }
                    None => self.term_lines.push(format!("cat: {}: no such file", path)),
                },
                None => self.term_lines.push(String::from("Usage: cat <file>")),
            },
            "processes" | "ps" => {
                self.term_lines.push(String::from("PID  State  Name        Threads"));
                for p in crate::process::list_processes() {
                    self.term_lines.push(format!("{:>3}  {:<6} {:<11} {}", p.pid, p.state, p.name, p.threads));
                }
            }
            "users" => {
                for u in crate::users::list_users() {
                    self.term_lines.push(format!(
                        "{} ({}) {} {}",
                        u.username,
                        u.id,
                        if u.is_admin { "admin" } else { "user" },
                        if u.is_active { "active" } else { "inactive" }
                    ));
                }
            }
            "info" => {
                self.term_lines.push(String::from("WebbOS v0.1.0  x86_64"));
                self.term_lines.push(format!(
                    "Heap: {} used / {} free",
                    crate::mm::allocator::used_heap(),
                    crate::mm::allocator::free_heap()
                ));
            }
            "clear" => {
                self.term_lines.clear();
            }
            _ => {
                self.term_lines.push(format!("Unknown command: {}", verb));
                self.term_lines.push(String::from("Type 'help' for commands"));
            }
        }
        // Keep the scrollback bounded.
        if self.term_lines.len() > 60 {
            let excess = self.term_lines.len() - 60;
            self.term_lines.drain(..excess);
        }
        println!("[apps] Terminal ran: {}", cmd);
    }

    /// TK2-42: lines of output visible at once in the Terminal
    /// window: content_h = APP_H - 76, one line per 14 px, minus
    /// one line for the prompt. (Matches the draw code in ui.rs.)
    pub fn term_max_lines() -> usize {
        ((APP_H - 76 - 24) / 14) as usize
    }

    /// TK2-42: furthest `term_scroll` can go — the oldest line at
    /// the top of the window.
    pub fn term_max_scroll(&self) -> usize {
        self.term_lines.len().saturating_sub(Self::term_max_lines())
    }

    /// TK2-42: move the scroll-back view by `delta` lines
    /// (positive = up, towards older output), clamped to what
    /// exists. Always leaves the last page full.
    pub fn term_scroll_by(&mut self, delta: isize) {
        let max = self.term_max_scroll();
        let cur = self.term_scroll as isize;
        let next = (cur + delta).clamp(0, max as isize);
        self.term_scroll = next as usize;
        println!("[desktop] Terminal scroll to {}", self.term_scroll);
    }

    /// TK2-42: scrollbar geometry (track x/y/h, thumb y/h), in
    /// screen pixels. Same shape as the File Manager's (TK2-29):
    /// the track runs the full height of the text area; the thumb
    /// is sized by visible/total.
    pub fn term_scrollbar(&self) -> (i32, i32, i32, i32, i32) {
        let track_x = self.pos.0 + APP_W - 14;
        let track_y = self.pos.1 + 68 + 8;
        let track_h = (Self::term_max_lines() * 14) as i32;
        let total = self.term_lines.len();
        let visible = Self::term_max_lines();
        if total <= visible {
            return (track_x, track_y, track_h, track_y, track_h);
        }
        let max = total - visible;
        let thumb_h = ((track_h as usize * visible) / total).max(16) as i32;
        let scroll = self.term_scroll.min(max);
        let thumb_y = track_y + ((track_h - thumb_h) * scroll as i32) / max as i32;
        (track_x, track_y, track_h, thumb_y, thumb_h)
    }

    // ---- Task Manager --------------------------------------------

    pub fn kill_selected(&mut self) {
        match self.selected_pid {
            Some(0) | None => {
                self.task_status = String::from("Select a process first (not PID 0)");
                println!("[apps] End Task: no process selected (or PID 0)");
            }
            Some(pid) => {
                crate::process::kill_process(pid);
                self.task_status = format!("Killed process {}", pid);
                self.selected_pid = None;
                println!("[apps] Task Manager killed process {}", pid);
            }
        }
    }

    // ---- User Manager --------------------------------------------

    pub fn toggle_selected_user(&mut self) {
        match self.selected_user {
            None => self.user_status = String::from("Select a user first"),
            Some(id) => {
                let users = crate::users::list_users();
                if let Some(u) = users.iter().find(|u| u.id == id) {
                    let active = !u.is_active;
                    match crate::users::set_user_active(id, active) {
                        Ok(()) => {
                            self.user_status = format!(
                                "User {} {}", u.username, if active { "activated" } else { "deactivated" }
                            );
                            println!("[apps] User Manager {} user {}",
                                if active { "activated" } else { "deactivated" }, u.username);
                        }
                        Err(e) => self.user_status = format!("Failed: {:?}", e),
                    }
                }
            }
        }
    }

    pub fn delete_selected_user(&mut self) {
        match self.selected_user {
            None => self.user_status = String::from("Select a user first"),
            Some(id) => {
                let users = crate::users::list_users();
                let name = users.iter().find(|u| u.id == id).map(|u| u.username.clone());
                match crate::users::delete_user(id) {
                    Ok(()) => {
                        self.user_status = format!("Deleted user {}", name.clone().unwrap_or_default());
                        println!("[apps] User Manager deleted user {}", name.unwrap_or_default());
                        self.selected_user = None;
                    }
                    Err(e) => self.user_status = format!("Delete failed: {:?}", e),
                }
            }
        }
    }

    /// Finish the add-user flow (called when Enter is pressed in the
    /// password stage). Creates a non-admin user.
    pub fn finish_add_user(&mut self) {
        if self.add_username.is_empty() || self.add_password.len() < 4 {
            self.user_status = String::from("Need a username and a password of 4+ chars");
            self.add_stage = 0;
            return;
        }
        match crate::users::create_user(&self.add_username, &self.add_password, false) {
            Ok(id) => {
                self.user_status = format!("Added user {} (id {})", self.add_username, id);
                println!("[apps] User Manager added user {} (id {})", self.add_username, id);
            }
            Err(e) => self.user_status = format!("Add user failed: {:?}", e),
        }
        self.add_username.clear();
        self.add_password.clear();
        self.add_stage = 0;
    }

    // ---- Paint ---------------------------------------------------

    /// Save the drawing as a P3 (ASCII) PPM, 200x140, to /paint.ppm
    /// on the boot disk. The canvas is rendered into the small buffer
    /// by scaling the stored strokes; white background, strokes drawn
    /// with a simple Bresenham line rasteriser.
    ///
    /// TK2-41: the base is the loaded painting (paint_bg) when one
    /// was loaded, not blank white — otherwise a load, a small extra
    /// stroke, and a save would erase the loaded drawing.
    pub fn save_paint(&mut self) {
        // P6 binary PPM: the old P3 text form was ~340KB of
        // per-pixel format!() calls and stalled the desktop loop.
        const W: usize = 200;
        const H: usize = 140;
        println!("[apps] Paint saving {} strokes", self.strokes.len());
        // TK2-41 (heap): take the loaded painting by value instead of
        // cloning it. The heap is 8 MB and the browser framebuffer
        // (3 MB) plus the desktop backbuffer (4 MB) leave only ~1 MB
        // for everything else; a 112 KB clone on top of the 84 KB PPM
        // output failed with "allocation error" after a long session
        // (navigation churn fragments the free megabyte), panicking
        // the kernel mid-save. Taking the buffer reuses it (it is put
        // back below), so the save needs no second 112 KB block.
        let mut px = match self.paint_bg.take() {
            Some(bg) if bg.len() == W * H => bg,
            _ => vec![0xFFFFFFFFu32; W * H],
        };
        for s in &self.strokes {
            // Canvas geometry in ui.rs: pos.0+8 .. pos.0+APP_W-8,
            // pos.1+68 .. pos.1+APP_H-8. Scale into the PPM buffer.
            let (ox, oy) = self.pos;
            let sx = |x: i32| -> i32 { ((x - (ox + 8)) * W as i32) / (APP_W as i32 - 16) };
            let sy = |y: i32| -> i32 { ((y - (oy + 68)) * H as i32) / (APP_H as i32 - 76) };
            draw_line_px(&mut px, W, H, sx(s.x0), sy(s.y0), sx(s.x1), sy(s.y1), s.color, s.size);
        }
        let mut out = Vec::with_capacity(15 + W * H * 3);
        out.extend_from_slice(b"P6\n200 140\n255\n");
        for p in px.iter() {
            out.push(((p >> 16) & 0xFF) as u8);
            out.push(((p >> 8) & 0xFF) as u8);
            out.push((p & 0xFF) as u8);
        }
        // Put the painting back: the canvas still shows it, and the
        // next save takes it again instead of allocating a fresh copy.
        self.paint_bg = Some(px);
        println!("[apps] Paint rasterised ({} bytes), writing", out.len());
        if crate::fs::boot_disk::write_file("/paint.ppm", &out) {
            self.paint_status = format!("Saved /paint.ppm ({} bytes, {} strokes)", out.len(), self.strokes.len());
            println!("[apps] Paint saved /paint.ppm ({} bytes)", out.len());
        } else {
            self.paint_status = String::from("Save FAILED: /paint.ppm");
            println!("[apps] Paint save FAILED");
        }
    }

    /// Load the saved painting from /paint.ppm (TK2-41): the Open
    /// button and the Paint constructor both come here. A missing file
    /// is not an error (nothing saved yet); a present-but-unreadable
    /// file is reported in the status line instead of starting blank
    /// silently. Loading replaces the background but keeps the current
    /// strokes (they are drawn on top of it).
    pub fn load_paint(&mut self) {
        match crate::fs::boot_disk::read_file("/paint.ppm") {
            None => {
                self.paint_bg = None;
                self.paint_status =
                    String::from("No saved painting yet — draw, then Save writes /paint.ppm");
                println!("[apps] Paint: no /paint.ppm to load");
            }
            Some(data) => {
                // Reuse the current painting's buffer for the parse
                // (see parse_ppm): a fresh 112 KB allocation here
                // panicked the kernel after a long session.
                let mut px = self.paint_bg.take().unwrap_or_default();
                match parse_ppm(&data, &mut px) {
                    Some((w, h)) if w == 200 && h == 140 => {
                        self.paint_bg = Some(px);
                        self.paint_status = format!(
                            "Loaded /paint.ppm ({} bytes) — Open reloads it, Clear empties the canvas",
                            data.len()
                        );
                        println!("[apps] Paint loaded /paint.ppm ({} bytes)", data.len());
                    }
                    _ => {
                        self.paint_bg = None;
                        self.paint_status =
                            String::from("Could not load /paint.ppm (not a 200x140 P6 PPM)");
                        println!("[apps] Paint: /paint.ppm is not a 200x140 P6 PPM");
                    }
                }
            }
        }
    }
}

/// App window geometry, shared with `desktop::ui`.
pub const APP_X: i32 = 180;
pub const APP_Y: i32 = 60;
pub const APP_W: i32 = 760;
pub const APP_H: i32 = 560;

/// Parse a binary P6 PPM (`P6`, width, height, maxval, one whitespace
/// byte, then width*height*3 RGB bytes) into 0xAARRGGBB pixels
/// (TK2-41, the inverse of save_paint). Comments (`#` to end of line)
/// are skipped in the header; anything malformed returns None.
/// Parse a P6 PPM into `reuse` (TK2-41 heap: the pixel buffer is
/// 112 KB and the heap is 8 MB with the browser framebuffer (3 MB)
/// and the desktop backbuffer (4 MB) already in it, so a fresh
/// allocation per load fails with "allocation error" after a long
/// session. Reusing the previous painting's buffer — or, on the
/// first load, growing one with try_reserve so a failure is a
/// graceful "could not load" instead of a kernel panic — keeps the
/// Open button safe. Returns (width, height) on success.
fn parse_ppm(data: &[u8], reuse: &mut Vec<u32>) -> Option<(usize, usize)> {
    fn next_token(data: &[u8], mut i: usize) -> Option<(String, usize)> {
        // Skip whitespace and comments.
        loop {
            while i < data.len() && (data[i] as char).is_whitespace() {
                i += 1;
            }
            if i < data.len() && data[i] == b'#' {
                while i < data.len() && data[i] != b'\n' {
                    i += 1;
                }
            } else {
                break;
            }
        }
        let start = i;
        while i < data.len() && !(data[i] as char).is_whitespace() && data[i] != b'#' {
            i += 1;
        }
        if start == i {
            return None;
        }
        Some((String::from_utf8_lossy(&data[start..i]).into_owned(), i))
    }
    let (magic, i) = next_token(data, 0)?;
    if magic != "P6" {
        return None;
    }
    let (w, i) = next_token(data, i)?;
    let (h, i) = next_token(data, i)?;
    let (maxval, mut i) = next_token(data, i)?;
    let w: usize = w.parse().ok()?;
    let h: usize = h.parse().ok()?;
    if maxval != "255" || w == 0 || h == 0 || w > 2000 || h > 2000 {
        return None;
    }
    // Exactly one whitespace byte separates the header from the raster.
    if i >= data.len() || !(data[i] as char).is_whitespace() {
        return None;
    }
    i += 1;
    let need = w.checked_mul(h)?.checked_mul(3)?;
    if data.len() < i + need {
        return None;
    }
    // Reuse the caller's buffer: clear it, grow only if it is too
    // small (try_reserve so a failure is None, not a panic).
    reuse.clear();
    if reuse.capacity() < w * h {
        // Reserve only the shortfall (capacity is already counted).
        reuse.try_reserve_exact(w * h - reuse.capacity()).ok()?;
    }
    for p in data[i..i + need].chunks_exact(3) {
        reuse.push(0xFF000000 | ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | (p[2] as u32));
    }
    Some((w, h))
}

/// Bresenham line into a u32 pixel buffer, with a square brush of
/// `size` pixels (size is a screen-space brush; scaled down here).
fn draw_line_px(px: &mut [u32], w: usize, h: usize, x0: i32, y0: i32, x1: i32, y1: i32, color: u32, size: i32) {
    let brush = (size / 3).max(1);
    let mut x = x0;
    let mut y = y0;
    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        for by in 0..brush {
            for bx in 0..brush {
                let px_x = x + bx - brush / 2;
                let px_y = y + by - brush / 2;
                if px_x >= 0 && px_y >= 0 && (px_x as usize) < w && (px_y as usize) < h {
                    px[(px_y as usize) * w + px_x as usize] = color;
                }
            }
        }
        if x == x1 && y == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}
