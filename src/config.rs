use serde::{Deserialize, Serialize};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct HotkeyCfg {
    pub win: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: u32,
}

impl Default for HotkeyCfg {
    fn default() -> Self {
        Self { win: true, ctrl: false, alt: false, shift: true, vk: 0x53 } // Win+Shift+S
    }
}

impl HotkeyCfg {
    pub fn quick_default() -> Self {
        Self { win: false, ctrl: false, alt: false, shift: false, vk: 0x2C } // PrintScreen
    }

    pub fn from_vk_mods(vk: u32, mods: u32) -> Self {
        Self {
            win: mods & 1 != 0,
            ctrl: mods & 2 != 0,
            alt: mods & 4 != 0,
            shift: mods & 8 != 0,
            vk,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub hotkey: HotkeyCfg,
    pub quick_hotkey: HotkeyCfg,
    pub settings_hotkey: HotkeyCfg,
    pub hidden_buttons: Vec<String>,
    pub always_visible: bool,
    pub fixed_top_center: bool,
    pub last_tool: i32,
    pub color: [u8; 4],
    pub recent_colors: Vec<[u8; 4]>,
    pub brush_size: f32,
    pub shape_tool: i32,
    pub shape_dash: f32,
    pub arrow_double: bool,
    pub blur_mode: i32,
    pub blur_radius: f32,
    pub text_font: String,
    pub text_bold: bool,
    pub text_italic: bool,
    pub text_underline: bool,
    pub text_strike: bool,
    pub text_size: f32,
    pub ui_scale: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: HotkeyCfg::default(),
            quick_hotkey: HotkeyCfg::quick_default(),
            settings_hotkey: HotkeyCfg { win: true, ctrl: false, alt: false, shift: true, vk: 0x4F }, // Win+Shift+O
            hidden_buttons: Vec::new(),
            always_visible: false,
            fixed_top_center: false,
            last_tool: 0,
            color: [255, 59, 48, 255],
            recent_colors: Vec::new(),
            brush_size: 4.0,
            shape_tool: 1,
            shape_dash: 0.0,
            arrow_double: false,
            blur_mode: 0,
            blur_radius: 20.0,
            text_font: "Segoe UI".to_string(),
            text_bold: false,
            text_italic: false,
            text_underline: false,
            text_strike: false,
            text_size: 36.0,
            ui_scale: 1.5,
        }
    }
}

pub fn config_path() -> PathBuf {
    let base = std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."));
    base.join("SnippingT").join("config.json")
}

impl Config {
    pub fn load() -> Self {
        let path = config_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(text.trim_start_matches('\u{FEFF}')).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) {
        let path = config_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, &text).is_ok() {
                let src: Vec<u16> = tmp.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                let dst: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                let ok = unsafe {
                    MoveFileExW(PCWSTR(src.as_ptr()), PCWSTR(dst.as_ptr()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH).is_ok()
                };
                if ok {
                    return;
                }
            }
            let _ = std::fs::write(&path, text);
            let _ = std::fs::remove_file(&tmp);
        }
    }

    pub fn is_hidden(&self, id: &str) -> bool {
        self.hidden_buttons.iter().any(|b| b == id)
    }

    pub fn set_hidden(&mut self, id: &str, hidden: bool) {
        let exists = self.is_hidden(id);
        if hidden && !exists {
            self.hidden_buttons.push(id.to_string());
        } else if !hidden && exists {
            self.hidden_buttons.retain(|b| b != id);
        }
    }

    pub fn add_recent_color(&mut self, c: [u8; 4]) {
        let c = [c[0], c[1], c[2], 255];
        self.recent_colors.retain(|x| x[0] != c[0] || x[1] != c[1] || x[2] != c[2]);
        self.recent_colors.insert(0, c);
        self.recent_colors.truncate(6);
    }
}

pub fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5
    )
}

/// Keys that are safe and meaningful as global hotkeys without Ctrl/Alt/Shift/Win.
/// Ordinary letters/digits require at least one modifier so typing can never trigger a screenshot.
pub fn hotkey_allowed_without_mods(vk: u32) -> bool {
    matches!(vk, 0x2C | 0x2D | 0x13 | 0x91)
        || (0x70..=0x87).contains(&vk) // F1..F24
        || (0xAD..=0xB7).contains(&vk) // volume / media keys
}

pub fn is_valid_hotkey(vk: u32, mods: u32) -> bool {
    vk != 0 && !is_modifier_vk(vk) && (mods != 0 || hotkey_allowed_without_mods(vk))
}

pub fn vk_name(vk: u32) -> String {
    match vk {
        0x08 => "Backspace".into(),
        0x09 => "Tab".into(),
        0x0D => "Enter".into(),
        0x13 => "Pause".into(),
        0x14 => "CapsLock".into(),
        0x1B => "Esc".into(),
        0x20 => "Space".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x2C => "PrintScreen".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x5D => "Menu".into(),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x6A => "Num*".into(),
        0x6B => "Num+".into(),
        0x6C => "NumEnter".into(),
        0x6D => "Num-".into(),
        0x6E => "Num.".into(),
        0x6F => "Num/".into(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x90 => "NumLock".into(),
        0x91 => "ScrollLock".into(),
        0xBA => ";".into(),
        0xBB => "=".into(),
        0xBC => ",".into(),
        0xBD => "-".into(),
        0xBE => ".".into(),
        0xBF => "/".into(),
        0xC0 => "`".into(),
        0xDB => "[".into(),
        0xDC => "\\".into(),
        0xDD => "]".into(),
        0xDE => "'".into(),
        _ => format!("Key{vk:02X}"),
    }
}

pub fn hotkey_label(hk: &HotkeyCfg) -> String {
    let mut parts: Vec<String> = Vec::new();
    if hk.win {
        parts.push("Win".into());
    }
    if hk.ctrl {
        parts.push("Ctrl".into());
    }
    if hk.alt {
        parts.push("Alt".into());
    }
    if hk.shift {
        parts.push("Shift".into());
    }
    parts.push(vk_name(hk.vk));
    parts.join(" + ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printscreen_and_function_keys_allowed_without_mods() {
        assert!(is_valid_hotkey(0x2C, 0));
        assert!(is_valid_hotkey(0x2C, 2)); // Ctrl+PrintScreen
        assert!(is_valid_hotkey(0x70, 0)); // F1
        assert!(is_valid_hotkey(0x87, 0)); // F24
    }

    #[test]
    fn bare_letters_and_modifiers_rejected() {
        assert!(!is_valid_hotkey(0x53, 0)); // bare S
        assert!(!is_valid_hotkey(0x31, 0)); // bare 1
        assert!(!is_valid_hotkey(0x5B, 0)); // bare Win
        assert!(!is_valid_hotkey(0xA2, 4)); // bare Ctrl
        assert!(is_valid_hotkey(0x53, 2)); // Ctrl+S is fine
    }

    #[test]
    fn missing_quick_hotkey_deserializes_with_default() {
        let old = r#"{"hotkey":{"win":true,"ctrl":false,"alt":false,"shift":true,"vk":83}}"#;
        let cfg: Config = serde_json::from_str(old).unwrap();
        assert_eq!(cfg.quick_hotkey.vk, 0x2C);
        assert!(!cfg.quick_hotkey.win && !cfg.quick_hotkey.ctrl && !cfg.quick_hotkey.alt && !cfg.quick_hotkey.shift);
    }
}
