//! LenaOS installer GUI (egui/eframe, Windows/macOS/Linux).
//!
//! Same core and same safety order as the CLI: pick mode, source
//! image and target, choose a backup file, type the target path
//! to confirm, then backup (verified) -> write -> verify runs on
//! a worker thread with progress and a log pane.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

use eframe::egui;
use lenaos_installer::{explicit_target, list_devices, DeviceInfo, Mode, Plan};

enum Msg {
    Progress(String, u64, u64),
    Done(Result<String, String>),
}

struct App {
    mode: Mode,
    source: String,
    backup: String,
    confirm: String,
    devices: Vec<DeviceInfo>,
    selected: Option<usize>,
    manual_target: String,
    log: Vec<String>,
    progress: Option<(String, f32)>,
    running: bool,
    rx: Option<Receiver<Msg>>,
}

impl Default for App {
    fn default() -> Self {
        let mut app = App {
            mode: Mode::ReadySd,
            source: String::new(),
            backup: String::from("lenaos-target-backup.img"),
            confirm: String::new(),
            devices: Vec::new(),
            selected: None,
            manual_target: String::new(),
            log: vec![String::from(
                "Existing target contents are backed up and verified before writing.",
            )],
            progress: None,
            running: false,
            rx: None,
        };
        app.refresh_devices();
        app
    }
}

impl App {
    fn refresh_devices(&mut self) {
        match list_devices() {
            Ok(devices) => {
                self.devices = devices;
                self.selected = None;
            }
            Err(e) => self.log.push(format!("device enumeration: {e}")),
        }
    }

    fn target(&self) -> Option<DeviceInfo> {
        if !self.manual_target.trim().is_empty() {
            return explicit_target(&PathBuf::from(self.manual_target.trim())).ok();
        }
        self.selected.and_then(|i| self.devices.get(i).cloned())
    }

    fn start(&mut self) {
        let Some(target) = self.target() else {
            self.log.push("select a target device first".into());
            return;
        };
        if self.confirm.trim() != target.path.display().to_string() {
            self.log
                .push("typed confirmation does not match the target path".into());
            return;
        }
        if self.source.trim().is_empty() || self.backup.trim().is_empty() {
            self.log.push("source image and backup file are required".into());
            return;
        }
        let (tx, rx): (Sender<Msg>, Receiver<Msg>) = channel();
        self.rx = Some(rx);
        self.running = true;
        self.progress = Some(("starting".into(), 0.0));
        let mode = self.mode;
        let source = PathBuf::from(self.source.trim());
        let backup = PathBuf::from(self.backup.trim());
        std::thread::spawn(move || {
            let result = (|| -> Result<String, String> {
                let mut plan =
                    Plan::new(mode, source, target, backup).map_err(|e| e.to_string())?;
                let tx2 = tx.clone();
                plan.run(&mut |phase, done, total| {
                    let _ = tx2.send(Msg::Progress(phase.to_string(), done, total));
                })
                .map_err(|e| e.to_string())?;
                Ok(format!(
                    "done. backup sha256={} image sha256={}",
                    plan.backup_sha256.as_deref().unwrap_or("?"),
                    plan.image_sha256.as_deref().unwrap_or("?")
                ))
            })();
            let _ = tx.send(Msg::Done(result));
        });
    }

    fn drain(&mut self) {
        let Some(rx) = &self.rx else { return };
        while let Ok(msg) = rx.try_recv() {
            match msg {
                Msg::Progress(phase, done, total) => {
                    let frac = if total > 0 {
                        done as f32 / total as f32
                    } else {
                        0.0
                    };
                    self.progress = Some((phase, frac));
                }
                Msg::Done(result) => {
                    self.running = false;
                    self.progress = None;
                    match result {
                        Ok(line) => self.log.push(line),
                        Err(e) => self.log.push(format!("failed: {e}")),
                    }
                }
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain();
        if self.running {
            ctx.request_repaint();
        }
        // Drag-and-drop a source image onto the window.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if let Some(path) = dropped.first() {
            self.source = path.display().to_string();
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("LenaOS installer");
            ui.label("Backup-first SD/USB image writer. The existing target is backed up and the backup verified before anything is written.");
            ui.separator();

            ui.horizontal(|ui| {
                ui.label("Mode:");
                ui.radio_value(&mut self.mode, Mode::ReadySd, "Ready-to-boot SD");
                ui.radio_value(&mut self.mode, Mode::SdToNvme, "SD to NVMe");
                ui.radio_value(&mut self.mode, Mode::PcUsb, "PC USB");
            });

            ui.horizontal(|ui| {
                ui.label("Source image/device:");
                ui.text_edit_singleline(&mut self.source);
                ui.label("(or drag an image file here)");
            });
            ui.horizontal(|ui| {
                ui.label("Backup file:");
                ui.text_edit_singleline(&mut self.backup);
            });

            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Target:");
                if ui.button("Refresh devices").clicked() {
                    self.refresh_devices();
                }
            });
            for (i, device) in self.devices.iter().enumerate() {
                let label = format!("{}  {}", device.summary(), device.description);
                ui.add_enabled_ui(!device.is_system && !self.running, |ui| {
                    if ui
                        .selectable_label(self.selected == Some(i), label)
                        .clicked()
                    {
                        self.selected = Some(i);
                        self.manual_target.clear();
                    }
                });
            }
            ui.horizontal(|ui| {
                ui.label("or explicit target file/device:");
                ui.text_edit_singleline(&mut self.manual_target);
            });

            if let Some(target) = self.target() {
                ui.separator();
                ui.label(format!(
                    "This will back up {} to {}, then overwrite it.",
                    target.path.display(),
                    self.backup
                ));
                ui.horizontal(|ui| {
                    ui.label("Type the target path to confirm:");
                    ui.text_edit_singleline(&mut self.confirm);
                });
            }

            if let Some((phase, frac)) = &self.progress {
                ui.add(egui::ProgressBar::new(*frac).text(format!("{phase} {:.0}%", frac * 100.0)));
            }
            ui.add_enabled_ui(!self.running, |ui| {
                if ui.button("Back up, then install").clicked() {
                    self.start();
                }
            });

            ui.separator();
            egui::ScrollArea::vertical()
                .max_height(160.0)
                .show(ui, |ui| {
                    for line in &self.log {
                        ui.label(line);
                    }
                });
        });
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([760.0, 620.0])
            .with_title("LenaOS installer"),
        ..Default::default()
    };
    eframe::run_native(
        "LenaOS installer",
        options,
        Box::new(|_cc| Ok(Box::new(App::default()))),
    )
}
