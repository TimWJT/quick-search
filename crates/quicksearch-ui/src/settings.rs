//! Window settings in `%LOCALAPPDATA%\QuickSearch\window.ini`: `key=value` lines. Unknown keys
//! and bad values are ignored, so a hand-edited file can't stop the window from starting.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Like `Alt+Space` (the default; pressing it again hides the window) or `Ctrl+Shift+F`. See [`parse_hotkey`].
    pub hotkey: String,
    pub preview: bool,
    /// Last window position and size in pixels (`None` until the window was first moved).
    pub rect: Option<(i32, i32, i32, i32)>,
    /// "One bar": the search box and the window buttons share one row (no title bar).
    /// Otherwise Windows' own title bar is shown.
    pub one_bar: bool,
    /// Size of everything in the window, in percent (Ctrl+plus / Ctrl+minus).
    pub zoom: u32,
    /// Compact (28 px) or comfortable (36 px) rows.
    pub compact: bool,
    pub striped: bool,
    /// Result counts on the type filters.
    pub type_counts: bool,
}

pub const ZOOM_MIN: u32 = 70;
pub const ZOOM_MAX: u32 = 200;

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hotkey: "Alt+Space".into(),
            preview: true,
            rect: None,
            one_bar: true,
            zoom: 100,
            compact: true,
            striped: true,
            type_counts: true,
        }
    }
}

pub fn path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("QuickSearch").join("window.ini"))
}

impl Settings {
    pub fn load() -> Settings {
        path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                // Ctrl+Alt+F was the old default, saved before the hotkey could be changed: move it to the new one.
                "hotkey" if parse_hotkey(v).is_some() && !v.eq_ignore_ascii_case("Ctrl+Alt+F") => s.hotkey = v.to_owned(),
                "preview" => s.preview = v != "0",
                "topbar" => s.one_bar = v != "title",
                "zoom" => {
                    if let Ok(z) = v.parse::<u32>() {
                        s.zoom = z.clamp(ZOOM_MIN, ZOOM_MAX);
                    }
                }
                "rows" => s.compact = v != "comfortable",
                "striped" => s.striped = v != "0",
                "counts" => s.type_counts = v != "0",
                "rect" => {
                    let n: Vec<i32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if let [x, y, w, h] = n[..]
                        && w >= 300
                        && h >= 200
                    {
                        s.rect = Some((x, y, w, h));
                    }
                }
                _ => {}
            }
        }
        s
    }

    pub fn mtime() -> Option<std::time::SystemTime> {
        path().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok())
    }

    pub fn to_text(&self) -> String {
        let mut text = format!(
            "hotkey={}\npreview={}\ntopbar={}\nzoom={}\nrows={}\nstriped={}\ncounts={}\n",
            self.hotkey,
            self.preview as u8,
            if self.one_bar { "one" } else { "title" },
            self.zoom,
            if self.compact { "compact" } else { "comfortable" },
            self.striped as u8,
            self.type_counts as u8
        );
        if let Some((x, y, w, h)) = self.rect {
            text.push_str(&format!("rect={x},{y},{w},{h}\n"));
        }
        text
    }

    pub fn save(&self) -> Option<std::time::SystemTime> {
        let p = path()?;
        let text = self.to_text();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(tmp, &p);
        }
        std::fs::metadata(p).ok().and_then(|m| m.modified().ok())
    }
}

pub const MOD_ALT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_SHIFT: u32 = 4;
pub const MOD_WIN: u32 = 8;

/// `Ctrl+Alt+Space` → (modifiers, virtual key). Needs at least one modifier. Keys: letters,
/// digits, `Space`, `F1`–`F24`.
pub fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    let mut mods = 0;
    let mut key = None;
    for part in s.split('+').map(str::trim) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "windows" => mods |= MOD_WIN,
            "space" => key = Some(0x20),
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => key = Some(k.to_ascii_uppercase().as_bytes()[0] as u32),
            k if k.starts_with('f') => {
                let n: u32 = k[1..].parse().ok()?;
                if !(1..=24).contains(&n) {
                    return None;
                }
                key = Some(0x70 + n - 1);
            }
            _ => return None,
        }
    }
    if mods == 0 { None } else { Some((mods, key?)) }
}

// ---- Start with Windows (HKCU Run key) ----

#[cfg(windows)]
mod run_key {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW,
    };
    use windows::core::PCWSTR;

    use crate::fmt::wide;

    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "QuickSearch";

    fn open(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
        let k = wide(KEY);
        let mut h = HKEY::default();
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), None, access, &mut h).ok().ok()? };
        Some(h)
    }

    pub fn enabled() -> bool {
        let Some(h) = open(KEY_READ) else {
            return false;
        };
        let v = wide(VALUE);
        let ok = unsafe { RegQueryValueExW(h, PCWSTR(v.as_ptr()), None, None, None, None).is_ok() };
        unsafe {
            let _ = RegCloseKey(h);
        }
        ok
    }

    /// Adds or removes `"<this exe>" --tray` in the Run key. Returns the new state.
    pub fn set(on: bool) -> bool {
        let Some(h) = open(KEY_SET_VALUE) else {
            return enabled();
        };
        let v = wide(VALUE);
        unsafe {
            if on {
                if let Ok(exe) = std::env::current_exe() {
                    let cmd = wide(&format!("\"{}\" --tray", exe.display()));
                    let bytes = std::slice::from_raw_parts(cmd.as_ptr() as *const u8, cmd.len() * 2);
                    let _ = RegSetValueExW(h, PCWSTR(v.as_ptr()), None, REG_SZ, Some(bytes));
                }
            } else {
                let _ = RegDeleteValueW(h, PCWSTR(v.as_ptr()));
            }
            let _ = RegCloseKey(h);
        }
        enabled()
    }
}

#[cfg(windows)]
pub use run_key::{enabled as autostart_enabled, set as set_autostart};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys() {
        assert_eq!(parse_hotkey("Alt+Space"), Some((MOD_ALT, 0x20)));
        assert_eq!(parse_hotkey("ctrl + shift + f"), Some((MOD_CONTROL | MOD_SHIFT, b'F' as u32)));
        assert_eq!(parse_hotkey("Win+F12"), Some((MOD_WIN, 0x7B)));
        assert_eq!(parse_hotkey("Space"), None); // no modifier
        assert_eq!(parse_hotkey("Alt"), None); // no key
        assert_eq!(parse_hotkey("Alt+F25"), None);
        assert_eq!(parse_hotkey("Alt+Enter"), None);
    }

    #[test]
    fn parses_and_ignores_junk() {
        let s = Settings::parse("hotkey=Ctrl+Shift+F\npreview=0\nrect=10,20,800,600\nnonsense\nhotkey=bogus+\ntopbar=title\nzoom=999\n");
        assert_eq!(
            s,
            Settings {
                hotkey: "Ctrl+Shift+F".into(),
                preview: false,
                rect: Some((10, 20, 800, 600)),
                one_bar: false,
                zoom: ZOOM_MAX,
                ..Settings::default()
            }
        );
        assert_eq!(Settings::parse("hotkey=Ctrl+Alt+F").hotkey, "Alt+Space"); // old default moves to the new one
        let round = Settings { zoom: 120, compact: false, striped: false, ..Settings::default() };
        assert_eq!(Settings::parse(&round.to_text()), round);
        assert_eq!(Settings::parse("rect=1,2,3,4").rect, None); // too small
        assert_eq!(Settings::parse(""), Settings::default());
    }
}
