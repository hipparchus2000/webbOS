//! USB Audio Class (UAC1) playback + capture over DWC2.
//!
//! Stage 75: playback (isochronous OUT) — the Pi's speaker path,
//! verified against QEMU `-device usb-audio` with host-side WAV
//! capture. Stage 76: capture (isochronous IN) — the Pi's
//! microphone path, feeding the same capture/VAD/Whisper chain
//! as HDA capture on x86 (see drivers/audio `capture_utterance_ms`).
//! QEMU's usb-audio may or may not expose a capture interface
//! depending on options; when it does not, capture reports
//! absent honestly and the code path is the mirror of playback.
//!
//! Scope: one device, PCM format from the device's own format
//! descriptor (channels/subframe/bits and the sampling-frequency
//! list are parsed, not assumed; the chosen rate is the listed
//! frequency closest to 48 kHz, set on the endpoint if it
//! advertises sampling-frequency control). Playback and capture
//! may be separate streaming interfaces with separate formats.
//!
//! Pacing: one isochronous transfer per 1 ms frame, paced
//! against the BCM system timer. Isochronous has no handshake,
//! so "played"/"captured" means the DWC2 core moved every
//! packet on schedule; playback verification is host-side (QEMU
//! `wav` audiodev), capture verification is sample count + RMS.

use lazy_static::lazy_static;
use spin::Mutex;

use super::dwc_otg::*;
use super::UsbError;
use crate::println;

#[derive(Debug, Clone, Copy)]
struct UacStream {
    interface_num: u8,
    alt_setting: u8,
    endpoint: u8,
    max_packet_size: u16,
    channels: u8,
    subframe_size: u8,
    bit_resolution: u8,
    sample_rate: u32,
    freq_control: bool,
}

#[derive(Debug, Clone, Copy)]
struct UacDevice {
    addr: u8,
    out: Option<UacStream>,
    capture: Option<UacStream>,
}

lazy_static! {
    static ref UAC: Mutex<Option<UacDevice>> = Mutex::new(None);
}

/// Playback present (Stage 75 meaning of `is_present`).
pub fn is_present() -> bool {
    UAC.lock().map(|d| d.out.is_some()).unwrap_or(false)
}

/// Capture (microphone) present.
pub fn capture_present() -> bool {
    UAC.lock().map(|d| d.capture.is_some()).unwrap_or(false)
}

pub fn print_info() {
    let guard = UAC.lock();
    match guard.as_ref() {
        Some(d) => {
            for (name, stream) in [("playback", d.out), ("capture", d.capture)] {
                match stream {
                    Some(s) => println!(
                        "[usb/uac] {} addr {} iface {} alt {} ep {} mps {} {}ch {}bit {}Hz",
                        name,
                        d.addr,
                        s.interface_num,
                        s.alt_setting,
                        s.endpoint,
                        s.max_packet_size,
                        s.channels,
                        s.bit_resolution,
                        s.sample_rate
                    ),
                    None => println!("[usb/uac] {} absent", name),
                }
            }
        }
        None => println!("[usb/uac] no USB audio device"),
    }
}

/// Parse a configuration descriptor for AudioStreaming
/// interfaces with isochronous OUT (playback) and/or IN
/// (capture) endpoints + formats. Returns (playback, capture);
/// both None when the device is not UAC.
fn parse_uac(config: &[u8]) -> (Option<UacStream>, Option<UacStream>) {
    let mut offset = 0usize;
    let mut iface_num = 0u8;
    let mut alt = 0u8;
    let mut iface_class = 0u8;
    let mut iface_sub = 0u8;
    let mut playback: Option<UacStream> = None;
    let mut capture: Option<UacStream> = None;
    // Format of the streaming interface currently being parsed;
    // reset at each interface descriptor so separate playback /
    // capture interfaces keep their own formats.
    let mut channels = 2u8;
    let mut subframe = 2u8;
    let mut bits = 16u8;
    let mut sample_rate = 48_000u32;

    while offset + 2 <= config.len() {
        let len = config[offset] as usize;
        let dtype = config[offset + 1];
        if len < 2 || offset + len > config.len() {
            break;
        }
        let d = &config[offset..offset + len];
        match dtype {
            0x04 if len >= 9 => {
                iface_num = d[2];
                alt = d[3];
                iface_class = d[5];
                iface_sub = d[6];
                channels = 2;
                subframe = 2;
                bits = 16;
                sample_rate = 48_000;
                if iface_class == 0x01 {
                    println!(
                        "[usb/uac]   iface {} alt {} class={} sub={} proto={}",
                        iface_num, alt, iface_class, iface_sub, d[7]
                    );
                }
            }
            0x24 if len >= 3 && iface_class == 0x01 && iface_sub == 0x02 => {
                if d[2] == 0x02 && len >= 8 {
                    channels = d[4];
                    subframe = d[5];
                    bits = d[6];
                    let freq_type = d[7];
                    println!(
                        "[usb/uac]   format: {}ch subframe={} bits={} freq_type={}",
                        channels, subframe, bits, freq_type
                    );
                    if freq_type == 0 {
                        if len >= 17 {
                            let min = u32::from_le_bytes([d[8], d[9], d[10], 0]);
                            let max = u32::from_le_bytes([d[11], d[12], d[13], 0]);
                            println!("[usb/uac]   freq range {}..={}", min, max);
                            sample_rate = 48_000.clamp(min, max);
                        }
                    } else {
                        let mut best: Option<u32> = None;
                        for i in 0..freq_type as usize {
                            let o = 8 + i * 3;
                            if o + 3 <= len {
                                let f = u32::from_le_bytes([d[o], d[o + 1], d[o + 2], 0]);
                                println!("[usb/uac]   freq option {}", f);
                                let better = match best {
                                    None => true,
                                    Some(b) => {
                                        (f as i64 - 48_000).abs() < (b as i64 - 48_000).abs()
                                    }
                                };
                                if better {
                                    best = Some(f);
                                }
                            }
                        }
                        if let Some(f) = best {
                            sample_rate = f;
                        }
                    }
                }
            }
            0x05 if len >= 7 => {
                let ep_addr = d[2];
                let attrs = d[3];
                let mps = u16::from_le_bytes([d[4], d[5]]) & 0x07FF;
                let is_in = ep_addr & 0x80 != 0;
                let is_isoch = attrs & 0x03 == 0x01;
                if iface_class == 0x01 && iface_sub == 0x02 && alt != 0 && is_isoch && mps > 0 {
                    println!(
                        "[usb/uac]   isoch {} ep {} mps {} interval {} (iface {} alt {})",
                        if is_in { "IN" } else { "OUT" },
                        ep_addr & 0x0F,
                        mps,
                        d[6],
                        iface_num,
                        alt
                    );
                    let stream = UacStream {
                        interface_num: iface_num,
                        alt_setting: alt,
                        endpoint: ep_addr & 0x0F,
                        max_packet_size: mps,
                        channels,
                        subframe_size: subframe,
                        bit_resolution: bits,
                        sample_rate,
                        freq_control: false,
                    };
                    if is_in {
                        if capture.is_none() {
                            capture = Some(stream);
                        }
                    } else if playback.is_none() {
                        playback = Some(stream);
                    }
                }
            }
            0x25 if len >= 4 => {
                // Class-specific endpoint desc: bmAttributes bit0
                // = sampling frequency control. Applies to the
                // stream just parsed on this interface.
                if d[2] == 0x01 {
                    let fc = d[3] & 0x01 != 0;
                    println!("[usb/uac]   endpoint class desc: freq_control={}", fc);
                    for stream in [&mut playback, &mut capture] {
                        if let Some(s) = stream {
                            if s.interface_num == iface_num && s.alt_setting == alt {
                                s.freq_control = fc;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        offset += len;
    }
    (playback, capture)
}

/// Enumerate a device whose config descriptor contains a UAC
/// streaming interface. Returns Ok(true) if it claimed the device.
pub fn enumerate_device(addr: u8, config: &[u8]) -> Result<bool, UsbError> {
    let (out, capture) = parse_uac(config);
    if out.is_none() && capture.is_none() {
        return Ok(false);
    }
    println!(
        "[usb/uac] claiming addr {}: playback={} capture={}",
        addr,
        out.is_some(),
        capture.is_some()
    );

    // SET_CONFIGURATION 1 (config value read by caller is 1 for
    // every device this stack has met; the HID/hub paths do the
    // same).
    set_configuration(addr, 1)?;

    // SET_INTERFACE to each streaming alt setting (deduplicated:
    // playback+capture may share one interface).
    let mut alts: [(u8, u8); 2] = [(0xFF, 0xFF), (0xFF, 0xFF)];
    let mut n_alts = 0;
    for stream in [out, capture].into_iter().flatten() {
        let key = (stream.interface_num, stream.alt_setting);
        if !alts[..n_alts].contains(&key) {
            alts[n_alts] = key;
            n_alts += 1;
        }
    }
    for &(iface, alt) in &alts[..n_alts] {
        let setup = SetupPacket::new(0x01, REQ_SET_INTERFACE, alt as u16, iface as u16, 0);
        control_transfer(addr, 0, &setup, None, 0)?;
    }

    // SET_CUR sampling frequency on each endpoint, if supported.
    for stream in [out, capture].into_iter().flatten() {
        if stream.freq_control {
            let mut freq = [
                (stream.sample_rate & 0xFF) as u8,
                ((stream.sample_rate >> 8) & 0xFF) as u8,
                ((stream.sample_rate >> 16) & 0xFF) as u8,
            ];
            let ep_addr = stream.endpoint
                | if Some(stream.endpoint) == capture.map(|c| c.endpoint)
                    && capture.map(|c| c.interface_num) == Some(stream.interface_num)
                {
                    0x80
                } else {
                    0
                };
            let setup = SetupPacket::new(0x22, 0x01, 0x0100, ep_addr as u16, 3);
            match control_transfer(addr, 0, &setup, Some(&mut freq), 3) {
                Ok(_) => println!("[usb/uac] sampling freq set to {}", stream.sample_rate),
                Err(e) => {
                    println!("[usb/uac] set sampling freq failed: {:?} (continuing)", e)
                }
            }
        }
    }

    *UAC.lock() = Some(UacDevice { addr, out, capture });
    println!(
        "[usb/uac] USB audio ready (playback={} capture={})",
        out.is_some(),
        capture.is_some()
    );
    Ok(true)
}

/// Play mono PCM (i16) at `rate` Hz, resampled (nearest) to the
/// device rate and interleaved to its channel count. Blocks for
/// the duration of the sound, pacing one isochronous transfer
/// per millisecond frame. Returns frames played.
pub fn play_pcm(mono: &[i16], rate: u32) -> Result<usize, &'static str> {
    let dev = UAC.lock().ok_or("no USB audio device")?;
    let stream = dev.out.ok_or("no USB audio playback stream")?;
    if stream.subframe_size != 2 || stream.bit_resolution != 16 {
        return Err("UAC device is not 16-bit PCM");
    }
    let out_rate = stream.sample_rate;
    let channels = stream.channels.max(1) as usize;
    let total_frames = (mono.len() as u64 * out_rate as u64 / rate.max(1) as u64) as usize;
    let duration_ms = (total_frames as u64 * 1000 / out_rate as u64) as usize;
    println!(
        "[usb/uac] play {} frames in ({}Hz) -> {} frames out ({}Hz, {}ch, ~{}ms)",
        mono.len(),
        rate,
        total_frames,
        out_rate,
        channels,
        duration_ms
    );

    let start = crate::timer::now_ms();
    let mut frame = 0usize;
    let mut chunk_idx: u64 = 0;
    let mut errors = 0u32;
    let mut buf = [0u8; 1024];
    while frame < total_frames {
        let due = (((chunk_idx + 1) * out_rate as u64) / 1000) as usize;
        let n = due.saturating_sub(frame).min(total_frames - frame);
        if n > 0 {
            let bytes = n * channels * 2;
            if bytes > buf.len() {
                return Err("UAC frame chunk too large");
            }
            for i in 0..n {
                let src = ((frame + i) as u64 * rate as u64 / out_rate as u64) as usize;
                let sample = mono.get(src).copied().unwrap_or(0);
                for c in 0..channels {
                    let o = (i * channels + c) * 2;
                    buf[o] = (sample & 0xFF) as u8;
                    buf[o + 1] = ((sample >> 8) & 0xFF) as u8;
                }
            }
            match isoch_out_transfer(
                dev.addr,
                stream.endpoint,
                stream.max_packet_size,
                &buf[..bytes],
                100,
            ) {
                Ok(_) => {}
                Err(e) => {
                    errors += 1;
                    if errors <= 3 {
                        println!("[usb/uac] isoch OUT error {:?}", e);
                    }
                }
            }
            frame += n;
        }
        chunk_idx += 1;
        let target = start + chunk_idx;
        let now = crate::timer::now_ms();
        if target > now {
            crate::timer::sleep_ms(target - now);
        }
    }
    println!(
        "[usb/uac] played {} frames in {}ms ({} isoch errors)",
        frame,
        crate::timer::now_ms() - start,
        errors
    );
    if errors > 0 && errors as u64 > chunk_idx / 2 {
        return Err("UAC isoch transfers mostly failed");
    }
    Ok(frame)
}

/// Capture `ms` of mono PCM (i16) at the device rate (Stage 76).
/// One isochronous IN transfer per millisecond frame, paced on
/// the system timer; error/short packets contribute silence so
/// the sample count stays honest. Returns (samples, rate) for
/// the capture/VAD/Whisper chain.
pub fn capture_pcm(ms: u32) -> Result<(alloc::vec::Vec<i16>, u32), &'static str> {
    let dev = UAC.lock().ok_or("no USB audio device")?;
    let stream = dev.capture.ok_or("no USB audio capture stream")?;
    if stream.subframe_size != 2 || stream.bit_resolution != 16 {
        return Err("UAC device is not 16-bit PCM");
    }
    let rate = stream.sample_rate;
    let channels = stream.channels.max(1) as usize;
    let frames_per_packet = (rate / 1000).max(1) as usize;
    let packet_bytes = frames_per_packet * channels * 2;
    if packet_bytes > 1024 {
        return Err("UAC capture packet too large");
    }
    println!(
        "[usb/uac] capture {}ms ({}Hz {}ch, {} frames/packet)",
        ms, rate, channels, frames_per_packet
    );
    let start = crate::timer::now_ms();
    let mut mono: alloc::vec::Vec<i16> =
        alloc::vec::Vec::with_capacity(ms as usize * frames_per_packet);
    let mut errors = 0u32;
    let mut buf = [0u8; 1024];
    for chunk_idx in 0..ms as u64 {
        buf[..packet_bytes].fill(0);
        let actual = match isoch_in_transfer(
            dev.addr,
            stream.endpoint,
            stream.max_packet_size,
            &mut buf[..packet_bytes],
            100,
        ) {
            Ok(n) => n,
            Err(e) => {
                errors += 1;
                if errors <= 3 {
                    println!("[usb/uac] isoch IN error {:?}", e);
                }
                0
            }
        };
        let frames = (actual / (channels * 2)).min(frames_per_packet);
        for i in 0..frames_per_packet {
            if i < frames {
                let mut acc: i32 = 0;
                for c in 0..channels {
                    let o = (i * channels + c) * 2;
                    acc += i16::from_le_bytes([buf[o], buf[o + 1]]) as i32;
                }
                mono.push((acc / channels as i32) as i16);
            } else {
                mono.push(0);
            }
        }
        let target = start + chunk_idx + 1;
        let now = crate::timer::now_ms();
        if target > now {
            crate::timer::sleep_ms(target - now);
        }
    }
    println!(
        "[usb/uac] captured {} samples at {}Hz in {}ms ({} isoch errors)",
        mono.len(),
        rate,
        crate::timer::now_ms() - start,
        errors
    );
    if errors > 0 && errors as u64 > ms as u64 / 2 {
        return Err("UAC capture isoch transfers mostly failed");
    }
    Ok((mono, rate))
}
