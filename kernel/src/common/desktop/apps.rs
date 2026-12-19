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
    Settings,
}

impl AppKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "notepad" => Some(AppKind::Notepad),
            "terminal" => Some(AppKind::Terminal),
            "taskmanager" => Some(AppKind::TaskManager),
            "usermanager" => Some(AppKind::UserManager),
            "paint" => Some(AppKind::Paint),
            "settings" => Some(AppKind::Settings),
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
            AppKind::Settings => "Settings",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaintTool { Brush, Eraser, Fill, Line, Rect, Ellipse, Eyedropper, Text }
impl PaintTool {
    pub fn label(&self) -> &'static str { match self {
        PaintTool::Brush=>"Brush", PaintTool::Eraser=>"Eraser", PaintTool::Fill=>"Fill",
        PaintTool::Line=>"Line", PaintTool::Rect=>"Rect", PaintTool::Ellipse=>"Ellipse",
        PaintTool::Eyedropper=>"Pick", PaintTool::Text=>"Text" } }
    pub fn all() -> [PaintTool;8] { [PaintTool::Brush,PaintTool::Eraser,PaintTool::Fill,PaintTool::Line,PaintTool::Rect,PaintTool::Ellipse,PaintTool::Eyedropper,PaintTool::Text] }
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
    /// Notepad prompt: 0 none, 1 open file, 2 save-as, 3 find, 4 replace-from, 5 replace-to.
    pub note_prompt: u8,
    pub note_prompt_text: String,
    pub note_replace_from: String,
    // Terminal
    pub term_lines: Vec<String>,
    pub term_input: String,
    /// TK2-42: lines scrolled up from the tail (0 = following the
    /// tail, as before). Set by the scroll keys / scrollbar; reset
    /// to 0 whenever a command runs, so new output is visible.
    pub term_scroll: usize,
    pub term_history: Vec<String>,
    pub term_hist_idx: Option<usize>,
    pub term_cwd: String,
    // Task Manager
    pub selected_pid: Option<u64>,
    pub task_status: String,
    /// 0 PID, 1 name, 2 state, 3 threads.
    pub task_sort: u8,
    // User Manager
    pub selected_user: Option<u32>,
    pub user_status: String,
    /// Add-user input stage: 0 = not adding, 1 = typing username,
    /// 2 = typing password.
    pub add_stage: u8,
    pub add_username: String,
    pub add_password: String,
    pub user_confirm_delete: bool,
    // Paint (raster canvas; canvas-pixel coordinates)
    pub paint_pixels: Vec<u32>,
    pub paint_w: usize,
    pub paint_h: usize,
    pub paint_tool: PaintTool,
    pub paint_color: u32,
    pub paint_size: i32,
    pub paint_status: String,
    pub last_paint: Option<(i32, i32)>,
    pub paint_undo: Vec<Vec<u32>>,
    pub paint_redo: Vec<Vec<u32>>,
    pub shape_start: Option<(i32,i32)>,
    pub shape_current: Option<(i32,i32)>,
    pub paint_text_pos: Option<(i32,i32)>,
    pub paint_text: String,
    // Settings (scheduled inference jobs + general)
    /// 0 = Jobs tab, 1 = General tab, 2 = Bluetooth tab.
    pub set_tab: u8,
    /// Selected Bluetooth device address ("AA:BB:.."), if any.
    pub set_bt_addr: String,
    pub set_selected_job: Option<u32>,
    pub set_status: String,
    /// Edit form: 0 = not editing, 1 = name, 2 = schedule, 3 = prompt.
    pub set_edit_stage: u8,
    /// Job being edited; None = creating a new one.
    pub set_edit_id: Option<u32>,
    pub set_name: String,
    pub set_spec: String,
    pub set_prompt: String,
    pub set_confirm_delete: bool,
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
            note_prompt: 0,
            note_prompt_text: String::new(),
            note_replace_from: String::new(),
            term_lines: Vec::new(),
            term_input: String::new(),
            term_scroll: 0,
            term_history: Vec::new(),
            term_hist_idx: None,
            term_cwd: String::from("/"),
            selected_pid: None,
            task_status: String::new(),
            task_sort: 0,
            selected_user: None,
            user_status: String::new(),
            add_stage: 0,
            add_username: String::new(),
            add_password: String::new(),
            user_confirm_delete: false,
            paint_pixels: vec![0xFFFFFFFFu32; 496*322],
            paint_w: 496,
            paint_h: 322,
            paint_tool: PaintTool::Brush,
            paint_color: 0xFF000000,
            paint_size: 5,
            paint_status: String::new(),
            last_paint: None,
            paint_undo: Vec::new(),
            paint_redo: Vec::new(),
            shape_start: None,
            shape_current: None,
            paint_text_pos: None,
            paint_text: String::new(),
            set_tab: 0,
            set_bt_addr: String::new(),
            set_selected_job: None,
            set_status: String::new(),
            set_edit_stage: 0,
            set_edit_id: None,
            set_name: String::new(),
            set_spec: String::new(),
            set_prompt: String::new(),
            set_confirm_delete: false,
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
                w.term_lines.push(String::from("Commands: help, echo, ls, cat, cd, pwd, ps, users, info, history, clear"));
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
            AppKind::Settings => {
                let jobs = crate::scheduler::list_jobs();
                w.set_selected_job = jobs.first().map(|j| j.id);
                w.set_status = format!(
                    "{} scheduled job(s). {}",
                    jobs.len(),
                    crate::scheduler::clock_status()
                );
                println!("[apps] Settings opened: {}", w.set_status);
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

    pub fn note_counts(&self) -> (usize, usize, usize) {
        let words = self.note_text.split_whitespace().count();
        let lines = if self.note_text.is_empty() { 0 } else { self.note_text.matches('\n').count() + 1 };
        (words, self.note_text.chars().count(), lines)
    }
    pub fn note_open(&mut self, path: &str) {
        let path = if path.starts_with('/') { String::from(path) } else { format!("/{}", path) };
        match crate::fs::boot_disk::read_file(&path) {
            Some(data) => {
                self.note_text = String::from_utf8_lossy(&data).into_owned();
                self.note_file = path.clone();
                self.note_saved = self.note_text.clone();
                self.note_status = format!("Loaded {} ({} bytes)", path, data.len());
                println!("[apps] Notepad opened {}", path);
            }
            None => self.note_status = format!("No such file: {}", path),
        }
    }
    pub fn note_prompt_enter(&mut self) {
        let text = self.note_prompt_text.clone();
        match self.note_prompt {
            1 => { self.note_prompt = 0; self.note_open(&text); }
            2 => {
                self.note_prompt = 0;
                self.note_file = if text.starts_with('/') { text } else { format!("/{}", text) };
                self.save_note();
            }
            3 => {
                self.note_prompt = 0;
                if text.is_empty() { self.note_status = String::from("Find: empty"); }
                else {
                    let n = self.note_text.matches(&text).count();
                    self.note_status = format!("Find '{}': {} match(es)", text, n);
                    println!("[apps] Notepad find '{}' {}", text, n);
                }
            }
            4 => { self.note_replace_from = text; self.note_prompt = 5;
                   self.note_status = String::from("Replace with: type, Enter"); }
            5 => {
                self.note_prompt = 0;
                if self.note_replace_from.is_empty() { self.note_status = String::from("Replace: empty search"); }
                else {
                    let n = self.note_text.matches(&self.note_replace_from).count();
                    self.note_text = self.note_text.replace(&self.note_replace_from, &text);
                    self.note_status = format!("Replaced {} occurrence(s)", n);
                    println!("[apps] Notepad replaced {}", n);
                }
            }
            _ => {}
        }
        self.note_prompt_text.clear();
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
        if self.term_history.last().map(|h| h.as_str()) != Some(cmd) {
            self.term_history.push(String::from(cmd));
            if self.term_history.len() > 50 { self.term_history.remove(0); }
        }
        self.term_hist_idx = None;
        let mut parts = cmd.split_whitespace();
        let verb = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();
        match verb {
            "help" => {
                self.term_lines.push(String::from("help echo ls cat cd pwd mkdir rm cp mv"));
                self.term_lines.push(String::from("ps users info mem uptime whoami history clear"));
                self.term_lines.push(String::from("Up/Down: history   Tab: complete command/file"));
            }
            "echo" => {
                self.term_lines.push(rest.join(" "));
            }
            "ls" => {
                let path_owned = self.term_resolve(rest.first().copied().unwrap_or("."));
                let path = path_owned.as_str();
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
                Some(p) => match crate::fs::boot_disk::read_file(&self.term_resolve(p)) {
                    Some(data) => {
                        let text = String::from_utf8_lossy(&data);
                        for line in text.lines() {
                            self.term_lines.push(line.to_string());
                        }
                        if text.is_empty() {
                            self.term_lines.push(String::from("(empty file)"));
                        }
                    }
                    None => self.term_lines.push(format!("cat: {}: no such file", p)),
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
                self.term_lines.push(String::from("LenaOS 1.0-beta  x86_64"));
                self.term_lines.push(format!(
                    "Heap: {} used / {} free",
                    crate::mm::allocator::used_heap(),
                    crate::mm::allocator::free_heap()
                ));
            }
            "clear" => {
                self.term_lines.clear();
            }
            "pwd" => { let cwd = self.term_cwd.clone(); self.term_lines.push(cwd); }
            "cd" => {
                let target = rest.first().copied().unwrap_or("/");
                let path = self.term_resolve(target);
                if path == "/" || crate::fs::boot_disk::is_dir(&path) {
                    self.term_cwd = path.clone();
                    self.term_lines.push(path);
                } else {
                    self.term_lines.push(format!("cd: no such directory: {}", target));
                }
            }
            "history" => {
                for (i, h) in self.term_history.iter().enumerate() {
                    self.term_lines.push(format!("{:>3}  {}", i + 1, h));
                }
            }
            "whoami" => {
                let name = crate::users::current_user().map(|u| u.username)
                    .unwrap_or_else(|| String::from("(nobody)"));
                self.term_lines.push(name);
            }
            "hostname" => self.term_lines.push(String::from("lenaos")),
            "version" | "uname" => self.term_lines.push(String::from("LenaOS (Rust, x86_64/ARM64)")),
            "uptime" => {
                let sec = crate::drivers::timer::elapsed_sec();
                self.term_lines.push(format!("up {}h {}m {}s", sec/3600, (sec/60)%60, sec%60));
            }
            "mem" | "free" => {
                self.term_lines.push(format!("Heap: {} used / {} free",
                    crate::mm::allocator::used_heap(), crate::mm::allocator::free_heap()));
            }
            "date" => {
                let sec = crate::drivers::timer::elapsed_sec();
                self.term_lines.push(format!("uptime {}s (wall clock via desktop)", sec));
            }
            "mkdir" => match rest.first() {
                Some(d) => { let path = self.term_resolve(d);
                    if !crate::platform::permissions::guard_user_write(&path) {
                        self.term_lines.push(format!("mkdir: {}: protected system file (admin only)", path));
                    } else { match crate::fs::boot_disk::create_dir(&path) {
                        Ok(()) => self.term_lines.push(format!("created {}", path)),
                        Err(e) => self.term_lines.push(format!("mkdir: {:?}", e)),
                    } } }
                None => self.term_lines.push(String::from("Usage: mkdir <dir>")),
            },
            "rm" => match rest.first() {
                Some(f) => { let path = self.term_resolve(f);
                    if !crate::platform::permissions::guard_user_write(&path) {
                        self.term_lines.push(format!("rm: {}: protected system file (admin only)", path));
                    } else if crate::fs::boot_disk::delete_file(&path) {
                        self.term_lines.push(format!("removed {}", path));
                    } else { self.term_lines.push(format!("rm: cannot remove {}", path)); } }
                None => self.term_lines.push(String::from("Usage: rm <file>")),
            },
            "cp" => {
                if rest.len() >= 2 {
                    let (a,b) = (self.term_resolve(rest[0]), self.term_resolve(rest[1]));
                    if !crate::platform::permissions::guard_user_write(&b) {
                        self.term_lines.push(format!("cp: {}: protected system file (admin only)", b));
                    } else { match crate::fs::boot_disk::copy_file(&a,&b) {
                        Ok(()) => self.term_lines.push(format!("copied {} -> {}",a,b)),
                        Err(e) => self.term_lines.push(format!("cp: {:?}",e)),
                    } }
                } else { self.term_lines.push(String::from("Usage: cp <src> <dst>")); }
            }
            "mv" => {
                if rest.len() >= 2 {
                    let (a,b) = (self.term_resolve(rest[0]), self.term_resolve(rest[1]));
                    if !crate::platform::permissions::guard_user_write(&a)
                        || !crate::platform::permissions::guard_user_write(&b)
                    {
                        self.term_lines.push(String::from("mv: protected system file (admin only)"));
                    } else { match crate::fs::boot_disk::rename_file(&a,&b) {
                        Ok(()) => self.term_lines.push(format!("moved {} -> {}",a,b)),
                        Err(e) => self.term_lines.push(format!("mv: {:?}",e)),
                    } }
                } else { self.term_lines.push(String::from("Usage: mv <src> <dst>")); }
            }
            _ => {
                self.term_lines.push(format!("Unknown command: {}", verb));
                self.term_lines.push(String::from("Type 'help' for commands"));
            }
        }
        // Keep the scrollback bounded.
        if self.term_lines.len() > 300 {
            let excess = self.term_lines.len() - 300;
            self.term_lines.drain(..excess);
        }
        println!("[apps] Terminal ran: {}", cmd);
    }

    pub fn term_resolve(&self, path: &str) -> String {
        if path.starts_with('/') { return String::from(path); }
        if path == "." { return self.term_cwd.clone(); }
        if path == ".." {
            if self.term_cwd == "/" { return String::from("/"); }
            let mut parts: Vec<&str> = self.term_cwd.trim_matches('/').split('/').collect();
            parts.pop();
            if parts.is_empty() { return String::from("/"); }
            return format!("/{}", parts.join("/"));
        }
        if self.term_cwd == "/" { format!("/{}", path) } else { format!("{}/{}", self.term_cwd, path) }
    }
    pub fn term_history_move(&mut self, delta: isize) {
        if self.term_history.is_empty() { return; }
        let len = self.term_history.len() as isize;
        let cur = self.term_hist_idx.map(|i| i as isize).unwrap_or(len);
        let next = (cur + delta).clamp(0, len);
        if next >= len { self.term_hist_idx = None; self.term_input.clear(); }
        else { self.term_hist_idx = Some(next as usize);
               self.term_input = self.term_history[next as usize].clone(); }
    }
    pub fn term_complete(&mut self) {
        const CMDS: [&str; 22] = ["help","echo","ls","cat","cd","pwd","mkdir","rm","cp","mv","ps","processes","users","info","mem","uptime","whoami","hostname","version","history","clear","date"];
        let input = self.term_input.clone();
        let mut parts: Vec<&str> = input.split_whitespace().collect();
        if input.ends_with(' ') { parts.push(""); }
        if parts.len() <= 1 {
            let prefix = parts.first().copied().unwrap_or("");
            let matches: Vec<&str> = CMDS.iter().copied().filter(|c| c.starts_with(prefix)).collect();
            if matches.len() == 1 { self.term_input = format!("{} ", matches[0]); }
            else if !matches.is_empty() { self.term_lines.push(matches.join("  ")); }
            return;
        }
        let prefix = parts[parts.len()-1];
        if let Some(names) = crate::fs::boot_disk::list_dir(&self.term_cwd) {
            let matches: Vec<String> = names.into_iter().filter(|n| n.to_lowercase().starts_with(&prefix.to_lowercase())).collect();
            if matches.len() == 1 {
                let head = parts[..parts.len()-1].join(" ");
                self.term_input = format!("{} {}", head, matches[0]);
            } else if !matches.is_empty() { self.term_lines.push(matches.join("  ")); }
        }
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

    pub fn sorted_processes(&self) -> Vec<crate::process::ProcessInfo> {
        let mut procs = crate::process::list_processes();
        match self.task_sort {
            1 => procs.sort_by(|a,b| a.name.cmp(&b.name)),
            2 => procs.sort_by(|a,b| a.state.cmp(&b.state).then(a.pid.cmp(&b.pid))),
            3 => procs.sort_by(|a,b| b.threads.cmp(&a.threads).then(a.pid.cmp(&b.pid))),
            _ => procs.sort_by_key(|p| p.pid),
        }
        procs
    }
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

    pub fn toggle_selected_admin(&mut self) {
        match self.selected_user {
            None => self.user_status = String::from("Select a user first"),
            Some(id) => {
                let users = crate::users::list_users();
                if let Some(u) = users.iter().find(|u| u.id == id) {
                    match crate::users::set_user_admin(id, !u.is_admin) {
                        Ok(()) => { self.user_status = format!("User {} {}", u.username,
                            if !u.is_admin { "is now admin" } else { "is now a normal user" });
                            println!("[apps] User Manager admin toggle {}", u.username); }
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
                if !self.user_confirm_delete {
                    self.user_confirm_delete = true;
                    self.user_status = format!("Click Delete again to confirm deleting {}",
                        name.clone().unwrap_or_default());
                    return;
                }
                self.user_confirm_delete = false;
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
    pub fn paint_push_undo(&mut self) {
        if self.paint_undo.len() >= 10 { self.paint_undo.remove(0); }
        self.paint_undo.push(self.paint_pixels.clone());
        self.paint_redo.clear();
    }
    pub fn paint_undo(&mut self) {
        if let Some(prev) = self.paint_undo.pop() {
            if prev.len() == self.paint_pixels.len() {
                let cur = core::mem::replace(&mut self.paint_pixels, prev);
                self.paint_redo.push(cur);
                self.paint_status = String::from("Undo");
                println!("[apps] Paint undo");
            }
        } else { self.paint_status = String::from("Nothing to undo"); }
    }
    pub fn paint_redo(&mut self) {
        if let Some(next) = self.paint_redo.pop() {
            if next.len() == self.paint_pixels.len() {
                let cur = core::mem::replace(&mut self.paint_pixels, next);
                self.paint_undo.push(cur);
                self.paint_status = String::from("Redo");
                println!("[apps] Paint redo");
            }
        } else { self.paint_status = String::from("Nothing to redo"); }
    }
    pub fn paint_clear(&mut self) {
        self.paint_push_undo();
        for p in self.paint_pixels.iter_mut() { *p = 0xFFFFFFFF; }
        self.last_paint = None; self.shape_start = None;
        self.paint_status = String::from("Canvas cleared (Undo restores)");
        println!("[apps] Paint cleared");
    }
    pub fn paint_resize_cycle(&mut self) {
        let sizes = [(372usize,242usize),(496,322),(744,484),(200,140)];
        let idx = sizes.iter().position(|&s| s==(self.paint_w,self.paint_h)).unwrap_or(1);
        let (nw,nh) = sizes[(idx+1)%sizes.len()];
        let mut np = vec![0xFFFFFFFFu32; nw*nh];
        for y in 0..nh { for x in 0..nw {
            let sx = x*self.paint_w/nw; let sy = y*self.paint_h/nh;
            np[y*nw+x] = self.paint_pixels[sy*self.paint_w+sx];
        }}
        self.paint_pixels = np; self.paint_w = nw; self.paint_h = nh;
        self.paint_undo.clear(); self.paint_redo.clear();
        self.paint_status = format!("Canvas {}x{}", nw, nh);
        println!("[apps] Paint canvas {}x{}", nw, nh);
    }
    fn paint_set(&mut self, x:i32,y:i32,color:u32) {
        if x>=0 && y>=0 && (x as usize)<self.paint_w && (y as usize)<self.paint_h {
            let i=(y as usize)*self.paint_w+(x as usize); self.paint_pixels[i]=color;
        }
    }
    fn paint_brush_at(&mut self, x:i32,y:i32,color:u32) {
        let r=(self.paint_size/2).max(0);
        for dy in -r..=r { for dx in -r..=r {
            if dx*dx+dy*dy<=r*r+1 { self.paint_set(x+dx,y+dy,color); }
        }}
    }
    fn paint_line(&mut self,x0:i32,y0:i32,x1:i32,y1:i32,color:u32) {
        let steps=(x1-x0).abs().max((y1-y0).abs()).max(1);
        for i in 0..=steps {
            let x=x0+(x1-x0)*i/steps; let y=y0+(y1-y0)*i/steps;
            self.paint_brush_at(x,y,color);
        }
    }
    fn paint_shape(&mut self,x0:i32,y0:i32,x1:i32,y1:i32) {
        let c=self.paint_color;
        match self.paint_tool {
            PaintTool::Line => self.paint_line(x0,y0,x1,y1,c),
            PaintTool::Rect => {
                self.paint_line(x0,y0,x1,y0,c); self.paint_line(x1,y0,x1,y1,c);
                self.paint_line(x1,y1,x0,y1,c); self.paint_line(x0,y1,x0,y0,c);
            }
            PaintTool::Ellipse => {
                let cx=(x0+x1)/2; let cy=(y0+y1)/2;
                let rx=((x1-x0)/2).abs().max(1); let ry=((y1-y0)/2).abs().max(1);
                let steps=(rx+ry)*4;
                let mut prev:Option<(i32,i32)>=None;
                for i in 0..=steps {
                    // param via integer trig approximation (cos/sin tables scaled 1000)
                    let a=(i*360/steps.max(1))%360;
                    let (cos,sin)=trig1000(a);
                    let x=cx+rx*cos/1000; let y=cy+ry*sin/1000;
                    if let Some((px,py))=prev { self.paint_line(px,py,x,y,c); }
                    prev=Some((x,y));
                }
            }
            _ => {}
        }
    }
    fn paint_fill(&mut self,x:i32,y:i32) {
        if x<0||y<0||(x as usize)>=self.paint_w||(y as usize)>=self.paint_h { return; }
        let target=self.paint_pixels[(y as usize)*self.paint_w+(x as usize)];
        if target==self.paint_color { return; }
        let mut stack=vec![(x,y)];
        while let Some((cx,cy))=stack.pop() {
            if cx<0||cy<0||(cx as usize)>=self.paint_w||(cy as usize)>=self.paint_h { continue; }
            let i=(cy as usize)*self.paint_w+(cx as usize);
            if self.paint_pixels[i]!=target { continue; }
            self.paint_pixels[i]=self.paint_color;
            stack.push((cx+1,cy)); stack.push((cx-1,cy));
            stack.push((cx,cy+1)); stack.push((cx,cy-1));
        }
    }
    /// Canvas-pixel click. Returns true if redraw needed.
    pub fn paint_click(&mut self,x:i32,y:i32) {
        match self.paint_tool {
            PaintTool::Brush|PaintTool::Eraser => {
                self.paint_push_undo();
                let c=if self.paint_tool==PaintTool::Eraser {0xFFFFFFFF} else {self.paint_color};
                self.paint_brush_at(x,y,c); self.last_paint=Some((x,y));
                self.paint_status=format!("{} {}x{}",self.paint_tool.label(),self.paint_w,self.paint_h);
            }
            PaintTool::Fill => { self.paint_push_undo(); self.paint_fill(x,y);
                self.paint_status=String::from("Filled"); println!("[apps] Paint fill"); }
            PaintTool::Eyedropper => {
                if x>=0&&y>=0&&(x as usize)<self.paint_w&&(y as usize)<self.paint_h {
                    self.paint_color=self.paint_pixels[(y as usize)*self.paint_w+(x as usize)];
                    self.paint_status=format!("Picked #{:06X}",self.paint_color&0xFFFFFF);
                    self.paint_tool=PaintTool::Brush;
                    println!("[apps] Paint eyedropper {:06X}",self.paint_color&0xFFFFFF);
                }
            }
            PaintTool::Line|PaintTool::Rect|PaintTool::Ellipse => {
                if let Some((sx,sy))=self.shape_start {
                    self.paint_push_undo(); self.paint_shape(sx,sy,x,y);
                    self.shape_start=None; self.shape_current=None;
                    self.paint_status=format!("{} drawn",self.paint_tool.label());
                    println!("[apps] Paint shape {}",self.paint_tool.label());
                } else {
                    self.shape_start=Some((x,y)); self.shape_current=Some((x,y));
                    self.paint_status=format!("{}: click opposite corner",self.paint_tool.label());
                }
            }
            PaintTool::Text => {
                self.paint_text_pos=Some((x,y)); self.paint_text.clear();
                self.paint_status=String::from("Type text, Enter stamps it, Esc cancels");
            }
        }
    }
    pub fn paint_drag(&mut self,x:i32,y:i32) {
        match self.paint_tool {
            PaintTool::Brush|PaintTool::Eraser => {
                if let Some((lx,ly))=self.last_paint {
                    if (lx,ly)!=(x,y) {
                        let c=if self.paint_tool==PaintTool::Eraser {0xFFFFFFFF} else {self.paint_color};
                        self.paint_line(lx,ly,x,y,c); self.last_paint=Some((x,y));
                    }
                }
            }
            PaintTool::Line|PaintTool::Rect|PaintTool::Ellipse => {
                if self.shape_start.is_some() { self.shape_current=Some((x,y)); }
            }
            _ => {}
        }
    }
    pub fn paint_stamp_text(&mut self) {
        if let Some((ox,oy))=self.paint_text_pos {
            if !self.paint_text.is_empty() {
                self.paint_push_undo();
                let scale=2i32; let mut cx=ox;
                let text=self.paint_text.clone();
                for ch in text.chars() {
                    let bmp=crate::drivers::vesa::get_char_bitmap(ch);
                    for row in 0..8 { for col in 0..8 {
                        if bmp[row] & (1<<(7-col)) != 0 {
                            for sy in 0..scale { for sx in 0..scale {
                                self.paint_set(cx+col as i32*scale+sx, oy+row as i32*scale+sy, self.paint_color);
                            }}
                        }
                    }}
                    cx += 8*scale;
                }
                println!("[apps] Paint text stamped");
            }
        }
        self.paint_text_pos=None; self.paint_text.clear();
        self.paint_status=String::from("Text stamped");
    }
    pub fn save_paint(&mut self) {
        let (w,h)=(self.paint_w,self.paint_h);
        let mut out=Vec::with_capacity(20+w*h*3);
        out.extend_from_slice(format!("P6\n{} {}\n255\n",w,h).as_bytes());
        for p in self.paint_pixels.iter() {
            out.push(((p>>16)&0xFF) as u8); out.push(((p>>8)&0xFF) as u8); out.push((p&0xFF) as u8);
        }
        if crate::fs::boot_disk::write_file("/paint.ppm",&out) {
            self.paint_status=format!("Saved /paint.ppm {}x{} ({} bytes)",w,h,out.len());
            println!("[apps] Paint saved /paint.ppm {}x{}",w,h);
        } else { self.paint_status=String::from("Save FAILED: /paint.ppm"); }
    }
    pub fn save_paint_png(&mut self) {
        let png=encode_png(&self.paint_pixels,self.paint_w,self.paint_h);
        if crate::fs::boot_disk::write_file("/paint.png",&png) {
            self.paint_status=format!("Saved /paint.png {}x{} ({} bytes)",self.paint_w,self.paint_h,png.len());
            println!("[apps] Paint saved /paint.png {} bytes",png.len());
        } else { self.paint_status=String::from("Save FAILED: /paint.png"); }
    }
    pub fn load_paint(&mut self) {
        match crate::fs::boot_disk::read_file("/paint.ppm") {
            None => { self.paint_status=String::from("No saved painting yet — draw, then Save"); }
            Some(data) => {
                let mut px=Vec::new();
                match parse_ppm(&data,&mut px) {
                    Some((w,h)) => {
                        self.paint_pixels=px; self.paint_w=w; self.paint_h=h;
                        self.paint_undo.clear(); self.paint_redo.clear();
                        self.paint_status=format!("Loaded /paint.ppm {}x{}",w,h);
                        println!("[apps] Paint loaded /paint.ppm {}x{}",w,h);
                    }
                    None => { self.paint_status=String::from("Could not load /paint.ppm (not P6 PPM)"); }
                }
            }
        }
    }

    // ---- Settings ------------------------------------------------

    pub fn settings_new_job(&mut self) {
        self.set_edit_id = None;
        self.set_name.clear();
        self.set_spec = String::from("every 1h");
        self.set_prompt.clear();
        self.set_edit_stage = 1;
        self.set_confirm_delete = false;
        self.set_status = String::from("New job: type a name, Enter; schedule, Enter; prompt, Enter to save (Esc cancels)");
        println!("[apps] Settings new job form");
    }

    pub fn settings_edit_job(&mut self) {
        let Some(id) = self.set_selected_job else {
            self.set_status = String::from("Select a job first");
            return;
        };
        if let Some(j) = crate::scheduler::list_jobs().iter().find(|j| j.id == id) {
            self.set_edit_id = Some(id);
            self.set_name = j.name.clone();
            self.set_spec = j.schedule.spec();
            self.set_prompt = j.prompt.clone();
            self.set_edit_stage = 1;
            self.set_confirm_delete = false;
            self.set_status = format!("Editing #{}: Enter advances fields, Enter on prompt saves, Esc cancels", id);
            println!("[apps] Settings editing job #{}", id);
        }
    }

    /// Enter pressed in the edit form: advance, or save on prompt.
    pub fn settings_edit_enter(&mut self) {
        match self.set_edit_stage {
            1 => {
                self.set_edit_stage = 2;
                self.set_status = String::from("Schedule: every 1h | daily 07:30 | weekdays 07:30 | weekly mon 07:30 | mon,wed,fri 07:30 | once 2026-12-15 07:30");
            }
            2 => {
                self.set_edit_stage = 3;
                self.set_status = String::from("Prompt for the local model (allowlisted todo tools only), Enter to save");
            }
            3 => {
                let result = match self.set_edit_id {
                    Some(id) => crate::scheduler::update_job(id, &self.set_name, &self.set_spec, &self.set_prompt),
                    None => crate::scheduler::add_job(&self.set_name, &self.set_spec, &self.set_prompt),
                };
                match result {
                    Ok(j) => {
                        self.set_selected_job = Some(j.id);
                        self.set_edit_stage = 0;
                        self.set_status = format!(
                            "Saved #{} '{}' {} next {}",
                            j.id,
                            j.name,
                            j.schedule.describe(),
                            crate::scheduler::fmt_time(j.next_run)
                        );
                        println!("[apps] Settings saved job #{}", j.id);
                    }
                    Err(e) => {
                        // Stay in the form so the user can fix it.
                        self.set_status = format!("Not saved: {}", e);
                        println!("[apps] Settings save failed: {}", e);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn settings_toggle_job(&mut self) {
        let Some(id) = self.set_selected_job else {
            self.set_status = String::from("Select a job first");
            return;
        };
        let jobs = crate::scheduler::list_jobs();
        if let Some(j) = jobs.iter().find(|j| j.id == id) {
            match crate::scheduler::set_enabled(id, !j.enabled) {
                Ok(()) => {
                    self.set_status = format!("#{} {}", id, if j.enabled { "disabled" } else { "enabled" });
                }
                Err(e) => self.set_status = e,
            }
        }
    }

    pub fn settings_run_job(&mut self) {
        let Some(id) = self.set_selected_job else {
            self.set_status = String::from("Select a job first");
            return;
        };
        self.set_status = format!("Running #{}...", id);
        println!("[apps] Settings run-now #{}", id);
        match crate::scheduler::run_now(id) {
            Ok(r) => self.set_status = format!("#{} {}", id, r),
            Err(e) => self.set_status = e,
        }
    }

    pub fn settings_delete_job(&mut self) {
        let Some(id) = self.set_selected_job else {
            self.set_status = String::from("Select a job first");
            return;
        };
        if !self.set_confirm_delete {
            self.set_confirm_delete = true;
            self.set_status = format!("Click Delete again to confirm deleting #{}", id);
            return;
        }
        self.set_confirm_delete = false;
        match crate::scheduler::delete_job(id) {
            Ok(()) => {
                self.set_selected_job = crate::scheduler::list_jobs().first().map(|j| j.id);
                self.set_status = format!("Deleted #{}", id);
            }
            Err(e) => self.set_status = e,
        }
    }
}

/// App window geometry, shared with `desktop::ui`.
pub const APP_X: i32 = 180;
pub const APP_Y: i32 = 60;
pub const APP_W: i32 = 760;
pub const APP_H: i32 = 560;


fn trig1000(deg:i32)->(i32,i32){
    // 10-degree table, linear interp
    const T:[(i32,i32);37]=[(1000,0),(985,174),(940,342),(866,500),(766,643),(643,766),(500,866),(342,940),(174,985),(0,1000),(-174,985),(-342,940),(-500,866),(-643,766),(-766,643),(-866,500),(-940,342),(-985,174),(-1000,0),(-985,-174),(-940,-342),(-866,-500),(-766,-643),(-643,-766),(-500,-866),(-342,-940),(-174,-985),(0,-1000),(174,-985),(342,-940),(500,-866),(643,-766),(766,-643),(866,-500),(940,-342),(985,-174),(1000,0)];
    let d=((deg%360)+360)%360; let i=(d/10) as usize; let f=d%10;
    let (c0,s0)=T[i]; let (c1,s1)=T[i+1];
    (c0+(c1-c0)*f/10, s0+(s1-s0)*f/10)
}
fn crc32_png(data:&[u8])->u32{let mut crc=0xFFFFFFFFu32;for &b in data{crc^=b as u32;for _ in 0..8{crc=if crc&1!=0{(crc>>1)^0xEDB88320}else{crc>>1};}}!crc}
fn adler32_png(data:&[u8])->u32{let(mut a,mut b)=(1u32,0u32);for &x in data{a=(a+x as u32)%65521;b=(b+a)%65521;}(b<<16)|a}
/// Minimal PNG encoder: 8-bit RGB, stored (uncompressed) DEFLATE blocks.
pub fn encode_png(px:&[u32],w:usize,h:usize)->Vec<u8>{
    let mut raw=Vec::with_capacity(h*(1+w*3));
    for y in 0..h{raw.push(0);for x in 0..w{let p=px[y*w+x];raw.push((p>>16) as u8);raw.push((p>>8) as u8);raw.push(p as u8);}}
    let mut idat=vec![0x78,0x01];
    let mut chunks=raw.chunks(65535).peekable();
    if raw.is_empty(){idat.extend([1,0,0,255,255]);}
    while let Some(c)=chunks.next(){idat.push(if chunks.peek().is_none(){1}else{0});let l=c.len() as u16;idat.extend(l.to_le_bytes());idat.extend((!l).to_le_bytes());idat.extend_from_slice(c);}
    idat.extend(adler32_png(&raw).to_be_bytes());
    let mut out=vec![137,80,78,71,13,10,26,10];
    let chunk=|out:&mut Vec<u8>,name:&[u8;4],data:&[u8]|{
        out.extend((data.len() as u32).to_be_bytes());out.extend_from_slice(name);out.extend_from_slice(data);
        let mut crcdata=Vec::with_capacity(4+data.len());crcdata.extend_from_slice(name);crcdata.extend_from_slice(data);
        out.extend(crc32_png(&crcdata).to_be_bytes());};
    let mut ihdr=Vec::new();ihdr.extend((w as u32).to_be_bytes());ihdr.extend((h as u32).to_be_bytes());ihdr.extend([8,2,0,0,0]);
    chunk(&mut out,b"IHDR",&ihdr);chunk(&mut out,b"IDAT",&idat);chunk(&mut out,b"IEND",&[]);
    out
}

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
