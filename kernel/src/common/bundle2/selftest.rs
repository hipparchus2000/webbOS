//! `bundle2test`: in-guest verification for bundle 2.
//!
//! Pure decision cores and parsers are exercised with fixtures;
//! network protocols additionally get host-side QEMU tests
//! (tests/bundle2.py) because a guest cannot prove its own wire
//! format is what a phone/Windows/WireGuard client expects.
//! This test does not rewrite user configuration.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{drive, facepin, hex_encode, music, notify, podcast, smb, touch, vnc, wallpaper, wireguard};
use crate::crypto::{blake2s, sha256, x25519};
use crate::println;

struct Tally {
    pass: u32,
    fail: u32,
}
impl Tally {
    fn check(&mut self, name: &str, ok: bool) {
        if ok {
            self.pass += 1;
            println!("[bundle2test] PASS {}", name);
        } else {
            self.fail += 1;
            println!("[bundle2test] FAIL {}", name);
        }
    }
}

pub fn run() {
    let mut t = Tally { pass: 0, fail: 0 };

    // BLAKE2s RFC 7693 / hashlib vectors.
    t.check(
        "blake2s empty vector",
        hex_encode(&blake2s::hash(b""))
            == "69217a3079908094e11121d042354a7c1f55b6482ca1a51e1b250dfd1ed0eef9",
    );
    t.check(
        "blake2s abc vector",
        hex_encode(&blake2s::hash(b"abc"))
            == "508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982",
    );

    // Notifications: HMAC accept, replay and bad-HMAC reject.
    {
        let token = [7u8; 16];
        let msg = "NOTIFY\n42\nMail\nHello\nWorld";
        let good = hex_encode(&sha256::hmac(&token, msg.as_bytes()));
        t.check(
            "notify hmac accepts",
            notify::verify_inbound(&token, 41, 42, &good, "Mail", "Hello", "World").is_ok(),
        );
        t.check(
            "notify replay rejected",
            notify::verify_inbound(&token, 42, 42, &good, "Mail", "Hello", "World").is_err(),
        );
        t.check(
            "notify bad hmac rejected",
            notify::verify_inbound(&token, 41, 42, &"00".repeat(32), "Mail", "Hello", "World")
                .is_err(),
        );
    }

    // Wallpaper presets + cover scaling.
    {
        let a = wallpaper::preset_pixel("dusk", 0.1, 0.1);
        let b = wallpaper::preset_pixel("ocean", 0.1, 0.1);
        let c = wallpaper::preset_pixel("dusk", 0.9, 0.9);
        t.check("wallpaper presets differ", a != b && a != c && a >> 24 == 0xFF);
        let src = alloc::vec![0xFF000000, 0xFFFFFFFF, 0xFFFFFFFF, 0xFF000000];
        let scaled = wallpaper::scale_cover(&src, 2, 2, 4, 4);
        t.check(
            "wallpaper scale_cover size/corners",
            scaled.len() == 16 && scaled[0] == 0xFF000000 && scaled[15] == 0xFF000000,
        );
        t.check(
            "wallpaper coastal/glass presets differ",
            wallpaper::preset_pixel("coastal", 0.1, 0.1)
                != wallpaper::preset_pixel("glass", 0.1, 0.1),
        );
        t.check(
            "icon theme cycle coastal->darkglass->warmpaper",
            wallpaper::IconTheme::Coastal.next() == wallpaper::IconTheme::DarkGlass
                && wallpaper::IconTheme::DarkGlass.next()
                    == wallpaper::IconTheme::WarmPaper
                && wallpaper::IconTheme::WarmPaper.next()
                    == wallpaper::IconTheme::Coastal,
        );
    }

    // Write policy: HTML apps + normal users cannot write
    // system files; system services can; user files stay open.
    {
        use crate::fs::boot_disk::{is_system_path, write_allowed_for, WriteCaller};
        let sys = ["/users.txt", "/EFI/BOOT/BOOTX64.EFI", "/system/apps/write.htm",
                   "/APPS/ADDED/REG.TXT", "/settings.cfg", "/BUNDLE2.TXT",
                   "/home/../users.txt", "\\system\\x", "/QWEN.GGUF",
                   "/linux/etc/passwd", "/STORE/CATALOG.TXT"];
        t.check("policy system paths recognised",
                sys.iter().all(|p| is_system_path(p)));
        t.check("policy user paths open",
                !is_system_path("/home/user/notes.txt")
                    && !is_system_path("/paint.png")
                    && !is_system_path("/data/users.txt")
                    && !is_system_path("/linux/home/jeff/file.txt"));
        t.check("policy normal user blocked from system",
                sys.iter().all(|p| !write_allowed_for(WriteCaller::User, p))
                    && write_allowed_for(WriteCaller::User, "/home/user/a.txt"));
        t.check("policy html app only web storage",
                write_allowed_for(WriteCaller::App, "/WEBSTOR.TXT")
                    && !write_allowed_for(WriteCaller::App, "/users.txt")
                    && !write_allowed_for(WriteCaller::App, "/home/user/a.txt")
                    && !write_allowed_for(WriteCaller::App, "/system/apps/x.htm"));
        t.check("policy system service allowed",
                sys.iter().all(|p| write_allowed_for(WriteCaller::System, p)));
        // Live enforcement at the choke point (no file is created
        // for the blocked writes; the user write is cleaned up).
        let blocked_sys = {
            let _u = crate::fs::boot_disk::as_caller(WriteCaller::User);
            !crate::fs::boot_disk::delete_file("/users.txt")
        };
        let blocked_app = {
            let _a = crate::fs::boot_disk::as_caller(WriteCaller::App);
            !crate::fs::boot_disk::write_file("/home/user/app.txt", b"x")
        };
        t.check("policy live block user+app", blocked_sys && blocked_app);
    }

    // Face+PIN: both required, liveness, wrong face/challenge.
    {
        let enrolled: Vec<f32> = (0..1024)
            .map(|i| if (i / 32 + i % 32) % 3 == 0 { 0.04 } else { -0.02 })
            .collect();
        let frame = |shift: f32, cx: f32| facepin::FrameFeatures {
            template: enrolled
                .iter()
                .enumerate()
                .map(|(i, v)| v + if i % 2 == 0 { shift } else { -shift })
                .collect(),
            centroid_x: cx,
            centroid_y: 0.5,
            mean_luma: 100.0,
        };
        let moving = alloc::vec![frame(0.0, 0.56), frame(0.002, 0.50), frame(0.004, 0.44)];
        let still = alloc::vec![frame(0.0, 0.5), frame(0.0, 0.5), frame(0.0, 0.5)];
        t.check(
            "facepin correct PIN + live face unlocks",
            facepin::decide(true, Some(&enrolled), &moving, facepin::Challenge::MoveLeft)
                == facepin::Decision::Unlock,
        );
        t.check(
            "facepin face without PIN denied",
            facepin::decide(false, Some(&enrolled), &moving, facepin::Challenge::MoveLeft)
                != facepin::Decision::Unlock,
        );
        t.check(
            "facepin PIN + static photo denied",
            facepin::decide(true, Some(&enrolled), &still, facepin::Challenge::MoveLeft)
                != facepin::Decision::Unlock,
        );
        t.check(
            "facepin wrong challenge direction denied",
            facepin::decide(true, Some(&enrolled), &moving, facepin::Challenge::MoveRight)
                != facepin::Decision::Unlock,
        );
        let other: Vec<f32> = (0..1024)
            .map(|i| if i % 5 == 0 { -0.05 } else { 0.0125 })
            .collect();
        let other_frames: Vec<_> = moving
            .iter()
            .map(|f| facepin::FrameFeatures {
                template: other.clone(),
                centroid_x: f.centroid_x,
                centroid_y: 0.5,
                mean_luma: 100.0,
            })
            .collect();
        // Give the other face inter-frame change too, so denial is
        // the match leg rather than liveness.
        let mut other_frames = other_frames;
        for (n, f) in other_frames.iter_mut().enumerate() {
            for (i, v) in f.template.iter_mut().enumerate() {
                *v += if i % 2 == 0 { n as f32 * 0.002 } else { -(n as f32 * 0.002) };
            }
        }
        t.check(
            "facepin different face denied",
            facepin::decide(true, Some(&enrolled), &other_frames, facepin::Challenge::MoveLeft)
                != facepin::Decision::Unlock,
        );
    }

    // Music: ID3, M3U, voice grammar, fuzzy match.
    {
        fn frame(id: &str, text: &str) -> Vec<u8> {
            let mut body = alloc::vec![3u8];
            body.extend_from_slice(text.as_bytes());
            let mut out = Vec::new();
            out.extend_from_slice(id.as_bytes());
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&body);
            out
        }
        let mut frames = Vec::new();
        frames.extend(frame("TIT2", "Blue Sky"));
        frames.extend(frame("TPE1", "The Testers"));
        frames.extend(frame("TALB", "Fixtures"));
        frames.extend(frame("TRCK", "3/9"));
        let mut id3 = Vec::new();
        id3.extend_from_slice(b"ID3");
        id3.extend_from_slice(&[3, 0, 0]);
        let size = frames.len();
        id3.extend_from_slice(&[
            ((size >> 21) & 0x7F) as u8,
            ((size >> 14) & 0x7F) as u8,
            ((size >> 7) & 0x7F) as u8,
            (size & 0x7F) as u8,
        ]);
        id3.extend_from_slice(&frames);
        let (title, artist, album, track) = music::parse_id3(&id3);
        t.check(
            "music ID3v2.3 parse",
            title == "Blue Sky" && artist == "The Testers" && album == "Fixtures" && track == 3,
        );
        t.check(
            "music M3U parse",
            music::parse_m3u("#EXTM3U\n/MUSIC/A.MP3\n\n/MUSIC/B.MP3\n").len() == 2,
        );
        t.check(
            "music voice artist/album/song/playlist",
            music::parse_voice("play artist The Testers")
                == music::VoiceCommand::PlayArtist(String::from("The Testers"))
                && music::parse_voice("play album Fixtures")
                    == music::VoiceCommand::PlayAlbum(String::from("Fixtures"))
                && music::parse_voice("play song Blue Sky")
                    == music::VoiceCommand::PlaySong(String::from("Blue Sky"))
                && music::parse_voice("play playlist Favourites")
                    == music::VoiceCommand::PlayPlaylist(String::from("Favourites")),
        );
        t.check(
            "music voice song-by and transport",
            music::parse_voice("play Blue Sky by The Testers")
                == music::VoiceCommand::PlaySongBy(
                    String::from("Blue Sky"),
                    String::from("The Testers")
                )
                && music::parse_voice("next") == music::VoiceCommand::Next
                && music::parse_voice("shuffle on") == music::VoiceCommand::Shuffle(true),
        );
        t.check(
            "music fuzzy match",
            music::match_score("the testers", "The Testers") == 1000
                && music::match_score("blue sky", "Blue Sky (live)") >= 800,
        );
    }

    // Podcasts: RSS, Atom, OPML round-trip.
    {
        let rss = r#"<?xml version="1.0"?><rss><channel><title>Test &amp; Co</title>
<item><title>Episode One</title><guid>ep1</guid><pubDate>Mon, 15 Dec 2026</pubDate>
<itunes:duration>12:34</itunes:duration><enclosure url="http://example.test/ep1.mp3" type="audio/mpeg"/></item>
</channel></rss>"#;
        let feed = podcast::parse_feed(rss);
        t.check(
            "podcast RSS parse",
            feed.title == "Test & Co"
                && feed.episodes.len() == 1
                && feed.episodes[0].url.ends_with("ep1.mp3")
                && feed.episodes[0].duration == "12:34",
        );
        let atom = r#"<feed><title>Atom Show</title><entry><title>A1</title><id>urn:1</id>
<updated>2026-12-15</updated><link rel="alternate" href="http://example.test/"/>
<link rel="enclosure" href="http://example.test/a1.mp3"/></entry></feed>"#;
        let feed = podcast::parse_feed(atom);
        t.check(
            "podcast Atom parse",
            feed.title == "Atom Show"
                && feed.episodes.len() == 1
                && feed.episodes[0].url.ends_with("a1.mp3"),
        );
        let feeds = alloc::vec![podcast::Feed {
            url: String::from("http://example.test/feed.xml?a=1&b=2"),
            title: String::from("Test & Co"),
            episodes: Vec::new(),
        }];
        let opml = podcast::make_opml(&feeds);
        t.check(
            "podcast OPML round-trip",
            podcast::parse_opml(&opml) == alloc::vec![String::from("http://example.test/feed.xml?a=1&b=2")],
        );
    }

    // SMB: confinement + raw negotiate.
    {
        t.check(
            "smb path confinement",
            smb::resolve_path("/SHARE", "docs\\a.txt").as_deref() == Some("/SHARE/docs/a.txt")
                && smb::resolve_path("/SHARE", "..\\secret").is_none()
                && smb::resolve_path("/SHARE", "C:\\secret").is_none(),
        );
        let mut msg = alloc::vec![0u8; 64 + 36 + 4];
        msg[0..4].copy_from_slice(b"\xFESMB");
        msg[4..6].copy_from_slice(&64u16.to_le_bytes());
        msg[12..14].copy_from_slice(&0u16.to_le_bytes()); // NEGOTIATE
        let body = 64;
        msg[body..body + 2].copy_from_slice(&36u16.to_le_bytes());
        msg[body + 2..body + 4].copy_from_slice(&2u16.to_le_bytes()); // dialect count
        msg[body + 36..body + 38].copy_from_slice(&0x0210u16.to_le_bytes());
        msg[body + 38..body + 40].copy_from_slice(&0x0302u16.to_le_bytes());
        let mut conn = smb::test_conn();
        let resp = smb::process_message(&mut conn, &msg);
        t.check(
            "smb negotiate picks 3.0.2",
            resp.len() > 68
                && &resp[0..4] == b"\xFESMB"
                && u32::from_le_bytes(resp[8..12].try_into().unwrap()) == 0
                && u16::from_le_bytes(resp[68..70].try_into().unwrap()) == 0x0302,
        );
    }

    // Drive: default off, encryption round-trip, wrong key, manifest.
    {
        t.check("drive defaults off", !drive::default_enabled());
        let key = drive::derive_key("correct horse", &[9u8; 16]);
        let wrong = drive::derive_key("wrong horse", &[9u8; 16]);
        let blob = drive::encrypt_blob_with_nonce(&key, &[3u8; 24], b"/NOTES.TXT", b"secret notes");
        t.check(
            "drive encrypt/decrypt round-trip",
            drive::decrypt_blob(&key, b"/NOTES.TXT", &blob).as_deref() == Some(b"secret notes".as_slice())
                && !blob.windows(6).any(|w| w == b"secret"),
        );
        t.check(
            "drive wrong passphrase/AAD rejected",
            drive::decrypt_blob(&wrong, b"/NOTES.TXT", &blob).is_none()
                && drive::decrypt_blob(&key, b"/OTHER.TXT", &blob).is_none(),
        );
        let manifest = drive::manifest_json(&[(
            String::from("/NOTES.TXT"),
            hex_encode(&sha256::hash(b"secret notes")),
            12,
            String::from("abc.lenaenc"),
        )]);
        t.check(
            "drive manifest",
            manifest.contains("\"path\":\"/NOTES.TXT\"") && manifest.contains("\"size\":12"),
        );
        t.check(
            "drive resumable Range parse",
            drive::resume_offset(Some("bytes=0-262143")) == Some(262144)
                && drive::resume_offset(Some("bytes=0-0")) == Some(1)
                && drive::resume_offset(None).is_none()
                && drive::resume_offset(Some("garbage")).is_none(),
        );
        t.check(
            "drive download Content-Range parse",
            drive::parse_content_range(Some("bytes 262144-524287/600000"))
                == Some((262144, 524287, 600000))
                && drive::parse_content_range(Some("bytes */600000")).is_none(),
        );
        t.check(
            "drive manifest lookup",
            drive::manifest_lookup(&manifest, "/NOTES.TXT")
                == Some((
                    hex_encode(&sha256::hash(b"secret notes")),
                    String::from("abc.lenaenc"),
                ))
                && drive::manifest_lookup(&manifest, "/OTHER.TXT").is_none(),
        );
        t.check(
            "drive JSON field parse",
            drive::json_string("{\"access_token\":\"a\\/b\",\"expires_in\":3600}", "access_token")
                .as_deref()
                == Some("a/b"),
        );
    }

    // WireGuard replay window, transport AEAD, and a full
    // initiator/responder handshake constructed in this test.
    {
        let mut max = 0;
        let mut window = [0u64; 32];
        let ok = wireguard::replay_check(&mut max, &mut window, 10, false)
            && wireguard::replay_check(&mut max, &mut window, 12, true)
            && wireguard::replay_check(&mut max, &mut window, 11, true)
            && !wireguard::replay_check(&mut max, &mut window, 11, true)
            && !wireguard::replay_check(&mut max, &mut window, 10, true);
        t.check("wireguard replay window", ok);
        let key = [5u8; 32];
        let packet = wireguard::transport_encrypt(&key, 0x1234, 7, b"inner-ip-packet");
        let decoded = wireguard::transport_decrypt(&key, &packet);
        t.check(
            "wireguard transport round-trip",
            matches!(decoded, Some((0x1234, 7, ref p)) if p.starts_with(b"inner-ip-packet")),
        );
        let (_priv, _pub) = x25519::generate_keypair();
        t.check("wireguard x25519 keypair", _pub != [0u8; 32]);

        // Full Noise IKpsk2 handshake: an initiator constructed
        // here (separate code from the responder) must be accepted,
        // its response AEAD must verify, transport keys must match
        // in both directions, and a replayed timestamp must fail.
        // (Host-side UDP replies are blocked by this sandbox, so
        // the QEMU leg checks guest-side handshake/rx/tx counters;
        // this leg checks the cryptography end to end.)
        fn wg_hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
            let mut k = [0u8; 64];
            if key.len() > 64 {
                k[..32].copy_from_slice(&blake2s::hash(key));
            } else {
                k[..key.len()].copy_from_slice(key);
            }
            let mut ipad = [0u8; 64];
            let mut opad = [0u8; 64];
            for i in 0..64 {
                ipad[i] = k[i] ^ 0x36;
                opad[i] = k[i] ^ 0x5C;
            }
            let inner = blake2s::hash_parts(&[&ipad, data]);
            blake2s::hash_parts(&[&opad, &inner])
        }
        fn wg_kdf(key: &[u8], data: &[u8], n: usize) -> Vec<[u8; 32]> {
            let prk = wg_hmac(key, data);
            let mut out = Vec::new();
            let mut prev: Vec<u8> = Vec::new();
            for i in 1..=n {
                let mut input = prev.clone();
                input.push(i as u8);
                let t = wg_hmac(&prk, &input);
                out.push(t);
                prev = t.to_vec();
            }
            out
        }
        fn wg_aead_enc(key: &[u8; 32], plain: &[u8], aad: &[u8]) -> Vec<u8> {
            let mut ct = plain.to_vec();
            let tag = crate::crypto::chacha20::ChaCha20Poly1305::encrypt_in_place(
                key, &[0u8; 12], aad, &mut ct);
            ct.extend_from_slice(&tag);
            ct
        }
        fn wg_aead_dec(key: &[u8; 32], ct_tag: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
            if ct_tag.len() < 16 {
                return None;
            }
            let (ct, tag) = ct_tag.split_at(ct_tag.len() - 16);
            let mut data = ct.to_vec();
            let mut tag_arr = [0u8; 16];
            tag_arr.copy_from_slice(tag);
            if crate::crypto::chacha20::ChaCha20Poly1305::decrypt_in_place(
                key, &[0u8; 12], aad, &mut data, &tag_arr)
            {
                Some(data)
            } else {
                None
            }
        }
        let (server_priv, server_pub) = x25519::generate_keypair();
        let (client_priv, client_pub) = x25519::generate_keypair();
        let make_initiation = |timestamp: [u8; 12]| -> (Vec<u8>, [u8; 32], [u8; 32], [u8; 32]) {
            let (eph_priv, eph_pub) = x25519::generate_keypair();
            let mut chaining = blake2s::hash(b"Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s");
            let mut hash = blake2s::hash_parts(&[&chaining, b"WireGuard v1 zx2c4 Jason@zx2c4.com"]);
            hash = blake2s::hash_parts(&[&hash, &server_pub]);
            chaining = wg_kdf(&chaining, &eph_pub, 1)[0];
            hash = blake2s::hash_parts(&[&hash, &eph_pub]);
            let keys = wg_kdf(&chaining, &x25519::shared_secret(&eph_priv, &server_pub), 2);
            chaining = keys[0];
            let enc_static = wg_aead_enc(&keys[1], &client_pub, &hash);
            hash = blake2s::hash_parts(&[&hash, &enc_static]);
            let keys = wg_kdf(&chaining, &x25519::shared_secret(&client_priv, &server_pub), 2);
            chaining = keys[0];
            let enc_ts = wg_aead_enc(&keys[1], &timestamp, &hash);
            hash = blake2s::hash_parts(&[&hash, &enc_ts]);
            let mut msg = Vec::new();
            msg.extend_from_slice(&1u32.to_le_bytes());
            msg.extend_from_slice(&0x11223344u32.to_le_bytes());
            msg.extend_from_slice(&eph_pub);
            msg.extend_from_slice(&enc_static);
            msg.extend_from_slice(&enc_ts);
            let mac_key = blake2s::hash_parts(&[b"mac1----", &server_pub]);
            msg.extend_from_slice(&wg_hmac(&mac_key, &msg)[..16]);
            msg.extend_from_slice(&[0u8; 16]);
            (msg, chaining, hash, eph_priv)
        };
        let mut ts = [0u8; 12];
        ts[0] = 0x40;
        ts[7] = 1;
        let (initiation, chaining, hash, eph_priv) = make_initiation(ts);
        let mut last_ts = [0u8; 12];
        let responded = wireguard::handshake_respond(
            &server_priv, &server_pub, &client_pub, &[0u8; 32], &mut last_ts, &initiation);
        let mut handshake_ok = false;
        let mut transport_ok = false;
        if let Some((resp, session)) = responded {
            // Initiator side: verify mac1 + encrypted empty, derive keys.
            let mac_key = blake2s::hash_parts(&[b"mac1----", &client_pub]);
            let mac_ok = resp.len() == 92
                && wg_hmac(&mac_key, &resp[..60])[..16] == resp[60..76];
            let peer_eph: [u8; 32] = resp[12..44].try_into().unwrap();
            let mut chaining = wg_kdf(&chaining, &peer_eph, 1)[0];
            let mut hash = blake2s::hash_parts(&[&hash, &peer_eph]);
            chaining = wg_kdf(&chaining, &x25519::shared_secret(&eph_priv, &peer_eph), 1)[0];
            chaining = wg_kdf(&chaining, &x25519::shared_secret(&client_priv, &peer_eph), 1)[0];
            let keys = wg_kdf(&chaining, &[0u8; 32], 3);
            chaining = keys[0];
            hash = blake2s::hash_parts(&[&hash, &keys[1]]);
            let empty_ok = wg_aead_dec(&keys[2], &resp[44..60], &hash)
                .map(|v| v.is_empty())
                .unwrap_or(false);
            handshake_ok = mac_ok && empty_ok && session.peer_index == 0x11223344;
            let transport = wg_kdf(&chaining, &[], 2);
            // Client -> server with transport[0] == session.recv_key;
            // server -> client with session.send_key == transport[1].
            let c2s = wireguard::transport_encrypt(&transport[0], session.local_index, 0, b"ping-inner");
            let s2c = wireguard::transport_encrypt(&session.send_key, 0x11223344, 0, b"pong-inner");
            transport_ok = transport[0] == session.recv_key
                && transport[1] == session.send_key
                && matches!(wireguard::transport_decrypt(&session.recv_key, &c2s),
                    Some((_, 0, ref p)) if p.starts_with(b"ping-inner"))
                && matches!(wireguard::transport_decrypt(&transport[1], &s2c),
                    Some((_, 0, ref p)) if p.starts_with(b"pong-inner"));
        }
        t.check("wireguard handshake initiator/responder", handshake_ok);
        t.check("wireguard transport keys both directions", transport_ok);
        let (replay, _, _, _) = make_initiation(ts);
        t.check(
            "wireguard timestamp replay rejected",
            wireguard::handshake_respond(
                &server_priv, &server_pub, &client_pub, &[0u8; 32], &mut last_ts, &replay)
                .is_none(),
        );
    }

    // Touch descriptor/report/calibration/gestures/OSK.
    {
        // Digitizer, report ID 1: tip(1)+pad(7), X/Y 16-bit 0..4095.
        let desc: &[u8] = &[
            0x05, 0x0D, 0x09, 0x04, 0xA1, 0x01, // digitizer touch screen, collection
            0x85, 0x01, // report ID 1
            0x09, 0x42, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x01, 0x81, 0x02, // tip
            0x75, 0x07, 0x95, 0x01, 0x81, 0x03, // padding
            0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xFF, 0x0F, 0x75, 0x10,
            0x95, 0x02, 0x81, 0x02, // X,Y
            0xC0,
        ];
        let layout = touch::parse_report_descriptor(desc);
        t.check("touch HID descriptor parse", layout.is_some());
        if let Some(layout) = layout {
            let report = [1u8, 1, 0x00, 0x08, 0x00, 0x04]; // tip, x=2048, y=1024
            t.check(
                "touch HID report decode",
                touch::decode_report(&layout, &report) == Some((true, 2048, 1024))
                    && touch::decode_report(&layout, &[2, 1, 0, 0, 0, 0]).is_none(),
            );
            t.check(
                "touch logical maxima",
                layout.x.logical_max == 4095 && layout.y.logical_max == 4095,
            );
        }
        let cal = touch::Calibration {
            swap_xy: false,
            invert_x: true,
            invert_y: false,
            margin_x: 0.0,
            margin_y: 0.0,
        };
        t.check(
            "touch calibration map",
            touch::map_point(&cal, 0, 4095, 4095, 4095, 1280, 800) == (1279, 799),
        );
        let mut g = touch::GestureTracker::new();
        let tap = g.feed(true, 100, 100, 0) == touch::Gesture::Down(100, 100)
            && g.feed(false, 100, 100, 120) == touch::Gesture::Tap(100, 100);
        let mut g = touch::GestureTracker::new();
        let _ = g.feed(true, 100, 100, 0);
        let long = g.feed(true, 101, 100, 650) == touch::Gesture::LongPress(100, 100);
        let mut g = touch::GestureTracker::new();
        let _ = g.feed(true, 100, 100, 0);
        let swipe = matches!(g.feed(true, 100, 170, 100), touch::Gesture::Swipe(_, _, 70));
        t.check("touch tap/long-press/swipe gestures", tap && long && swipe);
        let (ox, oy, ow, oh) = touch::osk_rect(1280, 800);
        t.check(
            "osk hit-test",
            touch::osk_hit(1280, 800, ox + ow / 20, oy + oh / 10, false, false)
                == Some(touch::OskKey::Char('1'))
                && touch::osk_hit(1280, 800, ox + ow / 2, oy + oh - 5, false, false)
                    == Some(touch::OskKey::Space)
                && touch::osk_hit(1280, 800, 1, 1, false, false).is_none(),
        );
    }

    // VNC: DES against the FIPS 46-3 worked example, the RFB
    // password->key bit-reversal, keysym translation, pixel
    // conversion and tile change detection. The wire protocol
    // itself is proven host-side in tests/vnc_qemu.py.
    {
        let cipher = vnc::des_encrypt_block(
            &[0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF],
            b"Now is t",
        );
        t.check(
            "vnc DES FIPS vector",
            hex_encode(&cipher) == "3fa40e8a984d4815",
        );
        // 'p' = 0x70, bit-reversed = 0x0E; padding bytes are 0.
        let key = vnc::vnc_key(b"pw");
        t.check(
            "vnc password key derivation",
            key[0] == 0x70u8.reverse_bits() && key[1] == 0x77u8.reverse_bits() && key[2] == 0,
        );
        let a = vnc::keysym_to_event(b'a' as u32, true, 0).unwrap();
        let ctrl_c = vnc::keysym_to_event(b'c' as u32, true, crate::drivers::input::MOD_CTRL)
            .unwrap();
        let up = vnc::keysym_to_event(0xFF52, true, 0).unwrap();
        let pound = vnc::keysym_to_event(0xA3, true, 0).unwrap();
        t.check(
            "vnc keysym mapping",
            a.ascii == b'a'
                && ctrl_c.ascii == 3
                && up.ascii == crate::drivers::input::KEY_UP
                && pound.unicode == 0xA3
                && vnc::keysym_to_event(0xFE50, true, 0).is_none(), // dead grave dropped
        );
        // 0xAARRGGBB red -> server format bytes B,G,R,X and
        // 16bpp RGB565 big-endian 0xF800.
        let mut out = Vec::new();
        vnc::convert_pixels(&[0xFFFF0000], &vnc::server_format(), &mut out);
        let fmt565 = vnc::PixelFormat {
            bpp: 16,
            depth: 16,
            big_endian: true,
            true_colour: true,
            red_max: 31,
            green_max: 63,
            blue_max: 31,
            red_shift: 11,
            green_shift: 5,
            blue_shift: 0,
        };
        let mut out565 = Vec::new();
        vnc::convert_pixels(&[0xFFFF0000], &fmt565, &mut out565);
        t.check(
            "vnc pixel conversion",
            out == alloc::vec![0, 0, 255, 255] && out565 == alloc::vec![0xF8, 0x00],
        );

        // ECDSA P-256 sign -> verify roundtrip and deterministic
        // self-signed certificate (VeNCrypt TLS identity).
        {
            let (priv_key, qx, qy) = crate::crypto::ecdsa::generate_keypair_p256();
            let digest = crate::crypto::sha256::hash(b"lenaos vnc selftest");
            let (r, s_) = crate::crypto::ecdsa::sign_p256(&priv_key, &digest).unwrap();
            t.check(
                "ecdsa p256 sign/verify",
                crate::crypto::ecdsa::verify(
                    crate::crypto::ecdsa::Curve::P256, &qx, &qy, &digest, &r, &s_,
                ),
            );
            let id1 = crate::tls::server::identity_from_private_key(&priv_key).unwrap();
            let id2 = crate::tls::server::identity_from_private_key(&priv_key).unwrap();
            t.check(
                "vnc tls cert deterministic",
                id1.cert_der == id2.cert_der
                    && crate::tls::server::fingerprint(&id1.cert_der).len() == 95,
            );
        }
        let prev = alloc::vec![0u32; 128 * 64];
        let mut cur = prev.clone();
        cur[0] = 1; // change in first tile only
        let tiles = vnc::changed_tiles(&prev, &cur, 128, 64, (0, 0, 128, 64));
        t.check(
            "vnc tile change detection",
            tiles.len() == 1 && tiles[0] == (0, 0, 64, 64),
        );
    }

    println!(
        "[bundle2test] {} passed, {} failed{}",
        t.pass,
        t.fail,
        if t.fail == 0 { "" } else { " — see FAIL lines above" }
    );
    let _ = format!("");
}
