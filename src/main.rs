use arboard::{Clipboard, ImageData};
use eframe::egui;
use image::RgbaImage;
use std::borrow::Cow;
use xcap::Monitor;

fn main() -> eframe::Result<()> {
    let initial = capture_primary_monitor();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ShotRust")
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
}

impl ShotRustApp {
    fn new(cc: &eframe::CreationContext<'_>, initial: Result<RgbaImage, String>) -> Self {
        let mut app = Self {
            image: None,
            texture: None,
            status: String::new(),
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
}

impl eframe::App for ShotRustApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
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
