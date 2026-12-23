mod updater;

use arboard::{Clipboard, ImageData};
use eframe::egui;
use image::RgbaImage;
use std::borrow::Cow;
use std::sync::mpsc::Receiver;
use updater::{UpdateStatus, CURRENT_VERSION, RELEASES_URL};
use xcap::Monitor;

fn main() -> eframe::Result<()> {
    let initial = capture_primary_monitor();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("ShotRust v{CURRENT_VERSION}"))
            .with_inner_size([1100.0, 700.0]),
        ..Default::default()
    };

    eframe::run_native(
        "ShotRust",
        options,
        Box::new(move |cc| Ok(Box::new(ShotRustApp::new(cc, initial)))),
    )
}

fn capture_primary_monitor() -> Result<RgbaImage, String> {
    let monitors = Monitor::all().map_err(|e| format!("Failed to list monitors: {e}"))?;
    let monitor = monitors
        .iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .or_else(|| monitors.first())
        .ok_or_else(|| "No monitors found".to_string())?;

    let frame = monitor
        .capture_image()
        .map_err(|e| format!("Capture failed: {e}"))?;

    let width = frame.width();
    let height = frame.height();
    let raw = frame.into_raw();

    RgbaImage::from_raw(width, height, raw)
        .ok_or_else(|| "Captured image buffer had unexpected size".to_string())
}

struct ShotRustApp {
    image: Option<RgbaImage>,
    texture: Option<egui::TextureHandle>,
    status: String,
    update_status: UpdateStatus,
    update_rx: Option<Receiver<UpdateStatus>>,
}

impl ShotRustApp {
    fn new(cc: &eframe::CreationContext<'_>, initial: Result<RgbaImage, String>) -> Self {
        let mut app = Self {
            image: None,
            texture: None,
            status: String::new(),
            update_status: UpdateStatus::Idle,
            update_rx: None,
        };

        match initial {
            Ok(img) => app.set_image(&cc.egui_ctx, img),
            Err(err) => app.status = err,
        }

        app
    }

    fn set_image(&mut self, ctx: &egui::Context, img: RgbaImage) {
        let size = [img.width() as usize, img.height() as usize];
        let color_image = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
        self.texture = Some(ctx.load_texture("screenshot", color_image, egui::TextureOptions::LINEAR));
        self.status = format!("Captured {}x{}", img.width(), img.height());
        self.image = Some(img);
    }

    fn copy_to_clipboard(&mut self) {
        let Some(img) = &self.image else {
            self.status = "No image to copy".to_string();
            return;
        };

        match Clipboard::new() {
            Ok(mut clipboard) => {
                let data = ImageData {
                    width: img.width() as usize,
                    height: img.height() as usize,
                    bytes: Cow::Borrowed(img.as_raw()),
                };
                match clipboard.set_image(data) {
                    Ok(()) => self.status = "Copied to clipboard".to_string(),
                    Err(e) => self.status = format!("Copy failed: {e}"),
                }
            }
            Err(e) => self.status = format!("Clipboard unavailable: {e}"),
        }
    }

    fn save_png(&mut self) {
        let Some(img) = &self.image else {
            self.status = "No image to save".to_string();
            return;
        };

        let Some(path) = rfd::FileDialog::new()
            .add_filter("PNG image", &["png"])
            .set_file_name("shotrust.png")
            .save_file()
        else {
            return;
        };

        match img.save(&path) {
            Ok(()) => self.status = format!("Saved {}", path.display()),
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    fn trigger_update_check(&mut self) {
        if matches!(self.update_status, UpdateStatus::Checking) {
            return;
        }
        self.update_status = UpdateStatus::Checking;
        self.update_rx = Some(updater::check_in_background());
    }

    fn poll_update(&mut self) {
        if let Some(rx) = &self.update_rx {
            if let Ok(status) = rx.try_recv() {
                self.update_status = status;
                self.update_rx = None;
            }
        }
    }
}

impl eframe::App for ShotRustApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_update();

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Recapture").clicked() {
                    match capture_primary_monitor() {
                        Ok(img) => self.set_image(ui.ctx(), img),
                        Err(err) => self.status = err,
                    }
                }
                if ui.button("Copy").clicked() {
                    self.copy_to_clipboard();
                }
                if ui.button("Save PNG").clicked() {
                    self.save_png();
                }

                ui.separator();

                match &self.update_status {
                    UpdateStatus::Idle => {
                        if ui.button("Check Updates").clicked() {
                            self.trigger_update_check();
                        }
                    }
                    UpdateStatus::Checking => {
                        ui.label("Checking...");
                        ui.ctx().request_repaint();
                    }
                    UpdateStatus::UpToDate => {
                        ui.label(format!("Up to date (v{CURRENT_VERSION})"));
                        if ui.button("Recheck").clicked() {
                            self.trigger_update_check();
                        }
                    }
                    UpdateStatus::Available { version, url } => {
                        let url = url.clone();
                        if ui.button(format!("Update available: v{version}")).clicked() {
                            let _ = open::that(&url);
                        }
                    }
                    UpdateStatus::Error(err) => {
                        ui.colored_label(egui::Color32::LIGHT_RED, err);
                        if ui.button("Releases").clicked() {
                            let _ = open::that(RELEASES_URL);
                        }
                        if ui.button("Retry").clicked() {
                            self.trigger_update_check();
                        }
                    }
                }

                ui.separator();
                ui.label(&self.status);
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(tex) = &self.texture {
                let avail = ui.available_size();
                let img_size = tex.resolution_vec2();
                let scale = (avail.x / img_size.x).min(avail.y / img_size.y).min(1.0);
                let display_size = img_size * scale;

                ui.centered_and_justified(|ui| {
                    ui.image((tex.id(), display_size));
                });
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label("No screenshot loaded.");
                });
            }
        });
    }
}
