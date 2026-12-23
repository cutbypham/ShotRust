use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const DEFAULT_HOTKEY: &str = "PrintScreen";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub hotkey: String,
    pub save_dir: String,
    pub pen_color: [u8; 4],
    pub pen_width: f32,
    pub start_with_windows: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            hotkey: DEFAULT_HOTKEY.to_string(),
            save_dir: default_downloads_dir()
                .to_string_lossy()
                .to_string(),
            pen_color: [255, 59, 48, 255], // red
            pen_width: 3.5,
            start_with_windows: true,
        }
    }
}

pub fn set_start_with_windows(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        const VALUE_NAME: &str = "ShotRust";
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let status = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("Failed to get exe path: {e}"))?;
            let value = format!("\"{}\"", exe.display());
            Command::new("reg")
                .args(["add", RUN_KEY, "/v", VALUE_NAME, "/t", "REG_SZ", "/d", &value, "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map_err(|e| format!("Failed to update startup key: {e}"))?
        } else {
            Command::new("reg")
                .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map_err(|e| format!("Failed to remove startup key: {e}"))?
        };

        if !status.success() && enabled {
            return Err("Could not enable Start with Windows".to_string());
        }
    }
    Ok(())
}

pub fn default_downloads_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let base = PathBuf::from(profile);
        let dl = base.join("Downloads");
        if dl.exists() {
            return dl;
        }
        return base;
    }
    PathBuf::from(".")
}

fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(base).join("ShotRust").join("config.json"))
}

pub fn load() -> AppConfig {
    let Some(path) = config_path() else {
        return AppConfig::default();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return AppConfig::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save(config: &AppConfig) -> Result<(), String> {
    let Some(path) = config_path() else {
        return Err("APPDATA not set".to_string());
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(config)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    fs::write(&path, json).map_err(|e| format!("Failed to write config: {e}"))
}
