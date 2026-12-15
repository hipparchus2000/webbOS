//! Podcast player: RSS/Atom subscriptions, episode download,
//! playback with resume position, OPML import/export.
//!
//! Subscriptions persist in /PODCAST.TXT (one feed URL per line);
//! downloaded episodes land in /PODCAST/; resume positions in
//! /PODCAST.TXT as `pos=<guid-hash>:<seconds>` lines. Feeds are
//! fetched with the existing HTTP/HTTPS client; parsing is a
//! bounded, tolerant XML scan (no DOM): channel title, item
//! title/guid/pubDate/enclosure. Playback shares the music MP3
//! path, starting at the saved offset.
//!
//! Limits: MP3 enclosures only (the kernel decoder); no chapter
//! marks, no variable speed, downloads are whole-file (cap 64 MiB).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::music::play_mp3_file;
use crate::println;

pub const CONFIG: &str = "/PODCAST.TXT";
const MAX_FEED_BYTES: usize = 4 * 1024 * 1024;
const MAX_EPISODE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Episode {
    pub title: String,
    pub guid: String,
    pub url: String,
    pub published: String,
    pub duration: String,
}

#[derive(Clone, Debug)]
pub struct Feed {
    pub url: String,
    pub title: String,
    pub episodes: Vec<Episode>,
}

struct State {
    feeds: Vec<Feed>,
    positions: Vec<(String, u32)>, // guid-hash -> seconds
    loaded: bool,
}

static STATE: Mutex<State> = Mutex::new(State { feeds: Vec::new(), positions: Vec::new(), loaded: false });

fn guid_key(guid: &str) -> String {
    super::hex_encode(&crate::crypto::sha256::hash(guid.as_bytes())[..8])
}

fn load_config() {
    let mut st = STATE.lock();
    if st.loaded {
        return;
    }
    st.loaded = true;
    if let Some(data) = crate::fs::boot_disk::read_file(CONFIG) {
        for line in String::from_utf8_lossy(&data).lines() {
            let line = line.trim();
            if let Some(pos) = line.strip_prefix("pos=") {
                if let Some((k, v)) = pos.split_once(':') {
                    if let Ok(secs) = v.parse() {
                        st.positions.push((String::from(k), secs));
                    }
                }
            } else if line.starts_with("http://") || line.starts_with("https://") {
                st.feeds.push(Feed { url: String::from(line), title: String::new(), episodes: Vec::new() });
            }
        }
    }
}

fn save_config() {
    let st = STATE.lock();
    let mut text = String::new();
    for f in &st.feeds {
        text.push_str(&f.url);
        text.push('\n');
    }
    for (k, secs) in &st.positions {
        text.push_str(&format!("pos={}:{}\n", k, secs));
    }
    drop(st);
    if !crate::fs::boot_disk::write_file(CONFIG, text.as_bytes()) {
        println!("[podcast] WARNING: could not write {}", CONFIG);
    }
}

// ============================ feed parsing ============================

fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        let tail = &rest[idx..];
        let Some(semi) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let entity = &tail[1..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                if let Some(c) = u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
            _ if entity.starts_with('#') => {
                if let Some(c) = entity[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn strip_cdata(s: &str) -> &str {
    let t = s.trim();
    t.strip_prefix("<![CDATA[").and_then(|v| v.strip_suffix("]]>")).unwrap_or(t)
}

/// Text of the first `<tag>...</tag>` in `xml` (namespace prefix
/// on the tag in the document is tolerated by also trying the
/// bare local name search the caller passes).
fn tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{}", tag);
    let mut search = xml;
    loop {
        let start = search.find(&open)?;
        let after = &search[start + open.len()..];
        // Next char must end the tag name (>, space, /).
        match after.chars().next() {
            Some('>') | Some(' ') | Some('\t') | Some('\n') | Some('/') => {}
            _ => {
                search = after;
                continue;
            }
        }
        let gt = after.find('>')?;
        if after[..gt].ends_with('/') {
            return Some(String::new());
        }
        let content = &after[gt + 1..];
        let close = format!("</{}>", tag);
        let end = content.find(&close)?;
        return Some(xml_unescape(strip_cdata(&content[..end])));
    }
}

fn attr_value(tag_xml: &str, attr: &str) -> Option<String> {
    // attr="..." or attr='...'
    let needle = format!("{}=", attr);
    let start = tag_xml.find(&needle)? + needle.len();
    let rest = &tag_xml[start..];
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let end = rest[1..].find(quote)?;
    Some(xml_unescape(&rest[1..1 + end]))
}

/// Parse an RSS 2.0 / Atom feed. Pure; selftest-fed.
pub fn parse_feed(xml: &str) -> Feed {
    let mut feed = Feed { url: String::new(), title: String::new(), episodes: Vec::new() };
    // Channel/feed title is the first <title> before the first item.
    let first_item = xml.find("<item").unwrap_or(xml.len()).min(xml.find("<entry").unwrap_or(xml.len()));
    feed.title = tag_text(&xml[..first_item], "title").unwrap_or_default();
    for chunk in xml.split("<item").skip(1) {
        let item = chunk.split("</item>").next().unwrap_or(chunk);
        let mut ep = Episode {
            title: tag_text(item, "title").unwrap_or_default(),
            guid: tag_text(item, "guid").unwrap_or_default(),
            published: tag_text(item, "pubDate").unwrap_or_default(),
            duration: tag_text(item, "itunes:duration").unwrap_or_default(),
            url: String::new(),
        };
        if let Some(enc_start) = item.find("<enclosure") {
            let enc = &item[enc_start..];
            let enc_end = enc.find('>').unwrap_or(enc.len());
            ep.url = attr_value(&enc[..enc_end], "url").unwrap_or_default();
        }
        if ep.guid.is_empty() {
            ep.guid = ep.url.clone();
        }
        if !ep.url.is_empty() {
            feed.episodes.push(ep);
        }
        if feed.episodes.len() >= 200 {
            break;
        }
    }
    if feed.episodes.is_empty() {
        // Atom entries with <link rel="enclosure" href="..."/>.
        for chunk in xml.split("<entry").skip(1) {
            let entry = chunk.split("</entry>").next().unwrap_or(chunk);
            let mut ep = Episode {
                title: tag_text(entry, "title").unwrap_or_default(),
                guid: tag_text(entry, "id").unwrap_or_default(),
                published: tag_text(entry, "updated").unwrap_or_default(),
                duration: String::new(),
                url: String::new(),
            };
            let mut search = entry;
            while let Some(ls) = search.find("<link") {
                let link = &search[ls..];
                let end = link.find('>').unwrap_or(link.len());
                let tag = &link[..end];
                if attr_value(tag, "rel").as_deref() == Some("enclosure") {
                    ep.url = attr_value(tag, "href").unwrap_or_default();
                    break;
                }
                search = &link[end..];
            }
            if ep.guid.is_empty() {
                ep.guid = ep.url.clone();
            }
            if !ep.url.is_empty() {
                feed.episodes.push(ep);
            }
        }
    }
    feed
}

/// OPML: extract xmlUrl attributes. Pure.
pub fn parse_opml(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut search = xml;
    while let Some(idx) = search.find("xmlUrl") {
        let tail = &search[idx..];
        if let Some(url) = attr_value(tail, "xmlUrl") {
            if url.starts_with("http") && !out.contains(&url) {
                out.push(url);
            }
        }
        search = &tail[6..];
    }
    out
}

pub fn make_opml(feeds: &[Feed]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\"><head><title>LenaOS podcasts</title></head><body>\n",
    );
    for f in feeds {
        let title = f.title.replace('&', "&amp;").replace('"', "&quot;");
        let url = f.url.replace('&', "&amp;").replace('"', "&quot;");
        out.push_str(&format!("<outline text=\"{}\" type=\"rss\" xmlUrl=\"{}\"/>\n", title, url));
    }
    out.push_str("</body></opml>\n");
    out
}

// ============================ operations ============================

fn fetch(url: &str) -> Result<Vec<u8>, String> {
    super::ensure_network();
    let resp = crate::net::http::get(url).map_err(|e| format!("fetch {} failed: {:?}", url, e))?;
    if resp.status != 200 {
        return Err(format!("fetch {} -> HTTP {}", url, resp.status));
    }
    Ok(resp.body)
}

pub fn add_feed(url: &str) -> Result<(), String> {
    load_config();
    {
        let st = STATE.lock();
        if st.feeds.iter().any(|f| f.url == url) {
            return Err(String::from("already subscribed"));
        }
    }
    let data = fetch(url)?;
    if data.len() > MAX_FEED_BYTES {
        return Err(String::from("feed too large"));
    }
    let mut feed = parse_feed(&String::from_utf8_lossy(&data));
    if feed.episodes.is_empty() {
        return Err(String::from("no episodes with enclosures in feed"));
    }
    feed.url = String::from(url);
    println!("[podcast] subscribed: {} ({} episodes)", feed.title, feed.episodes.len());
    STATE.lock().feeds.push(feed);
    save_config();
    Ok(())
}

pub fn refresh() {
    load_config();
    let urls: Vec<String> = STATE.lock().feeds.iter().map(|f| f.url.clone()).collect();
    for url in urls {
        match fetch(&url) {
            Ok(data) if data.len() <= MAX_FEED_BYTES => {
                let parsed = parse_feed(&String::from_utf8_lossy(&data));
                let mut st = STATE.lock();
                if let Some(f) = st.feeds.iter_mut().find(|f| f.url == url) {
                    f.title = parsed.title;
                    f.episodes = parsed.episodes;
                    println!("[podcast] {}: {} episodes", f.title, f.episodes.len());
                }
            }
            Ok(_) => println!("[podcast] {} too large, skipped", url),
            Err(e) => println!("[podcast] refresh failed: {}", e),
        }
    }
}

fn episode_path(ep: &Episode) -> String {
    format!("/PODCAST/{}.MP3", &guid_key(&ep.guid)[..8].to_ascii_uppercase())
}

pub fn download(feed_idx: usize, ep_idx: usize) -> Result<String, String> {
    load_config();
    let ep = {
        let st = STATE.lock();
        st.feeds
            .get(feed_idx)
            .and_then(|f| f.episodes.get(ep_idx))
            .cloned()
            .ok_or("no such episode (podcast refresh first)")?
    };
    let _ = crate::fs::boot_disk::create_dir("/PODCAST");
    let path = episode_path(&ep);
    if crate::fs::boot_disk::is_file(&path) {
        println!("[podcast] already downloaded: {}", path);
        return Ok(path);
    }
    println!("[podcast] downloading {} from {}", ep.title, ep.url);
    let data = fetch(&ep.url)?;
    if data.len() > MAX_EPISODE_BYTES {
        return Err(String::from("episode too large"));
    }
    if crate::drivers::audio::mp3::probe(&data).is_none() {
        return Err(String::from("downloaded file is not MP3 (only MP3 enclosures supported)"));
    }
    if !crate::fs::boot_disk::write_file(&path, &data) {
        return Err(format!("could not write {}", path));
    }
    println!("[podcast] downloaded {} bytes to {}", data.len(), path);
    super::notify::post("Podcast", &ep.title, "Episode downloaded");
    Ok(path)
}

pub fn play(feed_idx: usize, ep_idx: usize) {
    match download(feed_idx, ep_idx) {
        Ok(path) => {
            let (guid, title) = {
                let st = STATE.lock();
                let ep = &st.feeds[feed_idx].episodes[ep_idx];
                (ep.guid.clone(), ep.title.clone())
            };
            let key = guid_key(&guid);
            let resume = STATE
                .lock()
                .positions
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, s)| *s)
                .unwrap_or(0);
            println!("[podcast] playing {} (resume {}s)", title, resume);
            let started = crate::drivers::timer::elapsed_ms();
            play_mp3_file(&path, resume * 1000);
            let played = ((crate::drivers::timer::elapsed_ms() - started) / 1000) as u32;
            // Blocking playback: if it returned, the episode ended
            // (or failed); record the furthest position reached.
            let mut st = STATE.lock();
            if let Some(slot) = st.positions.iter_mut().find(|(k, _)| *k == key) {
                slot.1 = resume + played;
            } else {
                st.positions.push((key, resume + played));
            }
            drop(st);
            save_config();
        }
        Err(e) => println!("[podcast] play FAILED: {}", e),
    }
}

pub fn handle_command(rest: &str) {
    load_config();
    let (sub, arg) = match rest.split_once(' ') {
        Some((s, a)) => (s, a.trim()),
        None => (rest, ""),
    };
    match sub {
        "" | "list" => {
            let st = STATE.lock();
            if st.feeds.is_empty() {
                println!("[podcast] no subscriptions (podcast add <feed-url>)");
            }
            for (i, f) in st.feeds.iter().enumerate() {
                println!("[podcast] {}: {} ({} episodes) {}", i, f.title, f.episodes.len(), f.url);
            }
        }
        "add" => {
            if arg.is_empty() {
                println!("Usage: podcast add <feed-url>");
            } else if let Err(e) = add_feed(arg) {
                println!("[podcast] add FAILED: {}", e);
            }
        }
        "remove" => {
            if let Ok(i) = arg.parse::<usize>() {
                let mut st = STATE.lock();
                if i < st.feeds.len() {
                    let f = st.feeds.remove(i);
                    drop(st);
                    save_config();
                    println!("[podcast] unsubscribed {}", f.url);
                } else {
                    println!("[podcast] no feed {}", i);
                }
            } else {
                println!("Usage: podcast remove <index>");
            }
        }
        "refresh" => refresh(),
        "episodes" => {
            let feed_idx: usize = arg.parse().unwrap_or(0);
            let st = STATE.lock();
            match st.feeds.get(feed_idx) {
                Some(f) => {
                    for (i, ep) in f.episodes.iter().take(50).enumerate() {
                        println!("[podcast] {}.{} {} [{}] {}", feed_idx, i, ep.title, ep.duration, ep.published);
                    }
                    if f.episodes.is_empty() {
                        println!("[podcast] no episodes loaded (podcast refresh)");
                    }
                }
                None => println!("[podcast] no feed {} (podcast list)", feed_idx),
            }
        }
        "download" | "play" => {
            let mut parts = arg.split_whitespace();
            let feed_idx: usize = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let ep_idx: usize = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            if sub == "play" {
                play(feed_idx, ep_idx);
            } else if let Err(e) = download(feed_idx, ep_idx) {
                println!("[podcast] download FAILED: {}", e);
            }
        }
        "opml" => {
            // podcast opml export <path> | import <path>
            let mut parts = arg.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some("export"), Some(path)) => {
                    let xml = make_opml(&STATE.lock().feeds);
                    if crate::fs::boot_disk::write_file(path, xml.as_bytes()) {
                        println!("[podcast] OPML exported to {}", path);
                    } else {
                        println!("[podcast] OPML export FAILED");
                    }
                }
                (Some("import"), Some(path)) => {
                    match crate::fs::boot_disk::read_file(path) {
                        Some(data) => {
                            let urls = parse_opml(&String::from_utf8_lossy(&data));
                            println!("[podcast] OPML: {} feeds", urls.len());
                            for url in urls {
                                if let Err(e) = add_feed(&url) {
                                    println!("[podcast] import {}: {}", url, e);
                                }
                            }
                        }
                        None => println!("[podcast] cannot read {}", path),
                    }
                }
                _ => println!("Usage: podcast opml export|import <path>"),
            }
        }
        _ => println!("Usage: podcast [add <url>|list|remove <i>|refresh|episodes <feed>|download <feed> <ep>|play <feed> <ep>|opml export|import <path>]"),
    }
}
