//! Voice music: play by artist / album / song / playlist.
//!
//! Library: scans /MUSIC (then /) for .MP3 files, reading ID3v2
//! title/artist/album/track (filename fallback), plus .M3U
//! playlists. Voice: `music voice <whisper.gguf> <wav|record[:ms]>`
//! transcribes with the existing Whisper path and feeds the text
//! to the same command parser as `music play <words...>`:
//!   "play artist East Pointers"   "play album Gordon"
//!   "play song Hello City"        "play playlist favourites"
//!   "play Hello City by Barenaked Ladies"
//!   "play East Pointers" (artist, then album, then song)
//!   "next" / "stop" / "shuffle on"
//! Matching is forgiving (case/punctuation-insensitive, token
//! overlap + edit distance) because transcripts are imperfect.
//! Playback uses the kernel MP3 decoder + PCM path, whole-track
//! (blocking) as `audio mp3` does; the queue advances on `next`
//! or automatically through a playlist when played as one.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use crate::println;

#[derive(Clone, Debug, Default)]
pub struct Track {
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track_no: u32,
}

#[derive(Clone, Debug)]
pub struct Playlist {
    pub name: String,
    pub path: String,
    pub entries: Vec<String>, // track paths
}

struct State {
    tracks: Vec<Track>,
    playlists: Vec<Playlist>,
    queue: Vec<usize>, // indices into tracks
    queue_pos: usize,
    shuffle: bool,
    scanned: bool,
    now_playing: String,
}

static STATE: Mutex<State> = Mutex::new(State {
    tracks: Vec::new(),
    playlists: Vec::new(),
    queue: Vec::new(),
    queue_pos: 0,
    shuffle: false,
    scanned: false,
    now_playing: String::new(),
});

// ============================ ID3 ============================

fn id3_text(data: &[u8]) -> String {
    if data.is_empty() {
        return String::new();
    }
    let enc = data[0];
    let body = &data[1..];
    let s = match enc {
        1 | 2 => {
            // UTF-16 with/without BOM.
            let mut units: Vec<u16> = Vec::new();
            let mut i = if body.len() >= 2 && ((body[0] == 0xFF && body[1] == 0xFE) || (body[0] == 0xFE && body[1] == 0xFF)) {
                2
            } else {
                0
            };
            let be = enc == 2 || (body.len() >= 2 && body[0] == 0xFE);
            while i + 1 < body.len() {
                units.push(if be {
                    u16::from_be_bytes([body[i], body[i + 1]])
                } else {
                    u16::from_le_bytes([body[i], body[i + 1]])
                });
                i += 2;
            }
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(body).into_owned(),
    };
    String::from(s.trim_matches('\0').trim())
}

/// Parse ID3v2 (2.2/2.3/2.4) title/artist/album/track. Pure.
pub fn parse_id3(data: &[u8]) -> (String, String, String, u32) {
    let (mut title, mut artist, mut album, mut track_no) =
        (String::new(), String::new(), String::new(), 0u32);
    if data.len() < 10 || &data[0..3] != b"ID3" {
        return (title, artist, album, track_no);
    }
    let major = data[3];
    let size = ((data[6] as usize & 0x7F) << 21)
        | ((data[7] as usize & 0x7F) << 14)
        | ((data[8] as usize & 0x7F) << 7)
        | (data[9] as usize & 0x7F);
    let end = (10 + size).min(data.len());
    let mut pos = 10;
    // Skip extended header (v2.3 flag 0x40 / v2.4 flag 0x40).
    if data[5] & 0x40 != 0 && pos + 4 <= end {
        let ext = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos += 4 + ext;
    }
    while pos + 10 <= end {
        let (id, frame_size, header_len): (String, usize, usize) = if major == 2 {
            if pos + 6 > end {
                break;
            }
            let id = String::from_utf8_lossy(&data[pos..pos + 3]).into_owned();
            let sz = ((data[pos + 3] as usize) << 16) | ((data[pos + 4] as usize) << 8) | data[pos + 5] as usize;
            (id, sz, 6)
        } else {
            let id = String::from_utf8_lossy(&data[pos..pos + 4]).into_owned();
            let sz = if major == 4 {
                ((data[pos + 4] as usize & 0x7F) << 21)
                    | ((data[pos + 5] as usize & 0x7F) << 14)
                    | ((data[pos + 6] as usize & 0x7F) << 7)
                    | (data[pos + 7] as usize & 0x7F)
            } else {
                u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize
            };
            (id, sz, 10)
        };
        if id.trim_matches('\0').is_empty() || frame_size == 0 {
            break;
        }
        let body_start = pos + header_len;
        let body_end = (body_start + frame_size).min(end);
        if body_start >= body_end {
            break;
        }
        let body = &data[body_start..body_end];
        match id.as_str() {
            "TIT2" | "TT2" => title = id3_text(body),
            "TPE1" | "TP1" => artist = id3_text(body),
            "TALB" | "TAL" => album = id3_text(body),
            "TRCK" | "TRK" => {
                let t = id3_text(body);
                track_no = t.split('/').next().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
            }
            _ => {}
        }
        pos = body_start + frame_size;
    }
    (title, artist, album, track_no)
}

/// Parse an M3U playlist to entry paths (comments dropped).
pub fn parse_m3u(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

// ============================ library scan ============================

fn scan_dir(dir: &str, depth: u32, tracks: &mut Vec<Track>, playlists: &mut Vec<Playlist>) {
    let Some(names) = crate::fs::boot_disk::list_dir(dir) else {
        return;
    };
    for name in names {
        if tracks.len() >= 2000 {
            return;
        }
        let path = if dir == "/" {
            format!("/{}", name)
        } else {
            format!("{}/{}", dir.trim_end_matches('/'), name)
        };
        let lower = name.to_ascii_lowercase();
        if crate::fs::boot_disk::is_dir(&path) {
            if depth > 0 {
                scan_dir(&path, depth - 1, tracks, playlists);
            }
        } else if lower.ends_with(".mp3") {
            let (mut title, artist, album, track_no) = crate::fs::boot_disk::read_file(&path)
                .map(|d| parse_id3(&d[..d.len().min(256 * 1024)]))
                .unwrap_or_default();
            if title.is_empty() {
                title = String::from(name.trim_end_matches(".mp3").trim_end_matches(".MP3"));
            }
            tracks.push(Track { path, title, artist, album, track_no });
        } else if lower.ends_with(".m3u") || lower.ends_with(".m3u8") {
            if let Some(data) = crate::fs::boot_disk::read_file(&path) {
                let entries = parse_m3u(&String::from_utf8_lossy(&data));
                playlists.push(Playlist {
                    name: String::from(name.rsplit('.').nth(1).unwrap_or(&name)),
                    path,
                    entries,
                });
            }
        }
    }
}

pub fn scan() -> (usize, usize) {
    let mut tracks = Vec::new();
    let mut playlists = Vec::new();
    if crate::fs::boot_disk::is_dir("/MUSIC") {
        scan_dir("/MUSIC", 3, &mut tracks, &mut playlists);
    } else {
        scan_dir("/", 1, &mut tracks, &mut playlists);
    }
    tracks.sort_by(|a, b| {
        a.artist
            .to_ascii_lowercase()
            .cmp(&b.artist.to_ascii_lowercase())
            .then(a.album.to_ascii_lowercase().cmp(&b.album.to_ascii_lowercase()))
            .then(a.track_no.cmp(&b.track_no))
            .then(a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()))
    });
    let counts = (tracks.len(), playlists.len());
    let mut st = STATE.lock();
    st.tracks = tracks;
    st.playlists = playlists;
    st.queue.clear();
    st.queue_pos = 0;
    st.scanned = true;
    println!("[music] library: {} tracks, {} playlists", counts.0, counts.1);
    counts
}

fn ensure_scanned() {
    if !STATE.lock().scanned {
        scan();
    }
}

// ============================ matching ============================

fn normalise(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with(' ') && !out.is_empty() {
            out.push(' ');
        }
    }
    String::from(out.trim())
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len() > 64 || b.len() > 64 {
        return usize::MAX / 2;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = alloc::vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        core::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Match score 0..1000 for a spoken query against a field value.
pub fn match_score(query: &str, value: &str) -> u32 {
    let q = normalise(query);
    let v = normalise(value);
    if q.is_empty() || v.is_empty() {
        return 0;
    }
    if q == v {
        return 1000;
    }
    if v.contains(&q) || q.contains(&v) {
        return 850;
    }
    // Token overlap (transcripts drop/merge words).
    let qt: Vec<&str> = q.split(' ').collect();
    let vt: Vec<&str> = v.split(' ').collect();
    let hits = qt.iter().filter(|t| vt.contains(t)).count();
    let token_score = if qt.is_empty() { 0 } else { hits * 700 / qt.len() };
    let dist = edit_distance(&q, &v);
    let max_len = q.len().max(v.len()).max(1);
    let edit_score = 700usize.saturating_sub(dist * 700 / max_len);
    token_score.max(edit_score) as u32
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceCommand {
    PlayArtist(String),
    PlayAlbum(String),
    PlaySong(String),
    PlaySongBy(String, String),
    PlayPlaylist(String),
    PlayAny(String),
    Next,
    Previous,
    Stop,
    Shuffle(bool),
    Unknown(String),
}

/// Parse a transcript / typed phrase into a music command. Pure.
pub fn parse_voice(text: &str) -> VoiceCommand {
    let t = text.trim().trim_end_matches(['.', '!', '?']).trim();
    let lower = t.to_ascii_lowercase();
    match lower.as_str() {
        "next" | "next track" | "skip" => return VoiceCommand::Next,
        "previous" | "previous track" | "back" => return VoiceCommand::Previous,
        "stop" | "stop music" | "pause" => return VoiceCommand::Stop,
        "shuffle on" | "shuffle" => return VoiceCommand::Shuffle(true),
        "shuffle off" => return VoiceCommand::Shuffle(false),
        _ => {}
    }
    let rest = lower
        .strip_prefix("play ")
        .or_else(|| lower.strip_prefix("put on "))
        .unwrap_or(&lower);
    // Keep original casing for the query by slicing the same length.
    let orig_rest = &t[t.len() - rest.len()..];
    for (prefix, make) in [
        ("artist ", 0u8),
        ("album ", 1),
        ("song ", 2),
        ("track ", 2),
        ("playlist ", 3),
    ] {
        if let Some(q) = rest.strip_prefix(prefix) {
            let orig = &orig_rest[orig_rest.len() - q.len()..];
            return match make {
                0 => VoiceCommand::PlayArtist(String::from(orig.trim())),
                1 => VoiceCommand::PlayAlbum(String::from(orig.trim())),
                2 => VoiceCommand::PlaySong(String::from(orig.trim())),
                _ => VoiceCommand::PlayPlaylist(String::from(orig.trim())),
            };
        }
    }
    if let Some(idx) = rest.rfind(" by ") {
        let song = orig_rest[..idx].trim();
        let artist = orig_rest[idx + 4..].trim();
        if !song.is_empty() && !artist.is_empty() {
            return VoiceCommand::PlaySongBy(String::from(song), String::from(artist));
        }
    }
    if rest.is_empty() {
        return VoiceCommand::Unknown(String::from(text));
    }
    VoiceCommand::PlayAny(String::from(orig_rest.trim()))
}

// ============================ playback ============================

fn play_track(index: usize) -> bool {
    let track = {
        let mut st = STATE.lock();
        let Some(t) = st.tracks.get(index).cloned() else {
            return false;
        };
        st.now_playing = format!("{} — {} ({})", t.artist, t.title, t.album);
        t
    };
    println!("[music] playing {} — {} [{}] {}", track.artist, track.title, track.album, track.path);
    play_mp3_file(&track.path, 0)
}

/// Decode + play an MP3 file from `offset_ms` (podcast resume
/// shares this). Blocking, like `audio mp3`.
pub fn play_mp3_file(path: &str, offset_ms: u32) -> bool {
    let Some(data) = crate::fs::boot_disk::read_file(path) else {
        println!("[music] cannot read {}", path);
        return false;
    };
    match crate::drivers::audio::mp3::decode(&data) {
        Ok((samples, rate, channels)) => {
            let mono: Vec<i16> = if channels >= 2 {
                samples.chunks_exact(2).map(|c| ((c[0] as i32 + c[1] as i32) / 2) as i16).collect()
            } else {
                samples
            };
            let skip = (rate as u64 * offset_ms as u64 / 1000) as usize;
            let slice = if skip < mono.len() { &mono[skip..] } else { &[][..] };
            println!(
                "[music] decoded {} frames at {} Hz (offset {} ms)",
                mono.len(), rate, offset_ms
            );
            match crate::drivers::audio::play_pcm(slice, rate) {
                Ok(used) => {
                    println!("[music] played via {}", used);
                    true
                }
                Err(e) => {
                    println!("[music] PLAY FAILED: {}", e);
                    false
                }
            }
        }
        Err(e) => {
            println!("[music] DECODE FAILED {}: {}", path, e);
            false
        }
    }
}

fn queue_and_play(indices: Vec<usize>, what: &str) {
    if indices.is_empty() {
        println!("[music] no match for {}", what);
        return;
    }
    let shuffle = STATE.lock().shuffle;
    let mut indices = indices;
    if shuffle && indices.len() > 1 {
        // Fisher-Yates with the kernel RNG.
        for i in (1..indices.len()).rev() {
            let j = (crate::crypto::rng::random_u64() % (i as u64 + 1)) as usize;
            indices.swap(i, j);
        }
    }
    println!("[music] queued {} track(s): {}", indices.len(), what);
    {
        let mut st = STATE.lock();
        st.queue = indices.clone();
        st.queue_pos = 0;
    }
    // Play through the queue (blocking per track). `music stop`
    // cannot interrupt a playing track — stated honestly; the
    // queue is checked between tracks via queue_pos reset.
    for (pos, idx) in indices.iter().enumerate() {
        {
            let mut st = STATE.lock();
            if st.queue.is_empty() {
                println!("[music] queue stopped");
                return;
            }
            st.queue_pos = pos;
        }
        play_track(*idx);
    }
    println!("[music] queue finished");
}

fn best_field_matches(query: &str, field: fn(&Track) -> &str) -> Vec<usize> {
    let st = STATE.lock();
    let mut scored: Vec<(u32, usize)> = st
        .tracks
        .iter()
        .enumerate()
        .map(|(i, t)| (match_score(query, field(t)), i))
        .filter(|(s, _)| *s >= 450)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    // For artist/album: every track of the best-scoring value.
    if let Some((top, first)) = scored.first().copied() {
        let best_value = normalise(field(&st.tracks[first]));
        let _ = top;
        return st
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| normalise(field(t)) == best_value)
            .map(|(i, _)| i)
            .collect();
    }
    Vec::new()
}

pub fn execute(cmd: VoiceCommand) {
    ensure_scanned();
    match cmd {
        VoiceCommand::PlayArtist(q) => {
            let idx = best_field_matches(&q, |t| &t.artist);
            queue_and_play(idx, &format!("artist {}", q));
        }
        VoiceCommand::PlayAlbum(q) => {
            let idx = best_field_matches(&q, |t| &t.album);
            queue_and_play(idx, &format!("album {}", q));
        }
        VoiceCommand::PlaySong(q) => {
            let idx = {
                let st = STATE.lock();
                st.tracks
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (match_score(&q, &t.title), i))
                    .filter(|(s, _)| *s >= 450)
                    .max_by_key(|(s, _)| *s)
                    .map(|(_, i)| alloc::vec![i])
                    .unwrap_or_default()
            };
            queue_and_play(idx, &format!("song {}", q));
        }
        VoiceCommand::PlaySongBy(song, artist) => {
            let idx = {
                let st = STATE.lock();
                st.tracks
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (match_score(&song, &t.title) + match_score(&artist, &t.artist), i))
                    .filter(|(s, _)| *s >= 900)
                    .max_by_key(|(s, _)| *s)
                    .map(|(_, i)| alloc::vec![i])
                    .unwrap_or_default()
            };
            queue_and_play(idx, &format!("{} by {}", song, artist));
        }
        VoiceCommand::PlayPlaylist(q) => {
            let entries = {
                let st = STATE.lock();
                st.playlists
                    .iter()
                    .map(|p| (match_score(&q, &p.name), p.entries.clone()))
                    .filter(|(s, _)| *s >= 450)
                    .max_by_key(|(s, _)| *s)
                    .map(|(_, e)| e)
                    .unwrap_or_default()
            };
            if entries.is_empty() {
                println!("[music] no playlist matching {}", q);
                return;
            }
            // Resolve entries to library tracks by basename.
            let idx: Vec<usize> = {
                let st = STATE.lock();
                entries
                    .iter()
                    .filter_map(|e| {
                        let base = e.rsplit(['/', '\\']).next().unwrap_or(e);
                        st.tracks.iter().position(|t| {
                            t.path.rsplit('/').next().map(|b| b.eq_ignore_ascii_case(base)).unwrap_or(false)
                        })
                    })
                    .collect()
            };
            queue_and_play(idx, &format!("playlist {}", q));
        }
        VoiceCommand::PlayAny(q) => {
            // Artist first, then album, then song.
            let by_artist = best_field_matches(&q, |t| &t.artist);
            if !by_artist.is_empty() {
                queue_and_play(by_artist, &format!("artist {}", q));
                return;
            }
            let by_album = best_field_matches(&q, |t| &t.album);
            if !by_album.is_empty() {
                queue_and_play(by_album, &format!("album {}", q));
                return;
            }
            execute(VoiceCommand::PlaySong(q));
        }
        VoiceCommand::Next => {
            let next = {
                let st = STATE.lock();
                st.queue.get(st.queue_pos + 1).copied()
            };
            match next {
                Some(idx) => {
                    STATE.lock().queue_pos += 1;
                    play_track(idx);
                }
                None => println!("[music] no next track in queue"),
            }
        }
        VoiceCommand::Previous => {
            let prev = {
                let st = STATE.lock();
                if st.queue_pos > 0 {
                    st.queue.get(st.queue_pos - 1).copied()
                } else {
                    None
                }
            };
            match prev {
                Some(idx) => {
                    STATE.lock().queue_pos -= 1;
                    play_track(idx);
                }
                None => println!("[music] no previous track in queue"),
            }
        }
        VoiceCommand::Stop => {
            let mut st = STATE.lock();
            st.queue.clear();
            st.now_playing.clear();
            println!("[music] stopped (queue cleared; a track already playing finishes — blocking PCM path)");
        }
        VoiceCommand::Shuffle(on) => {
            STATE.lock().shuffle = on;
            println!("[music] shuffle {}", if on { "on" } else { "off" });
        }
        VoiceCommand::Unknown(t) => println!("[music] did not understand: {}", t),
    }
}

pub fn handle_command(rest: &str) {
    let (sub, arg) = match rest.split_once(' ') {
        Some((s, a)) => (s, a.trim()),
        None => (rest, ""),
    };
    match sub {
        "" | "status" => {
            ensure_scanned();
            let st = STATE.lock();
            println!(
                "[music] {} tracks, {} playlists, queue {} (pos {}), shuffle {}, now: {}",
                st.tracks.len(), st.playlists.len(), st.queue.len(), st.queue_pos,
                st.shuffle, st.now_playing
            );
        }
        "scan" => {
            scan();
        }
        "list" => {
            ensure_scanned();
            let st = STATE.lock();
            for t in st.tracks.iter().take(100) {
                println!("[music] {} — {} [{}] {}", t.artist, t.title, t.album, t.path);
            }
            for p in st.playlists.iter() {
                println!("[music] playlist {} ({} entries) {}", p.name, p.entries.len(), p.path);
            }
        }
        "play" => execute(parse_voice(&format!("play {}", arg))),
        "next" => execute(VoiceCommand::Next),
        "stop" => execute(VoiceCommand::Stop),
        "shuffle" => execute(VoiceCommand::Shuffle(arg != "off")),
        "queue" => {
            let st = STATE.lock();
            for (pos, idx) in st.queue.iter().enumerate() {
                if let Some(t) = st.tracks.get(*idx) {
                    println!("[music] queue {} {} — {}{}", pos, t.artist, t.title, if pos == st.queue_pos { " (current)" } else { "" });
                }
            }
        }
        "voice" => {
            // music voice <whisper.gguf> <wav|record[:ms]>
            let mut parts = arg.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some(model), Some(source)) => {
                    match crate::ai::whisper::transcribe_source(model, source) {
                        Some(text) if !text.trim().is_empty() => {
                            println!("[music] heard: {}", text.trim());
                            execute(parse_voice(text.trim()));
                        }
                        _ => println!("[music] no transcript (silence or model missing)"),
                    }
                }
                _ => println!("Usage: music voice <whisper.gguf> <wav|record[:ms]>"),
            }
        }
        _ => {
            // Bare words are a voice-style command: `music play ...`
            // is canonical, but `music artist X` etc. also work.
            execute(parse_voice(rest));
        }
    }
}
