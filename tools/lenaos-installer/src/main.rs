//! LenaOS installer CLI (headless twin of the egui GUI).
//!
//!   lenaos-installer list
//!   lenaos-installer install --mode sd|nvme|usb \
//!       --source <image-or-sd-device> --target <device-or-file> \
//!       --backup <backup-file> --confirm <target-path>
//!
//! The existing target contents are always backed up and the
//! backup verified before anything is written. `--confirm` must
//! repeat the target path exactly (typed confirmation, as in GUI).

use std::path::PathBuf;
use std::process::ExitCode;

use lenaos_installer::{explicit_target, list_devices, DeviceInfo, Mode, Plan};

fn usage() {
    eprintln!(
        "Usage:\n  lenaos-installer list\n  lenaos-installer install --mode sd|nvme|usb --source <image> --target <device> --backup <file> --confirm <target>"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("list") => match list_devices() {
            Ok(devices) => {
                if devices.is_empty() {
                    println!("no devices enumerated");
                }
                for d in &devices {
                    println!("{}  {}", d.summary(), d.description);
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Some("install") => match install(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("install failed: {e}");
                ExitCode::FAILURE
            }
        },
        _ => {
            usage();
            ExitCode::FAILURE
        }
    }
}

fn install(args: &[String]) -> Result<(), String> {
    let mut mode = None;
    let mut source = None;
    let mut target = None;
    let mut backup = None;
    let mut confirm = None;
    let mut i = 0;
    while i < args.len() {
        let value = args.get(i + 1).cloned();
        match args[i].as_str() {
            "--mode" => mode = value.as_deref().and_then(Mode::parse),
            "--source" => source = value.map(PathBuf::from),
            "--target" => target = value.map(PathBuf::from),
            "--backup" => backup = value.map(PathBuf::from),
            "--confirm" => confirm = value,
            other => return Err(format!("unknown argument {other}")),
        }
        i += 2;
    }
    let mode = mode.ok_or("--mode sd|nvme|usb required")?;
    let source = source.ok_or("--source required")?;
    let target_path = target.ok_or("--target required")?;
    let backup = backup.ok_or("--backup required (existing contents are backed up first)")?;
    let confirm = confirm.ok_or("--confirm <target> required")?;
    if confirm != target_path.display().to_string() {
        return Err("typed confirmation does not match target path".into());
    }

    // Prefer enumerated device info (size/system flag); fall back
    // to an explicit file target for tests / unenumerated paths.
    let device: DeviceInfo = list_devices()
        .ok()
        .and_then(|devices| {
            devices
                .into_iter()
                .find(|d| d.path == target_path)
        })
        .map(Ok)
        .unwrap_or_else(|| explicit_target(&target_path))
        .map_err(|e| e.to_string())?;
    if device.size_bytes == 0 {
        return Err(format!(
            "cannot determine size of {}; use an enumerated device from `list`",
            target_path.display()
        ));
    }
    println!(
        "{}: {} -> {} (backup: {})",
        mode.label(),
        source.display(),
        device.summary(),
        backup.display()
    );
    let mut plan = Plan::new(mode, source, device, backup).map_err(|e| e.to_string())?;
    let mut last_pct = u64::MAX;
    plan.run(&mut |phase, done, total| {
        let pct = if total > 0 { done * 100 / total } else { 100 };
        if pct != last_pct {
            last_pct = pct;
            println!("{phase}: {pct}% ({done}/{total} bytes)");
        }
    })
    .map_err(|e| e.to_string())?;
    println!(
        "done. backup sha256={} image sha256={}",
        plan.backup_sha256.as_deref().unwrap_or("?"),
        plan.image_sha256.as_deref().unwrap_or("?")
    );
    Ok(())
}
