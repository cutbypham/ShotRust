use crate::config;
use crate::shm;
use crate::updater::CURRENT_VERSION;
use crate::{capture_all_monitors, make_tray_icon, parse_hotkey};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetMessageW,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, TranslateMessage,
    MSG, WM_APP, WNDCLASSW,
};

const MSG_WND_CLASS: &str = "ShotRustDaemonMsgWnd";
const MUTEX_NAME: &str = "Local\\ShotRustDaemonMutex";
const RELOAD_MSG_NAME: &str = "ShotRustReloadConfig";

const WM_SHOTRUST_CAPTURE: u32 = WM_APP + 1;
const WM_SHOTRUST_SETTINGS: u32 = WM_APP + 2;
const WM_SHOTRUST_CHECK_UPDATES: u32 = WM_APP + 3;
const WM_SHOTRUST_QUIT: u32 = WM_APP + 4;

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn notify_daemon_reload_config() {
    let class_w = to_wide(MSG_WND_CLASS);
    let msg_w = to_wide(RELOAD_MSG_NAME);
    unsafe {
        let hwnd = FindWindowW(class_w.as_ptr(), ptr::null());
        if !hwnd.is_null() {
            let wm = RegisterWindowMessageW(msg_w.as_ptr());
            if wm != 0 {
                PostMessageW(hwnd, wm, 0, 0);
            }
        }
    }
}

unsafe extern "system" fn daemon_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_msg_window() -> Result<HWND, String> {
    let class_w = to_wide(MSG_WND_CLASS);
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(daemon_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: ptr::null_mut(),
        hIcon: ptr::null_mut(),
        hCursor: ptr::null_mut(),
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_w.as_ptr(),
    };
    unsafe {
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            0,
            class_w.as_ptr(),
            class_w.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
        );
        if hwnd.is_null() {
            return Err("CreateWindowExW failed".to_string());
        }
        Ok(hwnd)
    }
}

fn build_menu(hotkey: &str) -> (Menu, MenuItem, MenuId, MenuId, MenuId, MenuId) {
    let menu = Menu::new();
    let capture_label = format!("Capture All Screens ({hotkey})");
    let item_capture = MenuItem::new(&capture_label, true, None);
    let item_settings = MenuItem::new("Settings", true, None);
    let item_updates = MenuItem::new("Check Updates", true, None);
    let item_quit = MenuItem::new("Quit", true, None);

    let id_capture = item_capture.id().clone();
    let id_settings = item_settings.id().clone();
    let id_updates = item_updates.id().clone();
    let id_quit = item_quit.id().clone();

    let _ = menu.append(&item_capture);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&MenuItem::new("A · Select   S · Pen   D · Rect   F · Pin", false, None));
    let _ = menu.append(&MenuItem::new("Shift+Drag · Square   Scroll · Thickness", false, None));
    let _ = menu.append(&MenuItem::new("Ctrl+A · All   Ctrl+C · Copy+Save", false, None));
    let _ = menu.append(&MenuItem::new("Ctrl+Z · Undo   Q / Esc · Close", false, None));
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&item_settings);
    let _ = menu.append(&item_updates);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&item_quit);

    (menu, item_capture, id_capture, id_settings, id_updates, id_quit)
}

fn spawn_capture(seq: &AtomicU64) {
    let cap = match capture_all_monitors() {
        Ok(c) => c,
        Err(_) => return,
    };

    let n = seq.fetch_add(1, Ordering::Relaxed);
    let shm_name = format!("Local\\ShotRust_{}_{}", std::process::id(), n);
    let mapping = match shm::write_capture(&shm_name, &cap) {
        Ok(m) => m,
        Err(_) => return,
    };
    let ack_event = match shm::create_ack_event(&shm_name) {
        Ok(e) => e,
        Err(_) => return,
    };

    let Ok(exe) = std::env::current_exe() else {
        return;
    };

    if Command::new(exe)
        .args(["--capture", &shm_name])
        .spawn()
        .is_ok()
    {
        thread::spawn(move || {
            shm::wait_ack_and_drop(mapping, ack_event, 5_000);
        });
    }
}

fn spawn_mode(flag: &str) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe).arg(flag).spawn();
    }
}

pub fn run() {
    // Ensure single daemon instance
    let mutex_w = to_wide(MUTEX_NAME);
    let mutex = unsafe { CreateMutexW(ptr::null(), 1, mutex_w.as_ptr()) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if !mutex.is_null() {
            unsafe {
                CloseHandle(mutex);
            }
        }
        return;
    }

    let hwnd = match create_msg_window() {
        Ok(h) => h,
        Err(_) => {
            if !mutex.is_null() {
                unsafe {
                    CloseHandle(mutex);
                }
            }
            return;
        }
    };
    let hwnd_usize = hwnd as usize;
    let wm_reload = unsafe { RegisterWindowMessageW(to_wide(RELOAD_MSG_NAME).as_ptr()) };

    let mut cfg = config::load();
    if cfg.start_with_windows {
        let _ = config::set_start_with_windows(true);
    }

    let hotkey_manager = GlobalHotKeyManager::new().ok();
    let mut registered_hotkey = None;
    let active_hotkey_id = Arc::new(AtomicU32::new(0));
    if let (Some(mgr), Ok(hk)) = (&hotkey_manager, parse_hotkey(&cfg.hotkey)) {
        if mgr.register(hk).is_ok() {
            active_hotkey_id.store(hk.id(), Ordering::Relaxed);
            registered_hotkey = Some(hk);
        }
    }

    let (menu, item_capture, id_capture, id_settings, id_updates, id_quit) =
        build_menu(&cfg.hotkey);

    let _tray_icon = make_tray_icon().and_then(|icon| {
        TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(format!("ShotRust v{CURRENT_VERSION}"))
            .with_icon(icon)
            .build()
            .ok()
    });

    // Forward global hotkey events to Win32 message loop (0% CPU while idle)
    {
        let id_ref = Arc::clone(&active_hotkey_id);
        thread::spawn(move || {
            while let Ok(event) = GlobalHotKeyEvent::receiver().recv() {
                let target = id_ref.load(Ordering::Relaxed);
                if target != 0 && event.id == target && event.state == HotKeyState::Pressed {
                    unsafe {
                        PostMessageW(hwnd_usize as HWND, WM_SHOTRUST_CAPTURE, 0, 0);
                    }
                }
            }
        });
    }

    // Forward tray menu events
    {
        thread::spawn(move || {
            while let Ok(event) = MenuEvent::receiver().recv() {
                let msg = if event.id == id_capture {
                    Some(WM_SHOTRUST_CAPTURE)
                } else if event.id == id_settings {
                    Some(WM_SHOTRUST_SETTINGS)
                } else if event.id == id_updates {
                    Some(WM_SHOTRUST_CHECK_UPDATES)
                } else if event.id == id_quit {
                    Some(WM_SHOTRUST_QUIT)
                } else {
                    None
                };
                if let Some(m) = msg {
                    unsafe {
                        PostMessageW(hwnd_usize as HWND, m, 0, 0);
                    }
                }
            }
        });
    }

    // Forward tray left-click to capture
    {
        thread::spawn(move || {
            while let Ok(event) = TrayIconEvent::receiver().recv() {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    unsafe {
                        PostMessageW(hwnd_usize as HWND, WM_SHOTRUST_CAPTURE, 0, 0);
                    }
                }
            }
        });
    }

    let capture_seq = AtomicU64::new(1);
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let ret = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
        if ret <= 0 {
            break;
        }
        if msg.message == WM_SHOTRUST_CAPTURE {
            spawn_capture(&capture_seq);
        } else if msg.message == WM_SHOTRUST_SETTINGS {
            spawn_mode("--settings");
        } else if msg.message == WM_SHOTRUST_CHECK_UPDATES {
            spawn_mode("--check-updates");
        } else if msg.message == WM_SHOTRUST_QUIT {
            unsafe {
                PostQuitMessage(0);
            }
        } else if wm_reload != 0 && msg.message == wm_reload {
            cfg = config::load();
            if let Some(mgr) = &hotkey_manager {
                if let Some(old) = registered_hotkey.take() {
                    let _ = mgr.unregister(old);
                }
                if let Ok(hk) = parse_hotkey(&cfg.hotkey) {
                    if mgr.register(hk).is_ok() {
                        active_hotkey_id.store(hk.id(), Ordering::Relaxed);
                        registered_hotkey = Some(hk);
                    }
                } else {
                    active_hotkey_id.store(0, Ordering::Relaxed);
                }
            }
            item_capture.set_text(format!("Capture All Screens ({})", cfg.hotkey));
        } else {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    drop(_tray_icon);
    unsafe {
        DestroyWindow(hwnd);
        if !mutex.is_null() {
            CloseHandle(mutex);
        }
    }
}
