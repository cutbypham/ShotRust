#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod updater;

use arboard::{Clipboard, ImageData};
use eframe::egui;
use global_hotkey::{
    hotkey::{Code, HotKey, Modifiers},
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
};
use image::{Rgba, RgbaImage};
use std::borrow::Cow;
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};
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

struct CaptureResult {
    image: RgbaImage,
    screen_count: usize,
    origin_x: i32,
    origin_y: i32,
    primary_scale: f32,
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
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("ShotRust v{CURRENT_VERSION}"))
        .with_decorations(false)
        .with_always_on_top()
        .with_visible(false)
        .with_position([-32000.0, -32000.0])
        .with_inner_size([1.0, 1.0]);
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
        Box::new(move |cc| Ok(Box::new(ShotRustApp::new(cc)))),
    )
}

fn capture_all_monitors() -> Result<CaptureResult, String> {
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
    if count == 1 {
        let (x, y, img) = captures.pop().unwrap();
        return Ok(CaptureResult {
            image: img,
            screen_count: 1,
            origin_x: x,
            origin_y: y,
            primary_scale,
        });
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
    // Civil date conversion (UTC) — good enough for unique, sortable filenames.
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

#[derive(Debug, Clone, Copy)]
enum TrayAction {
    Capture,
    Settings,
    CheckUpdates,
    Quit,
}

fn make_tray_icon() -> Option<Icon> {
    let size = 32_u32;
    let mut rgba = vec![0_u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let idx = ((y * size + x) * 4) as usize;
            // Rounded purple square background
            let dx = (x as i32 - 16).abs();
            let dy = (y as i32 - 16).abs();
            let inside = dx <= 13 && dy <= 13 && !(dx >= 12 && dy >= 12);
            if !inside {
                continue;
            }
            // White viewfinder corners + center dot
            let corner = ((dx >= 6 && dx <= 9) && (dy >= 8 && dy <= 9))
                || ((dy >= 6 && dy <= 9) && (dx >= 8 && dx <= 9));
            let center = (dx * dx + dy * dy) <= 10;
            if corner || center {
                rgba[idx] = 255;
                rgba[idx + 1] = 255;
                rgba[idx + 2] = 255;
                rgba[idx + 3] = 255;
            } else {
                rgba[idx] = 138;
                rgba[idx + 1] = 92;
                rgba[idx + 2] = 246;
                rgba[idx + 3] = 255;
            }
        }
    }
    Icon::from_rgba(rgba, size, size).ok()
}

struct PinnedShot {
    id: egui::ViewportId,
    texture: egui::TextureHandle,
    base_size: egui::Vec2,
    scale: f32,
    initial_pos: egui::Pos2,
}

struct ShotRustApp {
    image: Option<RgbaImage>,
    texture: Option<egui::TextureHandle>,
    status: String,

    // Selection in image-pixel coordinates
    selection: Option<egui::Rect>,
    drag_start: Option<egui::Pos2>,

    // Annotations in image-pixel coordinates
    tool: Tool,
    annotations: Vec<Annotation>,
    active_annotation: Option<Annotation>,
    shape_start: Option<egui::Pos2>,

    // Config & windows
    cfg: config::AppConfig,
    settings_open: bool,
    hotkey_input: String,
    hotkey_error: Option<String>,
    save_dir_input: String,

    // Global hotkey
    hotkey_manager: Option<GlobalHotKeyManager>,
    registered_hotkey: Option<HotKey>,
    active_hotkey_id: Arc<std::sync::atomic::AtomicU32>,
    hotkey_triggered: Arc<AtomicBool>,
    hidden: bool,
    hidden_cmd_sent: bool,

    // Capture metadata & pins
    capture_origin: egui::Pos2,
    capture_scale: f32,
    pins: Vec<PinnedShot>,
    next_pin_id: u64,

    // System tray
    _tray_icon: Option<TrayIcon>,
    tray_actions: Arc<Mutex<Vec<TrayAction>>>,

    // Updates
    update_status: UpdateStatus,
    update_rx: Option<Receiver<UpdateStatus>>,
}

impl ShotRustApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let cfg = config::load();
        let hotkey_input = cfg.hotkey.clone();
        let save_dir_input = cfg.save_dir.clone();
        let hotkey_manager = GlobalHotKeyManager::new().ok();

        let active_hotkey_id = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let hotkey_triggered = Arc::new(AtomicBool::new(false));
        {
            let ctx = cc.egui_ctx.clone();
            let id_ref = Arc::clone(&active_hotkey_id);
            let flag = Arc::clone(&hotkey_triggered);
            thread::spawn(move || {
                while let Ok(event) = GlobalHotKeyEvent::receiver().recv() {
                    let target = id_ref.load(Ordering::Relaxed);
                    if target != 0 && event.id == target && event.state == HotKeyState::Pressed {
                        flag.store(true, Ordering::Release);
                        ctx.request_repaint();
                    }
                }
            });
        }

        // System tray icon & right-click menu
        let tray_actions = Arc::new(Mutex::new(Vec::<TrayAction>::new()));
        let mut _tray_icon = None;
        let menu = Menu::new();
        let capture_label = format!("Capture All Screens ({})", cfg.hotkey);
        let item_capture = MenuItem::new(&capture_label, true, None);
        let item_settings = MenuItem::new("Settings", true, None);
        let item_updates = MenuItem::new("Check Updates", true, None);
        let item_quit = MenuItem::new("Quit", true, None);
        let id_capture: MenuId = item_capture.id().clone();
        let id_settings: MenuId = item_settings.id().clone();
        let id_updates: MenuId = item_updates.id().clone();
        let id_quit: MenuId = item_quit.id().clone();

        let _ = menu.append(&item_capture);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&MenuItem::new("A · Select   S · Pen   D · Rect   F · Pin", false, None));
        let _ = menu.append(&MenuItem::new("Shift+Drag · Square   Scroll · Thickness", false, None));
        let _ = menu.append(&MenuItem::new("Ctrl+A · All   Ctrl+C · Copy+Save", false, None));
        let _ = menu.append(&MenuItem::new("Ctrl+Z · Undo   Esc · Hide", false, None));
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_settings);
        let _ = menu.append(&item_updates);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_quit);

        if let Some(icon) = make_tray_icon() {
            _tray_icon = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip(format!("ShotRust v{CURRENT_VERSION}"))
                .with_icon(icon)
                .build()
                .ok();
        }

        {
            let ctx = cc.egui_ctx.clone();
            let q = Arc::clone(&tray_actions);
            thread::spawn(move || {
                while let Ok(event) = MenuEvent::receiver().recv() {
                    let action = if event.id == id_capture {
                        Some(TrayAction::Capture)
                    } else if event.id == id_settings {
                        Some(TrayAction::Settings)
                    } else if event.id == id_updates {
                        Some(TrayAction::CheckUpdates)
                    } else if event.id == id_quit {
                        Some(TrayAction::Quit)
                    } else {
                        None
                    };
                    if let Some(a) = action {
                        if let Ok(mut queue) = q.lock() {
                            queue.push(a);
                        }
                        ctx.request_repaint();
                    }
                }
            });
        }

        {
            let ctx = cc.egui_ctx.clone();
            let q = Arc::clone(&tray_actions);
            thread::spawn(move || {
                while let Ok(event) = TrayIconEvent::receiver().recv() {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        if let Ok(mut queue) = q.lock() {
                            queue.push(TrayAction::Capture);
                        }
                        ctx.request_repaint();
                    }
                }
            });
        }

        let mut app = Self {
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
            settings_open: false,
            hotkey_input,
            hotkey_error: None,
            save_dir_input,
            hotkey_manager,
            registered_hotkey: None,
            active_hotkey_id,
            hotkey_triggered,
            hidden: true,
            hidden_cmd_sent: false,
            capture_origin: egui::pos2(120.0, 120.0),
            capture_scale: 1.0,
            pins: Vec::new(),
            next_pin_id: 1,
            _tray_icon,
            tray_actions,
            update_status: UpdateStatus::Idle,
            update_rx: None,
        };

        let initial_key = app.cfg.hotkey.clone();
        if let Err(err) = app.apply_hotkey(&initial_key, false) {
            app.hotkey_error = Some(err.clone());
            app.status = format!("Hotkey warning: {err}");
        }
        if app.cfg.start_with_windows {
            let _ = config::set_start_with_windows(true);
        }
        cc.egui_ctx
            .send_viewport_cmd(egui::ViewportCommand::Visible(false));

        app
    }

    fn set_capture(&mut self, ctx: &egui::Context, cap: CaptureResult) {
        let img = cap.image;
        let size = [img.width() as usize, img.height() as usize];
        let color_image = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
        self.texture = Some(ctx.load_texture("screenshot", color_image, egui::TextureOptions::LINEAR));
        let label = if cap.screen_count == 1 {
            "screen"
        } else {
            "screens"
        };
        self.status = format!(
            "Drag to select · Ctrl+A all · A pen · Ctrl+C copy+save ({} {} {}x{})",
            cap.screen_count,
            label,
            img.width(),
            img.height()
        );
        self.image = Some(img);
        self.selection = None;
        self.drag_start = None;
        self.annotations.clear();
        self.active_annotation = None;
        self.shape_start = None;
        self.tool = Tool::Select;

        let scale = cap.primary_scale.max(0.5);
        self.capture_origin = egui::pos2(cap.origin_x as f32 / scale, cap.origin_y as f32 / scale);
        self.capture_scale = scale;
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(self.capture_origin));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
            size[0] as f32 / scale,
            size[1] as f32 / scale,
        )));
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
        self.hide_to_background(ctx);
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
                        // Subtle 1px border so white screenshots still stand out
                        ui.painter().rect_stroke(
                            rect,
                            0.0,
                            egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(138, 92, 246, 180)),
                            egui::StrokeKind::Inside,
                        );
                        if resp.drag_started() {
                            pctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                        if resp.secondary_clicked() || resp.double_clicked() {
                            close = true;
                        }
                        resp.on_hover_text("Drag to move · Scroll to resize · Right-click / Double-click / Q / Esc to close");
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
    }

    fn select_all(&mut self) {
        if let Some(img) = &self.image {
            self.selection = Some(egui::Rect::from_min_max(
                egui::pos2(0.0, 0.0),
                egui::pos2(img.width() as f32, img.height() as f32),
            ));
            self.status = format!("Selected all ({}x{})", img.width(), img.height());
        }
    }

    fn copy_and_save(&mut self, ctx: &egui::Context) -> bool {
        let Some(base) = &self.image else {
            self.status = "No image to copy".to_string();
            return false;
        };

        let result = render_annotated_crop(base, &self.annotations, self.selection);

        // 1. Copy to clipboard
        let copy_ok;
        let copy_msg = match Clipboard::new() {
            Ok(mut clipboard) => {
                let data = ImageData {
                    width: result.width() as usize,
                    height: result.height() as usize,
                    bytes: Cow::Borrowed(result.as_raw()),
                };
                match clipboard.set_image(data) {
                    Ok(()) => {
                        copy_ok = true;
                        "Copied".to_string()
                    }
                    Err(e) => {
                        copy_ok = false;
                        format!("Copy err: {e}")
                    }
                }
            }
            Err(e) => {
                copy_ok = false;
                format!("Clipboard err: {e}")
            }
        };

        // 2. Auto-save to configured folder (default: Downloads), no prompt!
        let dir = if self.cfg.save_dir.trim().is_empty() {
            config::default_downloads_dir()
        } else {
            PathBuf::from(self.cfg.save_dir.trim())
        };
        let save_msg = match fs::create_dir_all(&dir) {
            Ok(()) => {
                let path = dir.join(unix_secs_to_filename());
                match result.save(&path) {
                    Ok(()) => format!("Saved {}", path.display()),
                    Err(e) => format!("Save err: {e}"),
                }
            }
            Err(e) => format!("Dir err: {e}"),
        };

        self.status = format!("{copy_msg} · {save_msg}");
        if copy_ok {
            self.hide_to_background(ctx);
        }
        copy_ok
    }

    fn hide_to_background(&mut self, ctx: &egui::Context) {
        self.hidden = true;
        self.hidden_cmd_sent = false;
        self.settings_open = false;
        self.drag_start = None;
        self.active_annotation = None;
        self.shape_start = None;
        self.selection = None;
        self.annotations.clear();
        self.image = None;
        self.texture = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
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
            return Err(format!(
                "Could not register '{spec}': {e} (disable Snipping Tool PrintScreen or pick another key)"
            ));
        }

        self.registered_hotkey = Some(new_hotkey);
        self.active_hotkey_id.store(new_hotkey.id(), Ordering::Relaxed);
        self.cfg.hotkey = spec.trim().to_string();
        self.hotkey_input = self.cfg.hotkey.clone();
        self.hotkey_error = None;

        if persist {
            match config::save(&self.cfg) {
                Ok(()) => self.status = format!("Hotkey set to {}", self.cfg.hotkey),
                Err(e) => self.status = format!("Hotkey active (save failed: {e})"),
            }
        }
        Ok(())
    }

    fn poll_tray_actions(&mut self, ctx: &egui::Context) {
        let actions: Vec<TrayAction> = match self.tray_actions.lock() {
            Ok(mut q) => q.drain(..).collect(),
            Err(_) => return,
        };

        for action in actions {
            match action {
                TrayAction::Capture => match capture_all_monitors() {
                    Ok(cap) => {
                        self.hidden = false;
                        self.hidden_cmd_sent = false;
                        self.settings_open = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                            egui::WindowLevel::AlwaysOnTop,
                        ));
                        self.set_capture(ctx, cap);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    Err(err) => self.status = err,
                },
                TrayAction::Settings => {
                    self.open_settings_window(ctx);
                }
                TrayAction::CheckUpdates => {
                    self.trigger_update_check(ctx);
                    self.open_settings_window(ctx);
                }
                TrayAction::Quit => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn open_settings_window(&mut self, ctx: &egui::Context) {
        self.hidden = false;
        self.hidden_cmd_sent = false;
        self.settings_open = true;
        if self.texture.is_none() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::Normal,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(460.0, 290.0)));
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(200.0, 160.0)));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn poll_hotkey(&mut self, ctx: &egui::Context) {
        let triggered = self.hotkey_triggered.swap(false, Ordering::AcqRel);
        if triggered {
            match capture_all_monitors() {
                Ok(cap) => {
                    self.hidden = false;
                    self.hidden_cmd_sent = false;
                    self.settings_open = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::AlwaysOnTop,
                    ));
                    self.set_capture(ctx, cap);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                Err(err) => self.status = err,
            }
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
        let mut apply_hotkey: Option<String> = None;
        let mut save_cfg = false;

        ui.label("Auto-save folder (used on Ctrl+C / Copy):");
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
        if let Some(err) = &self.hotkey_error {
            ui.colored_label(egui::Color32::LIGHT_RED, err);
        }

        ui.separator();

        if ui
            .checkbox(&mut self.cfg.start_with_windows, "Start with Windows")
            .changed()
        {
            match config::set_start_with_windows(self.cfg.start_with_windows) {
                Ok(()) => {
                    save_cfg = true;
                    self.status = if self.cfg.start_with_windows {
                        "Start with Windows enabled".to_string()
                    } else {
                        "Start with Windows disabled".to_string()
                    };
                }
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
                ui.label(format!("Current: v{CURRENT_VERSION} · Checking GitHub Releases..."));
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
                Ok(()) => self.status = format!("Save folder set to {}", self.cfg.save_dir),
                Err(e) => self.status = format!("Config save failed: {e}"),
            }
        }
        if let Some(target) = apply_hotkey {
            if let Err(err) = self.apply_hotkey(&target, true) {
                self.hotkey_error = Some(err);
            }
        }
    }

    fn show_settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.settings_open;
        egui::Window::new(format!("ShotRust v{CURRENT_VERSION} Settings"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                self.show_settings_ui(ui, ctx);
            });
        self.settings_open = open;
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
                x = x.clamp(canvas_rect.min.x + 8.0, (canvas_rect.max.x - EST_W - 8.0).max(canvas_rect.min.x + 8.0));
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
                            // Select (cursor arrow) icon button
                            {
                                let active = self.tool == Tool::Select;
                                let (rect, resp) = ui.allocate_exact_size(
                                    egui::vec2(26.0, 22.0),
                                    egui::Sense::click(),
                                );
                                let bg = if active {
                                    egui::Color32::from_rgb(138, 92, 246)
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
                                ui.painter().add(egui::Shape::convex_polygon(
                                    arrow,
                                    fg,
                                    egui::Stroke::NONE,
                                ));
                                if resp.on_hover_text("Select (A)").clicked() {
                                    self.tool = Tool::Select;
                                }
                            }

                            // Pen (angled pencil) icon button
                            {
                                let active = self.tool == Tool::Pen;
                                let (rect, resp) = ui.allocate_exact_size(
                                    egui::vec2(26.0, 22.0),
                                    egui::Sense::click(),
                                );
                                let bg = if active {
                                    egui::Color32::from_rgb(138, 92, 246)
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
                                let stroke = egui::Stroke::new(1.7, fg);
                                // Pencil body diagonal from top-right to bottom-left
                                let body = vec![
                                    c + egui::vec2(3.5, -5.8),
                                    c + egui::vec2(6.0, -3.3),
                                    c + egui::vec2(-2.2, 4.9),
                                    c + egui::vec2(-4.7, 2.4),
                                ];
                                ui.painter().add(egui::Shape::convex_polygon(
                                    body,
                                    fg,
                                    egui::Stroke::NONE,
                                ));
                                // Tip triangle
                                let tip = vec![
                                    c + egui::vec2(-4.7, 2.4),
                                    c + egui::vec2(-2.2, 4.9),
                                    c + egui::vec2(-6.2, 6.2),
                                ];
                                ui.painter().add(egui::Shape::convex_polygon(
                                    tip,
                                    fg,
                                    egui::Stroke::NONE,
                                ));
                                // Small separator notch near eraser end
                                let cut = if active {
                                    egui::Color32::from_rgb(138, 92, 246)
                                } else {
                                    egui::Color32::from_rgba_unmultiplied(24, 24, 28, 225)
                                };
                                ui.painter().line_segment(
                                    [c + egui::vec2(2.0, -4.3), c + egui::vec2(4.5, -1.8)],
                                    egui::Stroke::new(1.2, cut),
                                );
                                let _ = stroke;
                                if resp.on_hover_text("Pen (S)").clicked() {
                                    self.tool = Tool::Pen;
                                }
                            }

                            // Rectangle / Square icon button
                            {
                                let active = self.tool == Tool::Rect;
                                let (rect, resp) = ui.allocate_exact_size(
                                    egui::vec2(26.0, 22.0),
                                    egui::Sense::click(),
                                );
                                let bg = if active {
                                    egui::Color32::from_rgb(138, 92, 246)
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
                                    egui::Rect::from_center_size(
                                        rect.center(),
                                        egui::vec2(12.0, 10.0),
                                    ),
                                    1.5,
                                    egui::Stroke::new(1.8, fg),
                                    egui::StrokeKind::Inside,
                                );
                                if resp.on_hover_text("Rectangle (D) · Hold Shift for square").clicked() {
                                    self.tool = Tool::Rect;
                                }
                            }

                            // Pin (thumbtack) icon button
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
                                // Pin head (top horizontal bar)
                                ui.painter().rect_filled(
                                    egui::Rect::from_center_size(
                                        c + egui::vec2(0.0, -5.0),
                                        egui::vec2(9.0, 2.2),
                                    ),
                                    1.0,
                                    fg,
                                );
                                // Pin collar (body)
                                ui.painter().rect_filled(
                                    egui::Rect::from_center_size(
                                        c + egui::vec2(0.0, -1.5),
                                        egui::vec2(5.2, 5.0),
                                    ),
                                    0.8,
                                    fg,
                                );
                                // Pin base brim
                                ui.painter().rect_filled(
                                    egui::Rect::from_center_size(
                                        c + egui::vec2(0.0, 1.5),
                                        egui::vec2(10.5, 2.0),
                                    ),
                                    1.0,
                                    fg,
                                );
                                // Needle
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
                                let (rect, resp) = ui.allocate_exact_size(
                                    egui::vec2(14.0, 14.0),
                                    egui::Sense::click(),
                                );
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
                                    self.tool = Tool::Pen;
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
                                self.tool = Tool::Pen;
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
        self.poll_tray_actions(&ctx);
        self.poll_hotkey(&ctx);
        self.poll_update();
        if !self.pins.is_empty() {
            self.show_pins(&ctx);
        }
        if self.hidden {
            if !self.hidden_cmd_sent {
                self.hidden_cmd_sent = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(100));

        // Standalone compact settings window when no screenshot is active
        if self.settings_open && self.texture.is_none() {
            let mut close_to_tray = false;
            ctx.input(|i| {
                if i.viewport().close_requested() {
                    close_to_tray = true;
                }
            });
            if close_to_tray {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.hide_to_background(&ctx);
                return;
            }
            if !ctx.egui_wants_keyboard_input()
                && ctx.input(|i| i.key_pressed(egui::Key::Escape))
            {
                self.hide_to_background(&ctx);
                return;
            }
            egui::CentralPanel::default().show(ui, |ui| {
                self.show_settings_ui(ui, &ctx);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Close").clicked() {
                        self.hide_to_background(&ctx);
                    }
                    if ui.button("Quit ShotRust").clicked() {
                        std::process::exit(0);
                    }
                });
            });
            return;
        }

        // Keyboard shortcuts (ignore when typing inside Settings)
        if !ctx.egui_wants_keyboard_input() {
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
                self.copy_and_save(&ctx);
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
                if self.settings_open {
                    self.settings_open = false;
                } else {
                    self.hide_to_background(&ctx);
                }
            }
        }

        // Fullscreen canvas (no margins)
        let mut toolbar_sel_screen: Option<egui::Rect> = None;
        let mut toolbar_is_full = false;
        let mut toolbar_canvas_rect = ctx.content_rect();

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(egui::Color32::BLACK))
            .show(ui, |ui| {
                let Some(tex) = &self.texture else {
                    ui.centered_and_justified(|ui| {
                        ui.label("No screenshot loaded.");
                    });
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

                // Pointer interactions (disabled when settings window is open)
                if !self.settings_open {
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
                                    } else {
                                        self.status = format!(
                                            "Selected {}x{} · Ctrl+C copy+save · A pen",
                                            sel.width().round() as u32,
                                            sel.height().round() as u32
                                        );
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
                }

                let painter = ui.painter_at(canvas_rect);

                // Draw base screenshot
                painter.image(
                    tex.id(),
                    img_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );

                // Dim outside selection (Flameshot style)
                let dim = egui::Color32::from_rgba_unmultiplied(0, 0, 0, 196);
                if let Some(sel) = self.selection {
                    let s = egui::Rect::from_two_pos(to_screen(sel.min), to_screen(sel.max));
                    toolbar_sel_screen = Some(s);
                    toolbar_is_full = sel.width() >= img_size.x - 1.0 && sel.height() >= img_size.y - 1.0;
                    // Top
                    painter.rect_filled(
                        egui::Rect::from_min_max(img_rect.min, egui::pos2(img_rect.max.x, s.min.y)),
                        0.0,
                        dim,
                    );
                    // Bottom
                    painter.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(img_rect.min.x, s.max.y), img_rect.max),
                        0.0,
                        dim,
                    );
                    // Left
                    painter.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(img_rect.min.x, s.min.y), egui::pos2(s.min.x, s.max.y)),
                        0.0,
                        dim,
                    );
                    // Right
                    painter.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(s.max.x, s.min.y), egui::pos2(img_rect.max.x, s.max.y)),
                        0.0,
                        dim,
                    );

                    // Selection border
                    painter.rect_stroke(
                        s,
                        0.0,
                        egui::Stroke::new(2.0, egui::Color32::from_rgb(138, 92, 246)),
                        egui::StrokeKind::Outside,
                    );

                    // Size badge
                    let dim_text = format!(
                        "{} × {}",
                        sel.width().round() as u32,
                        sel.height().round() as u32
                    );
                    let badge_pos = egui::pos2(s.min.x, (s.min.y - 22.0).max(img_rect.min.y + 4.0));
                    painter.text(
                        badge_pos,
                        egui::Align2::LEFT_TOP,
                        dim_text,
                        egui::FontId::proportional(13.0),
                        egui::Color32::WHITE,
                    );
                } else {
                    painter.rect_filled(img_rect, 0.0, egui::Color32::from_rgba_unmultiplied(0, 0, 0, 141));
                }

                // Draw committed + active annotations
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

        if self.settings_open {
            self.show_settings_window(&ctx);
        }
    }
}
