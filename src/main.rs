#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod daemon;
mod shm;
mod updater;

use arboard::{Clipboard, ImageData};
use eframe::egui;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use image::{Rgba, RgbaImage};
use std::borrow::Cow;
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::mpsc::Receiver;
use std::time::{SystemTime, UNIX_EPOCH};
use tray_icon::Icon;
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

const COLOR_SWATCHES: &[[u8; 4]] = &[
    [255, 59, 48, 255],   // red
    [255, 204, 0, 255],   // yellow
    [52, 199, 89, 255],   // green
    [0, 122, 255, 255],   // blue
    [255, 255, 255, 255], // white
    [0, 0, 0, 255],       // black
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Select,
    Pen,
    Rect,
}

#[derive(Debug, Clone)]
enum Annotation {
    Stroke {
        /// Points in normalized image-pixel coordinates `[0..img_w, 0..img_h]`.
        points: Vec<egui::Pos2>,
        color: [u8; 4],
        width: f32,
    },
    Rect {
        rect: egui::Rect,
        color: [u8; 4],
        width: f32,
    },
}

pub(crate) struct CaptureResult {
    pub image: RgbaImage,
    pub screen_count: usize,
    pub origin_x: i32,
    pub origin_y: i32,
    pub primary_scale: f32,
}

struct PinnedShot {
    id: egui::ViewportId,
    texture: egui::TextureHandle,
    base_size: egui::Vec2,
    scale: f32,
    initial_pos: egui::Pos2,
}

enum AppMode {
    Capture(CaptureResult),
    Settings { check_updates: bool },
}

pub(crate) fn make_tray_icon() -> Option<Icon> {
    let size = 32_u32;
    let mut rgba = vec![0_u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let idx = ((y * size + x) * 4) as usize;
            let dx = (x as i32 - 16).abs();
            let dy = (y as i32 - 16).abs();
            let inside = dx <= 13 && dy <= 13 && !(dx >= 12 && dy >= 12);
            if !inside {
                continue;
            }
            let corner = ((dx >= 6 && dx <= 9) && (dy >= 8 && dy <= 9))
                || ((dy >= 6 && dy <= 9) && (dx >= 8 && dx <= 9));
            let center = (dx * dx + dy * dy) <= 10;
            if corner || center {
                rgba[idx] = 255;
                rgba[idx + 1] = 255;
                rgba[idx + 2] = 255;
                rgba[idx + 3] = 255;
            } else {
                rgba[idx] = 0;
                rgba[idx + 1] = 120;
                rgba[idx + 2] = 212;
                rgba[idx + 3] = 255;
            }
        }
    }
    Icon::from_rgba(rgba, size, size).ok()
}

fn load_window_icon() -> Option<egui::IconData> {
    let bytes = include_bytes!("../assets/shotrust-256.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    if args.len() >= 3 && args[1] == "--capture" {
        let cap = shm::read_capture(&args[2]).or_else(|_| capture_all_monitors());
        let Ok(cap) = cap else {
            return Ok(());
        };
        return run_capture_ui(cap);
    }

    if args.len() >= 2 && args[1] == "--settings" {
        return run_settings_ui(false);
    }

    if args.len() >= 2 && args[1] == "--check-updates" {
        return run_settings_ui(true);
    }

    // Default (no args): ultra-light pure Win32 tray + hotkey daemon (~2-4 MB idle RAM)
    daemon::run();
    Ok(())
}

fn run_capture_ui(cap: CaptureResult) -> eframe::Result<()> {
    let scale = cap.primary_scale.max(0.5);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("ShotRust v{CURRENT_VERSION}"))
        .with_decorations(false)
        .with_always_on_top()
        .with_position([cap.origin_x as f32 / scale, cap.origin_y as f32 / scale])
        .with_inner_size([
            cap.image.width() as f32 / scale,
            cap.image.height() as f32 / scale,
        ]);
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "ShotRust",
        options,
        Box::new(move |cc| Ok(Box::new(ShotRustApp::new(cc, AppMode::Capture(cap))))),
    )
}

fn run_settings_ui(check_updates: bool) -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("ShotRust v{CURRENT_VERSION}"))
        .with_decorations(true)
        .with_resizable(false)
        .with_inner_size([460.0, 300.0]);
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "ShotRust",
        options,
        Box::new(move |cc| Ok(Box::new(ShotRustApp::new(cc, AppMode::Settings { check_updates })))),
    )
}

pub(crate) fn capture_all_monitors() -> Result<CaptureResult, String> {
    let monitors = Monitor::all().map_err(|e| format!("Failed to list monitors: {e}"))?;
    if monitors.is_empty() {
        return Err("No monitors found".to_string());
    }

    let mut primary_scale = 1.0_f32;
    let mut captures = Vec::with_capacity(monitors.len());
    for monitor in &monitors {
        let x = monitor
            .x()
            .map_err(|e| format!("Failed to read monitor x: {e}"))?;
        let y = monitor
            .y()
            .map_err(|e| format!("Failed to read monitor y: {e}"))?;
        if monitor.is_primary().unwrap_or(false) {
            primary_scale = monitor.scale_factor().unwrap_or(1.0).max(0.5);
        }
        let frame = monitor
            .capture_image()
            .map_err(|e| format!("Capture failed: {e}"))?;
        let img = RgbaImage::from_raw(frame.width(), frame.height(), frame.into_raw())
            .ok_or_else(|| "Captured image buffer had unexpected size".to_string())?;
        captures.push((x, y, img));
    }

    let count = captures.len();
    if count == 0 {
        return Err("No monitors captured".to_string());
    }
    if count == 1 {
        if let Some((x, y, img)) = captures.pop() {
            return Ok(CaptureResult {
                image: img,
                screen_count: 1,
                origin_x: x,
                origin_y: y,
                primary_scale,
            });
        }
        return Err("No monitors captured".to_string());
    }

    let min_x = captures
        .iter()
        .map(|(x, _, _)| *x)
        .min()
        .ok_or_else(|| "No monitors captured".to_string())?;
    let min_y = captures
        .iter()
        .map(|(_, y, _)| *y)
        .min()
        .ok_or_else(|| "No monitors captured".to_string())?;
    let max_x = captures
        .iter()
        .map(|(x, _, img)| *x + img.width() as i32)
        .max()
        .ok_or_else(|| "No monitors captured".to_string())?;
    let max_y = captures
        .iter()
        .map(|(_, y, img)| *y + img.height() as i32)
        .max()
        .ok_or_else(|| "No monitors captured".to_string())?;

    let total_w = (max_x - min_x).max(1) as u32;
    let total_h = (max_y - min_y).max(1) as u32;
    let mut canvas = RgbaImage::from_pixel(total_w, total_h, Rgba([0, 0, 0, 255]));

    for (x, y, img) in &captures {
        let dst_x = (*x - min_x) as i64;
        let dst_y = (*y - min_y) as i64;
        image::imageops::overlay(&mut canvas, img, dst_x, dst_y);
    }

    Ok(CaptureResult {
        image: canvas,
        screen_count: count,
        origin_x: min_x,
        origin_y: min_y,
        primary_scale,
    })
}

pub(crate) fn parse_hotkey(spec: &str) -> Result<HotKey, String> {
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

    let key_str =
        key_part.ok_or_else(|| "Missing main key (e.g. PrintScreen, F9, S)".to_string())?;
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

fn unix_secs_to_filename() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    let hour = tod / 3_600;
    let min = (tod % 3_600) / 60;
    let sec = tod % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    format!("shotrust-{y:04}{m:02}{d:02}-{hour:02}{min:02}{sec:02}.png")
}

fn draw_disc(img: &mut RgbaImage, cx: f32, cy: f32, radius: f32, color: [u8; 4]) {
    let w = img.width() as i32;
    let h = img.height() as i32;
    let r = radius.max(0.5);
    let r_ceil = r.ceil() as i32;
    let r_sq = r * r;
    let alpha = color[3] as f32 / 255.0;

    let x0 = (cx.floor() as i32 - r_ceil).max(0);
    let x1 = (cx.ceil() as i32 + r_ceil).min(w - 1);
    let y0 = (cy.floor() as i32 - r_ceil).max(0);
    let y1 = (cy.ceil() as i32 + r_ceil).min(h - 1);

    for py in y0..=y1 {
        let dy = py as f32 - cy;
        for px in x0..=x1 {
            let dx = px as f32 - cx;
            if dx * dx + dy * dy <= r_sq {
                let dst = img.get_pixel_mut(px as u32, py as u32);
                if alpha >= 0.999 {
                    *dst = Rgba(color);
                } else {
                    let inv = 1.0 - alpha;
                    dst[0] = (color[0] as f32 * alpha + dst[0] as f32 * inv) as u8;
                    dst[1] = (color[1] as f32 * alpha + dst[1] as f32 * inv) as u8;
                    dst[2] = (color[2] as f32 * alpha + dst[2] as f32 * inv) as u8;
                    dst[3] = 255;
                }
            }
        }
    }
}

fn draw_segment(img: &mut RgbaImage, a: egui::Pos2, b: egui::Pos2, width: f32, color: [u8; 4]) {
    let radius = (width * 0.5).max(0.75);
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let dist = (dx * dx + dy * dy).sqrt();
    let step = (radius * 0.4).max(0.75);
    let steps = (dist / step).ceil().max(1.0) as usize;

    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        draw_disc(img, a.x + dx * t, a.y + dy * t, radius, color);
    }
}

fn render_annotated_crop(
    base: &RgbaImage,
    annotations: &[Annotation],
    crop: Option<egui::Rect>,
) -> RgbaImage {
    let mut full = base.clone();
    for ann in annotations {
        match ann {
            Annotation::Stroke {
                points,
                color,
                width,
            } => {
                if points.len() == 1 {
                    let p = points[0];
                    draw_disc(&mut full, p.x, p.y, *width * 0.5, *color);
                } else {
                    for pair in points.windows(2) {
                        draw_segment(&mut full, pair[0], pair[1], *width, *color);
                    }
                }
            }
            Annotation::Rect { rect, color, width } => {
                let tl = rect.left_top();
                let tr = rect.right_top();
                let br = rect.right_bottom();
                let bl = rect.left_bottom();
                draw_segment(&mut full, tl, tr, *width, *color);
                draw_segment(&mut full, tr, br, *width, *color);
                draw_segment(&mut full, br, bl, *width, *color);
                draw_segment(&mut full, bl, tl, *width, *color);
            }
        }
    }

    let Some(rect) = crop else {
        return full;
    };

    let x0 = rect.min.x.floor().max(0.0) as u32;
    let y0 = rect.min.y.floor().max(0.0) as u32;
    let x1 = rect.max.x.ceil().min(full.width() as f32) as u32;
    let y1 = rect.max.y.ceil().min(full.height() as f32) as u32;
    let cw = x1.saturating_sub(x0).max(1);
    let ch = y1.saturating_sub(y0).max(1);

    image::imageops::crop_imm(&full, x0, y0, cw, ch).to_image()
}

struct ShotRustApp {
    is_settings_mode: bool,
    image: Option<RgbaImage>,
    texture: Option<egui::TextureHandle>,
    status: String,

    selection: Option<egui::Rect>,
    drag_start: Option<egui::Pos2>,

    tool: Tool,
    annotations: Vec<Annotation>,
    active_annotation: Option<Annotation>,
    shape_start: Option<egui::Pos2>,

    cfg: config::AppConfig,
    hotkey_input: String,
    hotkey_error: Option<String>,
    save_dir_input: String,

    capture_origin: egui::Pos2,
    capture_logical_size: egui::Vec2,
    capture_scale: f32,
    bounds_applied: bool,
    pins: Vec<PinnedShot>,
    next_pin_id: u64,
    main_hidden_for_pins: bool,
    main_hide_sent: bool,

    update_status: UpdateStatus,
    update_rx: Option<Receiver<UpdateStatus>>,
}

impl ShotRustApp {
    fn new(cc: &eframe::CreationContext<'_>, mode: AppMode) -> Self {
        let cfg = config::load();
        let hotkey_input = cfg.hotkey.clone();
        let save_dir_input = cfg.save_dir.clone();

        let mut app = Self {
            is_settings_mode: false,
            image: None,
            texture: None,
            status: String::new(),
            selection: None,
            drag_start: None,
            tool: Tool::Select,
            annotations: Vec::new(),
            active_annotation: None,
            shape_start: None,
            cfg,
            hotkey_input,
            hotkey_error: None,
            save_dir_input,
            capture_origin: egui::pos2(120.0, 120.0),
            capture_logical_size: egui::vec2(1920.0, 1080.0),
            capture_scale: 1.0,
            bounds_applied: false,
            pins: Vec::new(),
            next_pin_id: 1,
            main_hidden_for_pins: false,
            main_hide_sent: false,
            update_status: UpdateStatus::Idle,
            update_rx: None,
        };

        match mode {
            AppMode::Capture(cap) => {
                let img = cap.image;
                let size = [img.width() as usize, img.height() as usize];
                let color_image = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
                app.texture = Some(cc.egui_ctx.load_texture(
                    "screenshot",
                    color_image,
                    egui::TextureOptions::LINEAR,
                ));
                let scale = cap.primary_scale.max(0.5);
                app.capture_origin =
                    egui::pos2(cap.origin_x as f32 / scale, cap.origin_y as f32 / scale);
                app.capture_logical_size =
                    egui::vec2(size[0] as f32 / scale, size[1] as f32 / scale);
                app.capture_scale = scale;
                app.image = Some(img);
            }
            AppMode::Settings { check_updates } => {
                app.is_settings_mode = true;
                if check_updates {
                    app.trigger_update_check(&cc.egui_ctx);
                }
            }
        }

        app
    }

    fn select_all(&mut self) {
        if let Some(img) = &self.image {
            self.selection = Some(egui::Rect::from_min_max(
                egui::pos2(0.0, 0.0),
                egui::pos2(img.width() as f32, img.height() as f32),
            ));
        }
    }

    fn copy_and_save(&mut self) {
        let Some(base) = &self.image else {
            return;
        };

        let result = render_annotated_crop(base, &self.annotations, self.selection);

        let copy_ok = match Clipboard::new() {
            Ok(mut clipboard) => {
                let data = ImageData {
                    width: result.width() as usize,
                    height: result.height() as usize,
                    bytes: Cow::Borrowed(result.as_raw()),
                };
                clipboard.set_image(data).is_ok()
            }
            Err(_) => false,
        };

        let dir = if self.cfg.save_dir.trim().is_empty() {
            config::default_downloads_dir()
        } else {
            PathBuf::from(self.cfg.save_dir.trim())
        };
        if fs::create_dir_all(&dir).is_ok() {
            let path = dir.join(unix_secs_to_filename());
            let _ = result.save(&path);
        }

        if copy_ok {
            std::process::exit(0);
        } else {
            self.status = "Failed to copy to clipboard".to_string();
        }
    }

    fn pin_selection(&mut self, ctx: &egui::Context) {
        let Some(base) = &self.image else {
            return;
        };
        let crop = self.selection;
        let result = render_annotated_crop(base, &self.annotations, crop);
        let size = [result.width() as usize, result.height() as usize];
        let color_image = egui::ColorImage::from_rgba_unmultiplied(size, result.as_raw());

        let pin_num = self.next_pin_id;
        self.next_pin_id += 1;
        let id = egui::ViewportId::from_hash_of(format!("shotrust_pin_{pin_num}"));
        let texture = ctx.load_texture(
            format!("pin_tex_{pin_num}"),
            color_image,
            egui::TextureOptions::LINEAR,
        );
        let scale = self.capture_scale.max(0.5);
        let base_size = egui::vec2(result.width() as f32 / scale, result.height() as f32 / scale);
        let initial_pos = if let Some(sel) = crop {
            self.capture_origin + egui::vec2(sel.min.x / scale, sel.min.y / scale)
        } else {
            self.capture_origin + egui::vec2(80.0, 80.0)
        };

        self.pins.push(PinnedShot {
            id,
            texture,
            base_size,
            scale: 1.0,
            initial_pos,
        });

        // Hide the main capture overlay and free its pixel buffers; keep process alive only for open pins.
        self.main_hidden_for_pins = true;
        self.main_hide_sent = false;
        self.selection = None;
        self.drag_start = None;
        self.annotations.clear();
        self.active_annotation = None;
        self.image = None;
        self.texture = None;
    }

    fn show_pins(&mut self, ctx: &egui::Context) {
        let mut to_remove = Vec::new();
        for (idx, pin) in self.pins.iter_mut().enumerate() {
            let size = pin.base_size * pin.scale;
            let builder = egui::ViewportBuilder::default()
                .with_title("ShotRust Pin")
                .with_decorations(false)
                .with_always_on_top()
                .with_resizable(false)
                .with_position(pin.initial_pos)
                .with_inner_size(size);
            let tex_id = pin.texture.id();
            let pin_id = pin.id;
            let base_size = pin.base_size;
            let mut new_scale = pin.scale;

            ctx.show_viewport_immediate(pin_id, builder, |ui, _class| {
                let pctx = ui.ctx().clone();
                let mut close = false;
                let mut scroll_y = 0.0_f32;
                pctx.input(|i| {
                    if i.viewport().close_requested()
                        || i.key_pressed(egui::Key::Escape)
                        || i.key_pressed(egui::Key::Q)
                    {
                        close = true;
                    }
                    scroll_y = i
                        .events
                        .iter()
                        .filter_map(|e| match e {
                            egui::Event::MouseWheel { delta, .. } => Some(delta.y),
                            _ => None,
                        })
                        .sum();
                });

                if scroll_y.abs() > 0.1 {
                    let factor = if scroll_y > 0.0 { 1.1 } else { 1.0 / 1.1 };
                    let min_s = (40.0 / base_size.x.min(base_size.y).max(1.0)).min(1.0);
                    new_scale = (new_scale * factor).clamp(min_s.max(0.15), 4.0);
                    pctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(base_size * new_scale));
                }

                let draw_size = base_size * new_scale;
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(egui::Color32::TRANSPARENT))
                    .show(ui, |ui| {
                        let rect = egui::Rect::from_min_size(ui.min_rect().min, draw_size);
                        let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                        ui.painter().image(
                            tex_id,
                            rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            egui::Color32::WHITE,
                        );
                        ui.painter().rect_stroke(
                            rect,
                            0.0,
                            egui::Stroke::new(
                                1.0,
                                egui::Color32::from_rgba_unmultiplied(0, 120, 212, 180),
                            ),
                            egui::StrokeKind::Inside,
                        );
                        if resp.drag_started() {
                            pctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                        if resp.secondary_clicked() || resp.double_clicked() {
                            close = true;
                        }
                        resp.on_hover_text(
                            "Drag to move · Scroll to resize · Right-click / Double-click / Q / Esc to close",
                        );
                    });

                if close {
                    to_remove.push(idx);
                }
            });
            pin.scale = new_scale;
        }

        for idx in to_remove.into_iter().rev() {
            self.pins.remove(idx);
        }

        if self.main_hidden_for_pins && self.pins.is_empty() {
            std::process::exit(0);
        }
    }

    fn trigger_update_check(&mut self, ctx: &egui::Context) {
        if matches!(self.update_status, UpdateStatus::Checking) {
            return;
        }
        self.update_status = UpdateStatus::Checking;
        self.update_rx = Some(updater::check_in_background(ctx.clone()));
    }

    fn poll_update(&mut self) {
        if let Some(rx) = &self.update_rx {
            match rx.try_recv() {
                Ok(status) => {
                    self.update_status = status;
                    self.update_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.update_status =
                        UpdateStatus::Error("Update check crashed unexpectedly".to_string());
                    self.update_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    fn show_settings_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut save_cfg = false;

        ui.label("Auto-save folder (used on Ctrl+C):");
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.save_dir_input);
            if ui.button("Browse").clicked() {
                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                    self.save_dir_input = folder.to_string_lossy().to_string();
                    self.cfg.save_dir = self.save_dir_input.clone();
                    save_cfg = true;
                }
            }
            if ui.button("Save").clicked() {
                self.cfg.save_dir = self.save_dir_input.trim().to_string();
                save_cfg = true;
            }
        });
        if ui.small_button("Reset to Downloads").clicked() {
            let dl = config::default_downloads_dir().to_string_lossy().to_string();
            self.save_dir_input = dl.clone();
            self.cfg.save_dir = dl;
            save_cfg = true;
        }

        ui.separator();

        ui.label("Global capture hotkey:");
        let mut apply_hotkey: Option<String> = None;
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.hotkey_input);
            if ui.button("Apply").clicked() {
                apply_hotkey = Some(self.hotkey_input.clone());
            }
        });
        ui.horizontal_wrapped(|ui| {
            for preset in HOTKEY_PRESETS {
                if ui.button(*preset).clicked() {
                    apply_hotkey = Some((*preset).to_string());
                }
            }
        });
        if let Some(target) = apply_hotkey {
            match parse_hotkey(&target) {
                Ok(_) => {
                    self.cfg.hotkey = target.trim().to_string();
                    self.hotkey_input = self.cfg.hotkey.clone();
                    self.hotkey_error = None;
                    save_cfg = true;
                }
                Err(err) => self.hotkey_error = Some(err),
            }
        }
        if let Some(err) = &self.hotkey_error {
            ui.colored_label(egui::Color32::LIGHT_RED, err);
        }

        ui.separator();

        if ui
            .checkbox(&mut self.cfg.start_with_windows, "Start with Windows")
            .changed()
        {
            match config::set_start_with_windows(self.cfg.start_with_windows) {
                Ok(()) => save_cfg = true,
                Err(e) => self.status = e,
            }
        }

        ui.separator();

        let mut check_updates = false;
        match &self.update_status {
            UpdateStatus::Idle => {
                ui.horizontal(|ui| {
                    ui.label(format!("Current: v{CURRENT_VERSION}"));
                    if ui.button("Check Updates").clicked() {
                        check_updates = true;
                    }
                });
            }
            UpdateStatus::Checking => {
                ui.label(format!(
                    "Current: v{CURRENT_VERSION} · Checking GitHub Releases..."
                ));
                ui.ctx().request_repaint();
            }
            UpdateStatus::UpToDate { latest } => {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        egui::Color32::from_rgb(52, 199, 89),
                        format!("Up to date · Current: v{CURRENT_VERSION} · Latest: v{latest}"),
                    );
                    if ui.button("Recheck").clicked() {
                        check_updates = true;
                    }
                });
            }
            UpdateStatus::Available { version, url } => {
                let url = url.clone();
                ui.horizontal(|ui| {
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 204, 0),
                        format!("Update available! Current: v{CURRENT_VERSION} → Latest: v{version}"),
                    );
                    if ui.button("Open Release").clicked() {
                        let _ = open::that(&url);
                    }
                });
            }
            UpdateStatus::Error(err) => {
                ui.label(format!("Current: v{CURRENT_VERSION}"));
                ui.colored_label(egui::Color32::LIGHT_RED, err);
                ui.horizontal(|ui| {
                    if ui.button("Retry").clicked() {
                        check_updates = true;
                    }
                    if ui.button("Releases").clicked() {
                        let _ = open::that(RELEASES_URL);
                    }
                });
            }
        }
        if check_updates {
            self.trigger_update_check(ctx);
        }

        if save_cfg {
            match config::save(&self.cfg) {
                Ok(()) => {
                    daemon::notify_daemon_reload_config();
                    self.status = "Saved".to_string();
                }
                Err(e) => self.status = format!("Save failed: {e}"),
            }
        }

        if !self.status.is_empty() {
            ui.small(&self.status);
        }
    }

    fn show_floating_toolbar(
        &mut self,
        ctx: &egui::Context,
        selection_screen: Option<egui::Rect>,
        is_full: bool,
        canvas_rect: egui::Rect,
    ) {
        let mut area = egui::Area::new(egui::Id::unique("floating_toolbar"));
        if !is_full {
            if let Some(sel_s) = selection_screen {
                const EST_W: f32 = 332.0;
                const EST_H: f32 = 34.0;
                let mut x = sel_s.center().x - EST_W * 0.5;
                x = x.clamp(
                    canvas_rect.min.x + 8.0,
                    (canvas_rect.max.x - EST_W - 8.0).max(canvas_rect.min.x + 8.0),
                );
                let mut y = sel_s.max.y + 8.0;
                if y + EST_H > canvas_rect.max.y - 8.0 {
                    y = (sel_s.min.y - EST_H - 8.0).max(canvas_rect.min.y + 8.0);
                }
                area = area.fixed_pos(egui::pos2(x, y));
            } else {
                area = area.anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 10.0));
            }
        } else {
            area = area.anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 10.0));
        }

        area.show(ctx, |ui| {
            ui.style_mut().visuals = egui::Visuals::dark();
            ui.spacing_mut().item_spacing = egui::vec2(5.0, 0.0);
            egui::Frame::new()
                .fill(egui::Color32::from_rgba_unmultiplied(24, 24, 28, 225))
                .stroke(egui::Stroke::new(1.0, egui::Color32::from_gray(70)))
                .corner_radius(999.0)
                .inner_margin(egui::Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        // Select (cursor arrow)
                        {
                            let active = self.tool == Tool::Select;
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(26.0, 22.0),
                                egui::Sense::click(),
                            );
                            let bg = if active {
                                egui::Color32::from_rgb(0, 120, 212)
                            } else if resp.hovered() {
                                egui::Color32::from_gray(52)
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            ui.painter().rect_filled(rect, 5.0, bg);
                            let c = rect.center();
                            let fg = if active {
                                egui::Color32::WHITE
                            } else {
                                egui::Color32::from_gray(220)
                            };
                            let arrow = vec![
                                c + egui::vec2(-4.0, -6.5),
                                c + egui::vec2(-4.0, 5.5),
                                c + egui::vec2(-0.8, 2.7),
                                c + egui::vec2(1.4, 6.8),
                                c + egui::vec2(3.1, 5.9),
                                c + egui::vec2(0.9, 1.9),
                                c + egui::vec2(4.7, 1.6),
                            ];
                            ui.painter()
                                .add(egui::Shape::convex_polygon(arrow, fg, egui::Stroke::NONE));
                            if resp.on_hover_text("Select (A)").clicked() {
                                self.tool = Tool::Select;
                            }
                        }

                        // Pen (angled pencil)
                        {
                            let active = self.tool == Tool::Pen;
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(26.0, 22.0),
                                egui::Sense::click(),
                            );
                            let bg = if active {
                                egui::Color32::from_rgb(0, 120, 212)
                            } else if resp.hovered() {
                                egui::Color32::from_gray(52)
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            ui.painter().rect_filled(rect, 5.0, bg);
                            let c = rect.center();
                            let fg = if active {
                                egui::Color32::WHITE
                            } else {
                                egui::Color32::from_gray(220)
                            };
                            let body = vec![
                                c + egui::vec2(3.5, -5.8),
                                c + egui::vec2(6.0, -3.3),
                                c + egui::vec2(-2.2, 4.9),
                                c + egui::vec2(-4.7, 2.4),
                            ];
                            ui.painter()
                                .add(egui::Shape::convex_polygon(body, fg, egui::Stroke::NONE));
                            let tip = vec![
                                c + egui::vec2(-4.7, 2.4),
                                c + egui::vec2(-2.2, 4.9),
                                c + egui::vec2(-6.2, 6.2),
                            ];
                            ui.painter()
                                .add(egui::Shape::convex_polygon(tip, fg, egui::Stroke::NONE));
                            let cut = if active {
                                egui::Color32::from_rgb(0, 120, 212)
                            } else {
                                egui::Color32::from_rgba_unmultiplied(24, 24, 28, 225)
                            };
                            ui.painter().line_segment(
                                [c + egui::vec2(2.0, -4.3), c + egui::vec2(4.5, -1.8)],
                                egui::Stroke::new(1.2, cut),
                            );
                            if resp.on_hover_text("Pen (S)").clicked() {
                                self.tool = Tool::Pen;
                            }
                        }

                        // Rectangle / Square
                        {
                            let active = self.tool == Tool::Rect;
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(26.0, 22.0),
                                egui::Sense::click(),
                            );
                            let bg = if active {
                                egui::Color32::from_rgb(0, 120, 212)
                            } else if resp.hovered() {
                                egui::Color32::from_gray(52)
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            ui.painter().rect_filled(rect, 5.0, bg);
                            let fg = if active {
                                egui::Color32::WHITE
                            } else {
                                egui::Color32::from_gray(220)
                            };
                            ui.painter().rect_stroke(
                                egui::Rect::from_center_size(rect.center(), egui::vec2(12.0, 10.0)),
                                1.5,
                                egui::Stroke::new(1.8, fg),
                                egui::StrokeKind::Inside,
                            );
                            if resp
                                .on_hover_text("Rectangle (D) · Hold Shift for square")
                                .clicked()
                            {
                                self.tool = Tool::Rect;
                            }
                        }

                        // Pin (thumbtack)
                        {
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(26.0, 22.0),
                                egui::Sense::click(),
                            );
                            let bg = if resp.hovered() {
                                egui::Color32::from_gray(52)
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            ui.painter().rect_filled(rect, 5.0, bg);
                            let c = rect.center();
                            let fg = egui::Color32::from_gray(220);
                            ui.painter().rect_filled(
                                egui::Rect::from_center_size(
                                    c + egui::vec2(0.0, -5.0),
                                    egui::vec2(9.0, 2.2),
                                ),
                                1.0,
                                fg,
                            );
                            ui.painter().rect_filled(
                                egui::Rect::from_center_size(
                                    c + egui::vec2(0.0, -1.5),
                                    egui::vec2(5.2, 5.0),
                                ),
                                0.8,
                                fg,
                            );
                            ui.painter().rect_filled(
                                egui::Rect::from_center_size(
                                    c + egui::vec2(0.0, 1.5),
                                    egui::vec2(10.5, 2.0),
                                ),
                                1.0,
                                fg,
                            );
                            ui.painter().line_segment(
                                [c + egui::vec2(0.0, 2.0), c + egui::vec2(0.0, 6.8)],
                                egui::Stroke::new(1.6, fg),
                            );
                            if resp.on_hover_text("Pin (F)").clicked() {
                                self.pin_selection(ctx);
                            }
                        }

                        ui.separator();

                        for &sw in COLOR_SWATCHES {
                            let c = egui::Color32::from_rgba_unmultiplied(
                                sw[0], sw[1], sw[2], sw[3],
                            );
                            let selected = self.cfg.pen_color == sw;
                            let (rect, resp) =
                                ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::click());
                            ui.painter().rect_filled(rect, 3.0, c);
                            if selected {
                                ui.painter().rect_stroke(
                                    rect.expand(1.5),
                                    4.0,
                                    egui::Stroke::new(1.5, egui::Color32::WHITE),
                                    egui::StrokeKind::Outside,
                                );
                            }
                            if resp.clicked() {
                                self.cfg.pen_color = sw;
                                if self.tool == Tool::Select {
                                    self.tool = Tool::Pen;
                                }
                                let _ = config::save(&self.cfg);
                            }
                        }

                        let mut color = egui::Color32::from_rgba_unmultiplied(
                            self.cfg.pen_color[0],
                            self.cfg.pen_color[1],
                            self.cfg.pen_color[2],
                            self.cfg.pen_color[3],
                        );
                        if ui.color_edit_button_srgba(&mut color).changed() {
                            self.cfg.pen_color = color.to_srgba_unmultiplied();
                            if self.tool == Tool::Select {
                                self.tool = Tool::Pen;
                            }
                            let _ = config::save(&self.cfg);
                        }

                        if ui
                            .add_sized(
                                [56.0, 16.0],
                                egui::Slider::new(&mut self.cfg.pen_width, 1.0..=24.0)
                                    .show_value(false)
                                    .step_by(0.5),
                            )
                            .changed()
                        {
                            let _ = config::save(&self.cfg);
                        }
                    });
                });
        });
    }
}

impl eframe::App for ShotRustApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_update();

        if self.is_settings_mode {
            if !ctx.egui_wants_keyboard_input()
                && ctx.input(|i| i.key_pressed(egui::Key::Escape))
            {
                std::process::exit(0);
            }
            egui::CentralPanel::default().show(ui, |ui| {
                self.show_settings_ui(ui, &ctx);
                ui.add_space(6.0);
                if ui.button("Close").clicked() {
                    std::process::exit(0);
                }
            });
            return;
        }

        if !self.bounds_applied {
            self.bounds_applied = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(self.capture_origin));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(self.capture_logical_size));
        }

        if !self.pins.is_empty() {
            self.show_pins(&ctx);
        }
        if self.main_hidden_for_pins {
            if !self.main_hide_sent {
                self.main_hide_sent = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            return;
        }

        // Keyboard shortcuts
        let (ctrl_a, ctrl_c, ctrl_z, key_a, key_s, key_d, key_f, key_esc, scroll_y) = ctx.input(|i| {
            let copy_event = i.events.iter().any(|e| matches!(e, egui::Event::Copy));
            let cmd = i.modifiers.ctrl || i.modifiers.command;
            (
                cmd && i.key_pressed(egui::Key::A),
                copy_event || (cmd && i.key_pressed(egui::Key::C)),
                cmd && i.key_pressed(egui::Key::Z),
                !cmd && i.key_pressed(egui::Key::A),
                !cmd && i.key_pressed(egui::Key::S),
                !cmd && i.key_pressed(egui::Key::D),
                !cmd && i.key_pressed(egui::Key::F),
                i.key_pressed(egui::Key::Escape),
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::MouseWheel { delta, .. } => Some(delta.y),
                        _ => None,
                    })
                    .sum::<f32>(),
            )
        });

        if scroll_y.abs() > 0.1 {
            let delta = if scroll_y > 0.0 { 0.5 } else { -0.5 };
            let next = (self.cfg.pen_width + delta).clamp(1.0, 24.0);
            if (next - self.cfg.pen_width).abs() > 0.01 {
                self.cfg.pen_width = next;
                let _ = config::save(&self.cfg);
            }
        }

        if ctrl_a {
            self.select_all();
        }
        if ctrl_c {
            self.copy_and_save();
        }
        if ctrl_z {
            self.annotations.pop();
        }
        if key_a {
            self.tool = Tool::Select;
        }
        if key_s {
            self.tool = Tool::Pen;
        }
        if key_d {
            self.tool = Tool::Rect;
        }
        if key_f {
            self.pin_selection(&ctx);
            return;
        }
        if key_esc {
            std::process::exit(0);
        }

        // Fullscreen canvas
        let mut toolbar_sel_screen: Option<egui::Rect> = None;
        let mut toolbar_is_full = false;
        let mut toolbar_canvas_rect = ctx.content_rect();

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(egui::Color32::BLACK))
            .show(ui, |ui| {
                let Some(tex) = &self.texture else {
                    return;
                };

                let canvas_rect = ui.max_rect();
                toolbar_canvas_rect = canvas_rect;
                let img_size = tex.resolution_vec2();
                let scale = (canvas_rect.width() / img_size.x)
                    .min(canvas_rect.height() / img_size.y);
                let draw_size = img_size * scale;
                let img_rect = egui::Rect::from_center_size(canvas_rect.center(), draw_size);

                let to_img = |p: egui::Pos2| -> egui::Pos2 {
                    egui::pos2(
                        ((p.x - img_rect.min.x) / scale).clamp(0.0, img_size.x),
                        ((p.y - img_rect.min.y) / scale).clamp(0.0, img_size.y),
                    )
                };
                let to_screen = |p: egui::Pos2| -> egui::Pos2 {
                    egui::pos2(img_rect.min.x + p.x * scale, img_rect.min.y + p.y * scale)
                };

                let response = ui.allocate_rect(canvas_rect, egui::Sense::drag());

                match self.tool {
                    Tool::Select => {
                        if response.drag_started() {
                            if let Some(pos) = response.interact_pointer_pos() {
                                let p = to_img(pos);
                                self.drag_start = Some(p);
                                self.selection = Some(egui::Rect::from_min_max(p, p));
                            }
                        } else if response.dragged() {
                            if let (Some(start), Some(pos)) =
                                (self.drag_start, response.interact_pointer_pos())
                            {
                                let cur = to_img(pos);
                                self.selection = Some(egui::Rect::from_two_pos(start, cur));
                            }
                        } else if response.drag_stopped() {
                            self.drag_start = None;
                            if let Some(sel) = self.selection {
                                if sel.width() < 2.0 || sel.height() < 2.0 {
                                    self.selection = None;
                                }
                            }
                        }
                    }
                    Tool::Pen => {
                        if response.drag_started() {
                            if let Some(pos) = response.interact_pointer_pos() {
                                self.active_annotation = Some(Annotation::Stroke {
                                    points: vec![to_img(pos)],
                                    color: self.cfg.pen_color,
                                    width: self.cfg.pen_width / scale.max(0.1),
                                });
                            }
                        } else if response.dragged() {
                            if let (Some(Annotation::Stroke { points, .. }), Some(pos)) =
                                (&mut self.active_annotation, response.interact_pointer_pos())
                            {
                                points.push(to_img(pos));
                            }
                        } else if response.drag_stopped() {
                            if let Some(ann) = self.active_annotation.take() {
                                self.annotations.push(ann);
                            }
                        }
                    }
                    Tool::Rect => {
                        let shift = ctx.input(|i| i.modifiers.shift);
                        if response.drag_started() {
                            if let Some(pos) = response.interact_pointer_pos() {
                                let p = to_img(pos);
                                self.shape_start = Some(p);
                                self.active_annotation = Some(Annotation::Rect {
                                    rect: egui::Rect::from_two_pos(p, p),
                                    color: self.cfg.pen_color,
                                    width: self.cfg.pen_width / scale.max(0.1),
                                });
                            }
                        } else if response.dragged() {
                            if let (Some(start), Some(pos)) =
                                (self.shape_start, response.interact_pointer_pos())
                            {
                                let mut cur = to_img(pos);
                                if shift {
                                    let dx = cur.x - start.x;
                                    let dy = cur.y - start.y;
                                    let side = dx.abs().max(dy.abs());
                                    cur.x = start.x + side * dx.signum();
                                    cur.y = start.y + side * dy.signum();
                                }
                                self.active_annotation = Some(Annotation::Rect {
                                    rect: egui::Rect::from_two_pos(start, cur),
                                    color: self.cfg.pen_color,
                                    width: self.cfg.pen_width / scale.max(0.1),
                                });
                            }
                        } else if response.drag_stopped() {
                            self.shape_start = None;
                            if let Some(ann) = self.active_annotation.take() {
                                if let Annotation::Rect { rect, .. } = ann {
                                    if rect.width() >= 2.0 && rect.height() >= 2.0 {
                                        self.annotations.push(ann);
                                    }
                                }
                            }
                        }
                    }
                }

                let painter = ui.painter_at(canvas_rect);
                painter.image(
                    tex.id(),
                    img_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );

                // Dim outside selection
                let dim = egui::Color32::from_rgba_unmultiplied(0, 0, 0, 196);
                if let Some(sel) = self.selection {
                    let s = egui::Rect::from_two_pos(to_screen(sel.min), to_screen(sel.max));
                    toolbar_sel_screen = Some(s);
                    toolbar_is_full =
                        sel.width() >= img_size.x - 1.0 && sel.height() >= img_size.y - 1.0;

                    painter.rect_filled(
                        egui::Rect::from_min_max(img_rect.min, egui::pos2(img_rect.max.x, s.min.y)),
                        0.0,
                        dim,
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(img_rect.min.x, s.max.y), img_rect.max),
                        0.0,
                        dim,
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(img_rect.min.x, s.min.y),
                            egui::pos2(s.min.x, s.max.y),
                        ),
                        0.0,
                        dim,
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(s.max.x, s.min.y),
                            egui::pos2(img_rect.max.x, s.max.y),
                        ),
                        0.0,
                        dim,
                    );

                    painter.rect_stroke(
                        s,
                        0.0,
                        egui::Stroke::new(2.0, egui::Color32::from_rgb(0, 120, 212)),
                        egui::StrokeKind::Outside,
                    );

                    let dim_text = format!(
                        "{} × {}",
                        sel.width().round() as u32,
                        sel.height().round() as u32
                    );
                    let badge_pos =
                        egui::pos2(s.min.x, (s.min.y - 22.0).max(img_rect.min.y + 4.0));
                    painter.text(
                        badge_pos,
                        egui::Align2::LEFT_TOP,
                        dim_text,
                        egui::FontId::proportional(13.0),
                        egui::Color32::WHITE,
                    );
                } else {
                    painter.rect_filled(
                        img_rect,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 141),
                    );
                }

                let draw_ann = |ann: &Annotation| match ann {
                    Annotation::Stroke {
                        points,
                        color,
                        width,
                    } => {
                        let c = egui::Color32::from_rgba_unmultiplied(
                            color[0], color[1], color[2], color[3],
                        );
                        let sw = (*width * scale).max(1.0);
                        if points.len() == 1 {
                            painter.circle_filled(to_screen(points[0]), sw * 0.5, c);
                        } else {
                            let pts: Vec<egui::Pos2> =
                                points.iter().map(|p| to_screen(*p)).collect();
                            painter.add(egui::Shape::line(pts, egui::Stroke::new(sw, c)));
                        }
                    }
                    Annotation::Rect { rect, color, width } => {
                        let c = egui::Color32::from_rgba_unmultiplied(
                            color[0], color[1], color[2], color[3],
                        );
                        let sw = (*width * scale).max(1.0);
                        let sr = egui::Rect::from_two_pos(to_screen(rect.min), to_screen(rect.max));
                        painter.rect_stroke(
                            sr,
                            0.0,
                            egui::Stroke::new(sw, c),
                            egui::StrokeKind::Middle,
                        );
                    }
                };
                for ann in &self.annotations {
                    draw_ann(ann);
                }
                if let Some(ann) = &self.active_annotation {
                    draw_ann(ann);
                }
            });

        if self.selection.is_some() && self.drag_start.is_none() {
            self.show_floating_toolbar(&ctx, toolbar_sel_screen, toolbar_is_full, toolbar_canvas_rect);
        }
    }
}
