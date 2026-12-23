mod config;
mod updater;

use arboard::{Clipboard, ImageData};
use eframe::egui;
use global_hotkey::{
    hotkey::{Code, HotKey, Modifiers},
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
};
use image::RgbaImage;
use std::borrow::Cow;
use std::str::FromStr;
use std::sync::mpsc::Receiver;
use std::time::Duration;
use updater::{UpdateStatus, CURRENT_VERSION, RELEASES_URL};
use xcap::Monitor;

const HOTKEY_PRESETS: &[&str] = &[
    "PrintScreen",
    "Ctrl+Shift+S",
    "Ctrl+Shift+A",
    "Alt+S",
    "F9",
    "F10",
    "F11",
    "F12",
];

fn main() -> eframe::Result<()> {
    let initial = capture_all_monitors();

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

fn parse_hotkey(spec: &str) -> Result<HotKey, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("Hotkey cannot be empty".to_string());
    }

    let mut mods = Modifiers::empty();
    let mut key_part = None;

    for raw in trimmed.split('+') {
        let token = raw.trim();
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= Modifiers::CONTROL,
            "shift" => mods |= Modifiers::SHIFT,
            "alt" => mods |= Modifiers::ALT,
            "super" | "win" | "meta" => mods |= Modifiers::META,
            "" => return Err("Invalid '+' in hotkey".to_string()),
            other => {
                if key_part.is_some() {
                    return Err(format!("Multiple keys specified near '{token}'"));
                }
                key_part = Some(other.to_string());
            }
        }
    }

    let key_str = key_part.ok_or_else(|| "Missing main key (e.g. PrintScreen, F9, S)".to_string())?;
    let code = parse_key_code(&key_str)?;
    let modifiers = if mods.is_empty() { None } else { Some(mods) };
    Ok(HotKey::new(modifiers, code))
}

fn parse_key_code(token: &str) -> Result<Code, String> {
    let normalized = match token.to_ascii_lowercase().as_str() {
        "printscreen" | "printscr" | "printscn" | "prtscr" | "prtsc" | "ps" => "PrintScreen",
        "esc" | "escape" => "Escape",
        "space" => "Space",
        "enter" | "return" => "Enter",
        "tab" => "Tab",
        "ins" | "insert" => "Insert",
        "del" | "delete" => "Delete",
        "home" => "Home",
        "end" => "End",
        "pageup" | "pgup" => "PageUp",
        "pagedown" | "pgdn" => "PageDown",
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic() => {
            let c = s.as_bytes()[0].to_ascii_uppercase() as char;
            return Code::from_str(&format!("Key{c}"))
                .map_err(|_| format!("Unsupported key '{token}'"));
        }
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_digit() => {
            return Code::from_str(&format!("Digit{s}"))
                .map_err(|_| format!("Unsupported key '{token}'"));
        }
        s if s.starts_with('f') && s[1..].parse::<u8>().is_ok() => {
            return Code::from_str(&s.to_ascii_uppercase())
                .map_err(|_| format!("Unsupported key '{token}'"));
        }
        _ => token,
    };

    Code::from_str(normalized).map_err(|_| format!("Unsupported key '{token}'"))
}

fn capture_all_monitors() -> Result<(RgbaImage, usize), String> {
    let monitors = Monitor::all().map_err(|e| format!("Failed to list monitors: {e}"))?;
    if monitors.is_empty() {
        return Err("No monitors found".to_string());
    }

    let mut captures = Vec::with_capacity(monitors.len());
    for monitor in &monitors {
        let x = monitor
            .x()
            .map_err(|e| format!("Failed to read monitor x: {e}"))?;
        let y = monitor
            .y()
            .map_err(|e| format!("Failed to read monitor y: {e}"))?;
        let frame = monitor
            .capture_image()
            .map_err(|e| format!("Capture failed: {e}"))?;
        let img = RgbaImage::from_raw(frame.width(), frame.height(), frame.into_raw())
            .ok_or_else(|| "Captured image buffer had unexpected size".to_string())?;
        captures.push((x, y, img));
    }

    let count = captures.len();
    if count == 1 {
        let (_, _, img) = captures.pop().unwrap();
        return Ok((img, 1));
    }

    let min_x = captures.iter().map(|(x, _, _)| *x).min().unwrap();
    let min_y = captures.iter().map(|(_, y, _)| *y).min().unwrap();
    let max_x = captures
        .iter()
        .map(|(x, _, img)| *x + img.width() as i32)
        .max()
        .unwrap();
    let max_y = captures
        .iter()
        .map(|(_, y, img)| *y + img.height() as i32)
        .max()
        .unwrap();

    let total_w = (max_x - min_x).max(1) as u32;
    let total_h = (max_y - min_y).max(1) as u32;
    let mut canvas = RgbaImage::from_pixel(total_w, total_h, image::Rgba([0, 0, 0, 255]));

    for (x, y, img) in &captures {
        let dst_x = (*x - min_x) as i64;
        let dst_y = (*y - min_y) as i64;
        image::imageops::overlay(&mut canvas, img, dst_x, dst_y);
    }

    Ok((canvas, count))
}

struct ShotRustApp {
    image: Option<RgbaImage>,
    texture: Option<egui::TextureHandle>,
    status: String,
    update_status: UpdateStatus,
    update_rx: Option<Receiver<UpdateStatus>>,
    cfg: config::AppConfig,
    hotkey_manager: Option<GlobalHotKeyManager>,
    registered_hotkey: Option<HotKey>,
    hotkey_window_open: bool,
    hotkey_input: String,
    hotkey_error: Option<String>,
}

impl ShotRustApp {
    fn new(cc: &eframe::CreationContext<'_>, initial: Result<(RgbaImage, usize), String>) -> Self {
        let cfg = config::load();
        let hotkey_input = cfg.hotkey.clone();
        let hotkey_manager = GlobalHotKeyManager::new().ok();

        let mut app = Self {
            image: None,
            texture: None,
            status: String::new(),
            update_status: UpdateStatus::Idle,
            update_rx: None,
            cfg,
            hotkey_manager,
            registered_hotkey: None,
            hotkey_window_open: false,
            hotkey_input,
            hotkey_error: None,
        };

        match initial {
            Ok((img, count)) => app.set_image(&cc.egui_ctx, img, count),
            Err(err) => app.status = err,
        }

        let initial_key = app.cfg.hotkey.clone();
        if let Err(err) = app.apply_hotkey(&initial_key, false) {
            app.hotkey_error = Some(err.clone());
            app.status = format!("Hotkey warning: {err}");
        }

        app
    }

    fn apply_hotkey(&mut self, spec: &str, persist: bool) -> Result<(), String> {
        let new_hotkey = parse_hotkey(spec)?;
        let Some(manager) = self.hotkey_manager.as_ref() else {
            return Err("Global hotkey manager unavailable".to_string());
        };

        if let Some(old) = self.registered_hotkey.take() {
            let _ = manager.unregister(old);
        }

        if let Err(e) = manager.register(new_hotkey) {
            let msg = format!(
                "Could not register '{spec}': {e} (turn off Snipping Tool's PrintScreen shortcut or pick another key)"
            );
            return Err(msg);
        }

        self.registered_hotkey = Some(new_hotkey);
        self.cfg.hotkey = spec.trim().to_string();
        self.hotkey_input = self.cfg.hotkey.clone();
        self.hotkey_error = None;

        if persist {
            if let Err(e) = config::save(&self.cfg) {
                self.status = format!("Hotkey active (save failed: {e})");
            } else {
                self.status = format!("Hotkey set to {}", self.cfg.hotkey);
            }
        }
        Ok(())
    }

    fn poll_hotkey(&mut self, ctx: &egui::Context) {
        let Some(active) = self.registered_hotkey else {
            return;
        };

        let mut triggered = false;
        while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
            if event.id == active.id() && event.state == HotKeyState::Pressed {
                triggered = true;
            }
        }

        if triggered {
            match capture_all_monitors() {
                Ok((img, count)) => {
                    self.set_image(ctx, img, count);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                Err(err) => self.status = err,
            }
        }
    }

    fn set_image(&mut self, ctx: &egui::Context, img: RgbaImage, screen_count: usize) {
        let size = [img.width() as usize, img.height() as usize];
        let color_image = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
        self.texture = Some(ctx.load_texture("screenshot", color_image, egui::TextureOptions::LINEAR));
        let label = if screen_count == 1 { "screen" } else { "screens" };
        self.status = format!("Captured {} {} ({}x{})", screen_count, label, img.width(), img.height());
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

    fn show_hotkey_window(&mut self, ctx: &egui::Context) {
        let mut open = self.hotkey_window_open;
        let mut apply_target: Option<String> = None;

        egui::Window::new("Capture Hotkey")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label("Global shortcut to capture all screens:");
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut self.hotkey_input);
                    if ui.button("Apply").clicked() {
                        apply_target = Some(self.hotkey_input.clone());
                    }
                });

                ui.add_space(6.0);
                ui.label("Presets:");
                ui.horizontal_wrapped(|ui| {
                    for preset in HOTKEY_PRESETS {
                        if ui.button(*preset).clicked() {
                            apply_target = Some((*preset).to_string());
                        }
                    }
                });

                ui.add_space(6.0);
                ui.small("Examples: PrintScreen, Ctrl+Shift+S, Alt+X, F9");

                if let Some(err) = &self.hotkey_error {
                    ui.add_space(4.0);
                    ui.colored_label(egui::Color32::LIGHT_RED, err);
                }
            });

        self.hotkey_window_open = open;

        if let Some(target) = apply_target {
            if let Err(err) = self.apply_hotkey(&target, true) {
                self.hotkey_error = Some(err);
            } else {
                self.hotkey_window_open = false;
            }
        }
    }
}

impl eframe::App for ShotRustApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_hotkey(&ctx);
        self.poll_update();
        ctx.request_repaint_after(Duration::from_millis(100));

        if self.hotkey_window_open {
            self.show_hotkey_window(&ctx);
        }

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Recapture").clicked() {
                    match capture_all_monitors() {
                        Ok((img, count)) => self.set_image(ui.ctx(), img, count),
                        Err(err) => self.status = err,
                    }
                }
                if ui.button("Copy").clicked() {
                    self.copy_to_clipboard();
                }
                if ui.button("Save PNG").clicked() {
                    self.save_png();
                }
                if ui
                    .button(format!("Hotkey: {}", self.cfg.hotkey))
                    .clicked()
                {
                    self.hotkey_window_open = !self.hotkey_window_open;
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
