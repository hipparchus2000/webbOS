//! Scheduled inference jobs (Settings pane backend).
//!
//! Jeff's ask: "a settings pane where someone can say run a timed
//! inference script, maybe every hour" — with schedule flexibility:
//! every hour, every day, or whatever. Supported schedules:
//!
//!   every <N>s|m|h|d        interval (5s floor for tests, UI >= 1m)
//!   daily HH:MM             every day at a wall-clock time
//!   weekdays HH:MM          Mon-Fri at a time
//!   weekly <day> HH:MM      one weekday (mon..sun)
//!   <day>[,<day>...] HH:MM  arbitrary weekday set, e.g. mon,wed,fri
//!   once YYYY-MM-DD HH:MM   one-off at a date/time
//!   once +<N>m|h|d          one-off relative to now
//!
//! Jobs persist in /JOBS.TXT (tab-separated, %-escaped, v1) and
//! every run appends one line to /JOBS.LOG. The scheduler ticks
//! from the desktop event loop and the serial prompt loop, so it
//! survives login/logout and runs whether or not Settings is open.
//! It needs a wall clock (RTC on x86, NTP sync on Pi): without one
//! it waits and says so, rather than guessing. Missed runs while
//! powered off coalesce into one run on next boot/tick, then the
//! schedule re-anchors — a daily 07:30 job does not fire 30 times
//! after a month off.
//!
//! Safety: a job is a prompt to the local model through the same
//! tool loop as `ai ask`. The only tools that exist are the
//! allowlisted todo tools (list/add/remove); there is no actuation
//! tool for the LLM to call, and none is added here. Deterministic
//! caps: max jobs, prompt/result length, minimum interval, one
//! job at a time. If the model file is absent the run is logged
//! as an error — never a fabricated answer.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;

use crate::println;

pub const JOBS_PATH: &str = "/JOBS.TXT";
pub const JOBS_LOG_PATH: &str = "/JOBS.LOG";
pub const DEFAULT_MODEL: &str = "/QWEN.GGUF";
pub const DEFAULT_TABLE: &str = "/TOKENS.BIN";
const MAX_JOBS: usize = 32;
const MAX_NAME_CHARS: usize = 40;
const MAX_PROMPT_CHARS: usize = 500;
const MAX_RESULT_CHARS: usize = 800;
const MIN_INTERVAL_SECS: u64 = 5;
const MAX_INTERVAL_SECS: u64 = 366 * 86400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    Every(u64),
    /// Weekday mask, bit 0 = Monday .. bit 6 = Sunday.
    AtTime { days: u8, hour: u8, minute: u8 },
    Once(u64),
}

const DAY_NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

fn parse_hhmm(s: &str) -> Option<(u8, u8)> {
    let (h, m) = s.split_once(':')?;
    let h: u8 = h.parse().ok()?;
    let m: u8 = m.parse().ok()?;
    if h < 24 && m < 60 {
        Some((h, m))
    } else {
        None
    }
}

fn parse_duration(s: &str) -> Option<u64> {
    let (num, mult) = if let Some(n) = s.strip_suffix('s') {
        (n, 1u64)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3600)
    } else if let Some(n) = s.strip_suffix('d') {
        (n, 86400)
    } else {
        return None;
    };
    let n: u64 = num.parse().ok()?;
    n.checked_mul(mult)
}

/// Days since 1970-01-01 for a civil date (Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Weekday of a unix timestamp, 0 = Monday .. 6 = Sunday.
/// 1970-01-01 was a Thursday (= 3 in Mon-first numbering).
fn weekday(unix: u64) -> u8 {
    (((unix / 86400) + 3) % 7) as u8
}

impl Schedule {
    /// Parse a schedule spec. `now` anchors relative one-offs.
    pub fn parse(spec: &str, now: u64) -> Result<Schedule, String> {
        let spec = spec.trim().to_lowercase();
        let parts: Vec<&str> = spec.split_whitespace().collect();
        match parts.as_slice() {
            ["every", dur] => {
                let secs = parse_duration(dur)
                    .ok_or_else(|| format!("bad interval '{}' (want e.g. 30m, 1h, 2d)", dur))?;
                if !(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&secs) {
                    return Err(format!(
                        "interval must be {}s..{}d",
                        MIN_INTERVAL_SECS,
                        MAX_INTERVAL_SECS / 86400
                    ));
                }
                Ok(Schedule::Every(secs))
            }
            ["daily", t] => {
                let (hour, minute) = parse_hhmm(t).ok_or("bad time (want HH:MM)")?;
                Ok(Schedule::AtTime { days: 0x7F, hour, minute })
            }
            ["weekdays", t] => {
                let (hour, minute) = parse_hhmm(t).ok_or("bad time (want HH:MM)")?;
                Ok(Schedule::AtTime { days: 0x1F, hour, minute })
            }
            ["weekly", day, t] => {
                let idx = DAY_NAMES
                    .iter()
                    .position(|d| d == day)
                    .ok_or("bad day (want mon..sun)")?;
                let (hour, minute) = parse_hhmm(t).ok_or("bad time (want HH:MM)")?;
                Ok(Schedule::AtTime { days: 1 << idx, hour, minute })
            }
            ["once", rel] if rel.starts_with('+') => {
                let secs = parse_duration(&rel[1..])
                    .ok_or("bad relative time (want +30m, +2h, +1d)")?;
                Ok(Schedule::Once(now + secs))
            }
            ["once", date, t] => {
                let mut it = date.split('-');
                let (Some(y), Some(m), Some(d)) = (it.next(), it.next(), it.next()) else {
                    return Err(String::from("bad date (want YYYY-MM-DD)"));
                };
                let y: i64 = y.parse().map_err(|_| "bad year")?;
                let m: u32 = m.parse().map_err(|_| "bad month")?;
                let d: u32 = d.parse().map_err(|_| "bad day")?;
                if !(2025..=2100).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
                    return Err(String::from("date out of range"));
                }
                let (hour, minute) = parse_hhmm(t).ok_or("bad time (want HH:MM)")?;
                let days = days_from_civil(y, m, d);
                Ok(Schedule::Once(
                    (days * 86400 + hour as i64 * 3600 + minute as i64 * 60) as u64,
                ))
            }
            [days, t] => {
                let mut mask: u8 = 0;
                for day in days.split(',') {
                    let idx = DAY_NAMES
                        .iter()
                        .position(|d| *d == day)
                        .ok_or_else(|| format!("unknown schedule '{}'", spec))?;
                    mask |= 1 << idx;
                }
                let (hour, minute) = parse_hhmm(t).ok_or("bad time (want HH:MM)")?;
                Ok(Schedule::AtTime { days: mask, hour, minute })
            }
            _ => Err(format!(
                "unknown schedule '{}' (try: every 1h | daily 07:30 | weekdays 07:30 | weekly mon 07:30 | mon,wed,fri 07:30 | once 2026-12-15 07:30 | once +2h)",
                spec
            )),
        }
    }

    /// Canonical spec string (round-trips through `parse`, except
    /// relative one-offs which canonicalise to an absolute date).
    pub fn spec(&self) -> String {
        match *self {
            Schedule::Every(secs) => {
                if secs % 86400 == 0 {
                    format!("every {}d", secs / 86400)
                } else if secs % 3600 == 0 {
                    format!("every {}h", secs / 3600)
                } else if secs % 60 == 0 {
                    format!("every {}m", secs / 60)
                } else {
                    format!("every {}s", secs)
                }
            }
            Schedule::AtTime { days, hour, minute } => {
                if days == 0x7F {
                    format!("daily {:02}:{:02}", hour, minute)
                } else if days == 0x1F {
                    format!("weekdays {:02}:{:02}", hour, minute)
                } else if days.count_ones() == 1 {
                    let idx = days.trailing_zeros() as usize;
                    format!("weekly {} {:02}:{:02}", DAY_NAMES[idx], hour, minute)
                } else {
                    let names: Vec<&str> = (0..7)
                        .filter(|i| days & (1 << i) != 0)
                        .map(|i| DAY_NAMES[i])
                        .collect();
                    format!("{} {:02}:{:02}", names.join(","), hour, minute)
                }
            }
            Schedule::Once(unix) => {
                let (y, m, d, hh, mm) = civil(unix);
                format!("once {:04}-{:02}-{:02} {:02}:{:02}", y, m, d, hh, mm)
            }
        }
    }

    pub fn describe(&self) -> String {
        match *self {
            Schedule::Every(secs) => {
                if secs % 86400 == 0 {
                    format!("every {} day(s)", secs / 86400)
                } else if secs % 3600 == 0 {
                    format!("every {} hour(s)", secs / 3600)
                } else if secs % 60 == 0 {
                    format!("every {} minute(s)", secs / 60)
                } else {
                    format!("every {} second(s)", secs)
                }
            }
            _ => self.spec(),
        }
    }

    /// Next fire time strictly after `now`; None for a past one-off.
    pub fn next_after(&self, now: u64) -> Option<u64> {
        match *self {
            Schedule::Every(secs) => Some(now + secs),
            Schedule::Once(unix) => {
                if unix > now {
                    Some(unix)
                } else {
                    None
                }
            }
            Schedule::AtTime { days, hour, minute } => {
                let midnight = now - (now % 86400);
                for offset in 0..8u64 {
                    let cand = midnight + offset * 86400 + hour as u64 * 3600 + minute as u64 * 60;
                    if cand > now && days & (1 << weekday(cand)) != 0 {
                        return Some(cand);
                    }
                }
                None
            }
        }
    }
}

/// Unix -> (year, month, day, hour, minute), UTC. The RTC/NTP wall
/// clock is treated as local time throughout LenaOS (the setup
/// timezone is recorded but not yet applied to the clock), so job
/// times are in that same clock — stated in the UI.
pub fn civil(unix: u64) -> (i64, u32, u32, u32, u32) {
    let days = (unix / 86400) as i64;
    let secs = unix % 86400;
    // Hinnant civil_from_days.
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, (secs / 3600) as u32, ((secs % 3600) / 60) as u32)
}

pub fn fmt_time(unix: u64) -> String {
    if unix == 0 {
        return String::from("never");
    }
    let (y, m, d, hh, mm) = civil(unix);
    format!("{:04}-{:02}-{:02} {:02}:{:02}", y, m, d, hh, mm)
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: u32,
    pub name: String,
    pub enabled: bool,
    pub schedule: Schedule,
    pub model: String,
    pub table: String,
    pub prompt: String,
    pub last_run: u64,
    pub next_run: u64,
    pub runs: u64,
    pub last_status: String,
    pub last_result: String,
}

static JOBS: Mutex<Option<Vec<Job>>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
static LAST_TICK_MS: AtomicU64 = AtomicU64::new(0);

fn esc(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '%' => out.push_str("%25"),
            '\t' => out.push_str("%09"),
            '\n' => out.push_str("%0A"),
            '\r' => out.push_str("%0D"),
            c => out.push(c),
        }
    }
    out
}

fn unesc(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v as char);
                i += 3;
                continue;
            }
        }
        // Copy one UTF-8 char.
        let rest = &s[i..];
        let ch = rest.chars().next().unwrap_or('?');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn load() -> Vec<Job> {
    let Some(data) = crate::fs::boot_disk::read_file(JOBS_PATH) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&data);
    let now = crate::drivers::timer::wall_clock_unix().unwrap_or(0);
    let mut jobs = Vec::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 12 {
            println!("[jobs] skipping malformed line in {}", JOBS_PATH);
            continue;
        }
        let Ok(schedule) = Schedule::parse(&unesc(f[3]), now) else {
            println!("[jobs] skipping job with bad schedule '{}'", f[3]);
            continue;
        };
        jobs.push(Job {
            id: f[0].parse().unwrap_or(0),
            name: unesc(f[1]),
            enabled: f[2] == "1",
            schedule,
            model: unesc(f[4]),
            table: unesc(f[5]),
            prompt: unesc(f[6]),
            last_run: f[7].parse().unwrap_or(0),
            next_run: f[8].parse().unwrap_or(0),
            runs: f[9].parse().unwrap_or(0),
            last_status: unesc(f[10]),
            last_result: unesc(f[11]),
        });
    }
    jobs
}

fn save(jobs: &[Job]) -> bool {
    let mut out = String::from("# lenaos-jobs v1\n");
    for j in jobs {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            j.id,
            esc(&j.name),
            if j.enabled { 1 } else { 0 },
            esc(&j.schedule.spec()),
            esc(&j.model),
            esc(&j.table),
            esc(&j.prompt),
            j.last_run,
            j.next_run,
            j.runs,
            esc(&j.last_status),
            esc(&j.last_result),
        ));
    }
    let _sys = crate::fs::boot_disk::as_caller(
        crate::fs::boot_disk::WriteCaller::System,
    );
    crate::platform::permissions::with_system_broker(|| {
        crate::fs::boot_disk::write_file(JOBS_PATH, out.as_bytes())
    })
}

fn ensure_loaded(guard: &mut Option<Vec<Job>>) -> &mut Vec<Job> {
    if guard.is_none() {
        let jobs = load();
        println!("[jobs] loaded {} scheduled job(s) from {}", jobs.len(), JOBS_PATH);
        *guard = Some(jobs);
    }
    guard.as_mut().unwrap()
}

/// After a backup restore: drop the cached jobs, reload from
/// disk, re-anchor next_run so overdue jobs do not fire
/// immediately, and disable past one-offs.
pub fn reload_after_restore() {
    let mut guard = JOBS.lock();
    *guard = None;
    let jobs = ensure_loaded(&mut guard);
    let now = crate::drivers::timer::wall_clock_unix().unwrap_or(0);
    if now > 0 {
        for job in jobs.iter_mut() {
            match job.schedule.next_after(now) {
                Some(next) => job.next_run = next,
                None => {
                    job.enabled = false;
                    job.next_run = 0;
                }
            }
        }
        save(jobs);
    }
    println!("[jobs] reloaded after restore ({} job(s), re-anchored)", jobs.len());
}

pub fn list_jobs() -> Vec<Job> {
    let mut guard = JOBS.lock();
    ensure_loaded(&mut guard).clone()
}

pub fn clock_status() -> String {
    match crate::drivers::timer::wall_clock_unix() {
        Some(now) => format!(
            "clock {} ({})",
            fmt_time(now),
            if crate::drivers::timer::wall_clock_trusted() {
                "trusted"
            } else {
                "untrusted"
            }
        ),
        None => String::from("clock not set (no RTC/NTP) - jobs wait"),
    }
}

fn clean(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| *c != '\n' && *c != '\r' && *c != '\t')
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn add_job(name: &str, spec: &str, prompt: &str) -> Result<Job, String> {
    let now = crate::drivers::timer::wall_clock_unix()
        .ok_or("clock not set (no RTC/NTP); cannot schedule")?;
    let schedule = Schedule::parse(spec, now)?;
    let prompt = clean(prompt, MAX_PROMPT_CHARS);
    if prompt.is_empty() {
        return Err(String::from("prompt is empty"));
    }
    let mut guard = JOBS.lock();
    let jobs = ensure_loaded(&mut guard);
    if jobs.len() >= MAX_JOBS {
        return Err(format!("job list is full ({} max)", MAX_JOBS));
    }
    let id = jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
    let name = {
        let n = clean(name, MAX_NAME_CHARS);
        if n.is_empty() {
            format!("job{}", id)
        } else {
            n
        }
    };
    let next_run = schedule.next_after(now).unwrap_or(0);
    let job = Job {
        id,
        name,
        enabled: true,
        schedule,
        model: String::from(DEFAULT_MODEL),
        table: String::from(DEFAULT_TABLE),
        prompt,
        last_run: 0,
        next_run,
        runs: 0,
        last_status: String::from("never run"),
        last_result: String::new(),
    };
    jobs.push(job.clone());
    if !save(jobs) {
        return Err(format!("could not write {}", JOBS_PATH));
    }
    println!(
        "[jobs] added #{} '{}' {} next {}",
        job.id,
        job.name,
        job.schedule.describe(),
        fmt_time(job.next_run)
    );
    Ok(job)
}

pub fn update_job(id: u32, name: &str, spec: &str, prompt: &str) -> Result<Job, String> {
    let now = crate::drivers::timer::wall_clock_unix()
        .ok_or("clock not set (no RTC/NTP); cannot schedule")?;
    let schedule = Schedule::parse(spec, now)?;
    let prompt = clean(prompt, MAX_PROMPT_CHARS);
    if prompt.is_empty() {
        return Err(String::from("prompt is empty"));
    }
    let mut guard = JOBS.lock();
    let jobs = ensure_loaded(&mut guard);
    let job = jobs
        .iter_mut()
        .find(|j| j.id == id)
        .ok_or_else(|| format!("no job #{}", id))?;
    let n = clean(name, MAX_NAME_CHARS);
    if !n.is_empty() {
        job.name = n;
    }
    job.schedule = schedule;
    job.prompt = prompt;
    job.next_run = schedule.next_after(now).unwrap_or(0);
    let out = job.clone();
    if !save(jobs) {
        return Err(format!("could not write {}", JOBS_PATH));
    }
    println!("[jobs] updated #{} '{}' {}", out.id, out.name, out.schedule.describe());
    Ok(out)
}

pub fn delete_job(id: u32) -> Result<(), String> {
    let mut guard = JOBS.lock();
    let jobs = ensure_loaded(&mut guard);
    let before = jobs.len();
    jobs.retain(|j| j.id != id);
    if jobs.len() == before {
        return Err(format!("no job #{}", id));
    }
    if !save(jobs) {
        return Err(format!("could not write {}", JOBS_PATH));
    }
    println!("[jobs] deleted #{}", id);
    Ok(())
}

pub fn set_enabled(id: u32, enabled: bool) -> Result<(), String> {
    let now = crate::drivers::timer::wall_clock_unix().unwrap_or(0);
    let mut guard = JOBS.lock();
    let jobs = ensure_loaded(&mut guard);
    let job = jobs
        .iter_mut()
        .find(|j| j.id == id)
        .ok_or_else(|| format!("no job #{}", id))?;
    job.enabled = enabled;
    if enabled && job.next_run == 0 {
        job.next_run = job.schedule.next_after(now).unwrap_or(0);
    }
    if !save(jobs) {
        return Err(format!("could not write {}", JOBS_PATH));
    }
    println!("[jobs] #{} {}", id, if enabled { "enabled" } else { "disabled" });
    Ok(())
}

pub fn set_model(id: u32, model: &str, table: &str) -> Result<(), String> {
    let mut guard = JOBS.lock();
    let jobs = ensure_loaded(&mut guard);
    let job = jobs
        .iter_mut()
        .find(|j| j.id == id)
        .ok_or_else(|| format!("no job #{}", id))?;
    job.model = clean(model, 120);
    job.table = clean(table, 120);
    if !save(jobs) {
        return Err(format!("could not write {}", JOBS_PATH));
    }
    Ok(())
}

fn append_log(line: &str) {
    let mut text = crate::fs::boot_disk::read_file(JOBS_LOG_PATH)
        .map(|d| String::from_utf8_lossy(&d).into_owned())
        .unwrap_or_default();
    text.push_str(line);
    text.push('\n');
    // Cap the log at ~64 KiB, dropping oldest lines.
    while text.len() > 65536 {
        match text.find('\n') {
            Some(i) => {
                text.drain(..=i);
            }
            None => break,
        }
    }
    let _sys = crate::fs::boot_disk::as_caller(
        crate::fs::boot_disk::WriteCaller::System,
    );
    crate::fs::boot_disk::write_file(JOBS_LOG_PATH, text.as_bytes());
}

pub fn read_log() -> String {
    crate::fs::boot_disk::read_file(JOBS_LOG_PATH)
        .map(|d| String::from_utf8_lossy(&d).into_owned())
        .unwrap_or_default()
}

/// Execute one job now (scheduled or run-now). Synchronous:
/// inference can take a while; callers are the main loops, same
/// as `ai ask` from the serial prompt.
fn execute(job: &Job) -> (String, String) {
    if job.model.is_empty() || !crate::fs::boot_disk::is_file(&job.model) {
        return (
            String::from("error"),
            format!(
                "model not found: {} (set one with: jobs setmodel {} <model.gguf> <tokens.bin>)",
                if job.model.is_empty() { "(none)" } else { &job.model },
                job.id
            ),
        );
    }
    if job.table.is_empty() || !crate::fs::boot_disk::is_file(&job.table) {
        return (
            String::from("error"),
            format!("token table not found: {}", job.table),
        );
    }
    match crate::ai::ask::ask_once(&job.model, &job.table, &job.prompt) {
        Ok(answer) => (String::from("ok"), clean(&answer, MAX_RESULT_CHARS)),
        Err(e) => (String::from("error"), clean(&e, MAX_RESULT_CHARS)),
    }
}

fn run_and_record(id: u32, why: &str) -> Result<String, String> {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err(String::from("another job is already running"));
    }
    let job = {
        let mut guard = JOBS.lock();
        let jobs = ensure_loaded(&mut guard);
        jobs.iter().find(|j| j.id == id).cloned()
    };
    let Some(job) = job else {
        RUNNING.store(false, Ordering::SeqCst);
        return Err(format!("no job #{}", id));
    };
    let now = crate::drivers::timer::wall_clock_unix().unwrap_or(0);
    println!(
        "[jobs] running #{} '{}' ({}) prompt: {}",
        job.id, job.name, why, job.prompt
    );
    let (status, result) = execute(&job);
    println!("[jobs] #{} {}: {}", job.id, status, result);
    append_log(&format!(
        "{} #{} {} {} {}",
        fmt_time(now),
        job.id,
        job.name,
        status,
        result.replace('\n', " ")
    ));
    {
        let mut guard = JOBS.lock();
        let jobs = ensure_loaded(&mut guard);
        if let Some(j) = jobs.iter_mut().find(|j| j.id == id) {
            j.last_run = now;
            j.runs += 1;
            j.last_status = status.clone();
            j.last_result = result.clone();
            // Re-anchor from now: missed runs coalesce, one-offs end.
            j.next_run = if j.enabled {
                j.schedule.next_after(now).unwrap_or(0)
            } else {
                0
            };
            if matches!(j.schedule, Schedule::Once(_)) {
                j.enabled = false;
                j.next_run = 0;
            }
        }
        save(jobs);
    }
    RUNNING.store(false, Ordering::SeqCst);
    Ok(format!("{}: {}", status, result))
}

pub fn run_now(id: u32) -> Result<String, String> {
    run_and_record(id, "run-now")
}

/// Scheduler heartbeat. Cheap when nothing is due: throttled to
/// one check per second. Called from the desktop event loop and
/// the serial prompt loop, so jobs fire logged in or out, with
/// or without the Settings pane open.
pub fn tick() {
    let ms = crate::drivers::timer::elapsed_ms();
    let last = LAST_TICK_MS.load(Ordering::Relaxed);
    if ms < last + 1000 {
        return;
    }
    LAST_TICK_MS.store(ms, Ordering::Relaxed);
    if RUNNING.load(Ordering::SeqCst) {
        return;
    }
    let Some(now) = crate::drivers::timer::wall_clock_unix() else {
        return; // no clock yet; clock_status() says so honestly
    };
    let due: Vec<u32> = {
        let mut guard = JOBS.lock();
        let jobs = ensure_loaded(&mut guard);
        // Backfill next_run for jobs loaded without one.
        let mut changed = false;
        for j in jobs.iter_mut() {
            if j.enabled && j.next_run == 0 {
                if let Some(n) = j.schedule.next_after(now) {
                    j.next_run = n;
                    changed = true;
                }
            }
        }
        if changed {
            save(jobs);
        }
        jobs.iter()
            .filter(|j| j.enabled && j.next_run != 0 && j.next_run <= now)
            .map(|j| j.id)
            .collect()
    };
    for id in due {
        let _ = run_and_record(id, "scheduled");
    }
}

/// Serial command: `jobs ...` (same backend as the Settings pane).
pub fn handle_command(rest: &str) {
    let rest = rest.trim();
    let (verb, arg) = match rest.split_once(char::is_whitespace) {
        Some((v, a)) => (v, a.trim()),
        None => (rest, ""),
    };
    match verb {
        "" | "list" => {
            println!("[jobs] {}", clock_status());
            let jobs = list_jobs();
            if jobs.is_empty() {
                println!("[jobs] no scheduled jobs (jobs add every 1h :: <prompt>)");
            }
            for j in &jobs {
                println!(
                    "[jobs] #{} {} [{}] {} next {} last {} runs {} status {}",
                    j.id,
                    j.name,
                    if j.enabled { "on" } else { "off" },
                    j.schedule.describe(),
                    fmt_time(j.next_run),
                    fmt_time(j.last_run),
                    j.runs,
                    j.last_status
                );
            }
        }
        "add" | "edit" => {
            // jobs add <spec> :: <prompt>
            // jobs edit <id> <spec> :: <prompt>
            let Some((head, prompt)) = arg.split_once("::") else {
                println!("[jobs] usage: jobs {} <schedule> :: <prompt>", verb);
                return;
            };
            let head = head.trim();
            let result = if verb == "add" {
                add_job("", head, prompt.trim())
            } else {
                let Some((id_s, spec)) = head.split_once(char::is_whitespace) else {
                    println!("[jobs] usage: jobs edit <id> <schedule> :: <prompt>");
                    return;
                };
                match id_s.parse::<u32>() {
                    Ok(id) => update_job(id, "", spec.trim(), prompt.trim()),
                    Err(_) => Err(String::from("bad job id")),
                }
            };
            match result {
                Ok(j) => println!(
                    "[jobs] #{} '{}' {} next {}",
                    j.id,
                    j.name,
                    j.schedule.describe(),
                    fmt_time(j.next_run)
                ),
                Err(e) => println!("[jobs] error: {}", e),
            }
        }
        "del" | "delete" => match arg.parse::<u32>() {
            Ok(id) => match delete_job(id) {
                Ok(()) => println!("[jobs] deleted #{}", id),
                Err(e) => println!("[jobs] error: {}", e),
            },
            Err(_) => println!("[jobs] usage: jobs del <id>"),
        },
        "enable" | "disable" => match arg.parse::<u32>() {
            Ok(id) => match set_enabled(id, verb == "enable") {
                Ok(()) => println!("[jobs] #{} {}", id, verb),
                Err(e) => println!("[jobs] error: {}", e),
            },
            Err(_) => println!("[jobs] usage: jobs {} <id>", verb),
        },
        "run" => match arg.parse::<u32>() {
            Ok(id) => match run_now(id) {
                Ok(r) => println!("[jobs] run #{} {}", id, r),
                Err(e) => println!("[jobs] error: {}", e),
            },
            Err(_) => println!("[jobs] usage: jobs run <id>"),
        },
        "show" => match arg.parse::<u32>() {
            Ok(id) => match list_jobs().iter().find(|j| j.id == id) {
                Some(j) => {
                    println!("[jobs] #{} {} [{}] {}", j.id, j.name, if j.enabled { "on" } else { "off" }, j.schedule.describe());
                    println!("[jobs] prompt: {}", j.prompt);
                    println!("[jobs] model: {} table: {}", j.model, j.table);
                    println!("[jobs] next {} last {} runs {}", fmt_time(j.next_run), fmt_time(j.last_run), j.runs);
                    println!("[jobs] status: {} result: {}", j.last_status, j.last_result);
                }
                None => println!("[jobs] error: no job #{}", id),
            },
            Err(_) => println!("[jobs] usage: jobs show <id>"),
        },
        "setmodel" => {
            let parts: Vec<&str> = arg.split_whitespace().collect();
            if parts.len() == 3 {
                if let Ok(id) = parts[0].parse::<u32>() {
                    match set_model(id, parts[1], parts[2]) {
                        Ok(()) => println!("[jobs] #{} model {} table {}", id, parts[1], parts[2]),
                        Err(e) => println!("[jobs] error: {}", e),
                    }
                    return;
                }
            }
            println!("[jobs] usage: jobs setmodel <id> <model.gguf> <tokens.bin>");
        }
        "log" => {
            let log = read_log();
            if log.is_empty() {
                println!("[jobs] log empty");
            } else {
                for line in log.lines().rev().take(20).collect::<Vec<_>>().iter().rev() {
                    println!("[jobs] log {}", line);
                }
            }
        }
        "tick" => {
            LAST_TICK_MS.store(0, Ordering::Relaxed);
            tick();
            println!("[jobs] tick done ({})", clock_status());
        }
        "help" => {
            println!("[jobs] jobs list | add <schedule> :: <prompt> | edit <id> <schedule> :: <prompt>");
            println!("[jobs] jobs del|enable|disable|run|show <id> | setmodel <id> <model> <table> | log | tick");
            println!("[jobs] schedules: every 30m|1h|2d, daily 07:30, weekdays 07:30, weekly mon 07:30, mon,wed,fri 07:30, once 2026-12-15 07:30, once +2h");
        }
        other => println!("[jobs] unknown subcommand '{}' (jobs help)", other),
    }
}
