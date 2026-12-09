//! Window settings in `%LOCALAPPDATA%\QuickSearch\window.ini`: `key=value` lines. Unknown keys
//! and bad values are ignored, so a hand-edited file can't stop the window from starting.

use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    Dark,
    Light,
    /// Follow Windows' app mode.
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewMode {
    Off,
    /// Hidden until Space shows it.
    Space,
    Always,
}

/// How long "Start fresh" keeps the last type filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepFilter {
    Off,
    Minutes(u32),
    Always,
}

/// Folders hidden from results unless removed: (folder, why).
pub const EXCLUDE_DEFAULTS: [(&str, &str); 9] = [
    ("node_modules", "Code libraries"),
    (".git", "Git files"),
    (r"AppData\Local\Temp", "Temp files"),
    (r"AppData\Roaming\Microsoft\Windows\Recent", "Recent shortcuts"),
    ("__pycache__", "Python cache"),
    (".venv", "Python libraries"),
    ("$Recycle.Bin", "Deleted files"),
    (r"Windows\WinSxS", "Windows system copies"),
    ("INetCache", "Browser cache"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Like `Alt+Space` (the default; pressing it again hides the window) or `Ctrl+Shift+F`. See [`parse_hotkey`].
    pub hotkey: String,
    pub preview: PreviewMode,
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
    pub theme: Theme,
    /// A preset name from `theme::ACCENTS`, or `#rrggbb`.
    pub accent: String,
    pub show_size: bool,
    pub show_modified: bool,
    /// Allow small typos.
    pub fuzzy: bool,
    /// Include hidden and system files.
    pub hidden: bool,
    /// Default excluded folders the user turned off.
    pub excludes_off: Vec<String>,
    /// Folders the user added to "Never show results from", newest last.
    pub excludes_added: Vec<String>,
    /// "Start fresh" instead of "Where you left off".
    pub start_fresh: bool,
    pub keep_filter: KeepFilter,
    /// Closing hides to the tray instead of quitting.
    pub keep_tray: bool,
    /// With "Open when your PC starts": start hidden in the tray.
    pub start_tray: bool,
    pub click_away: bool,
    pub esc_clears_filters: bool,
    pub auto_updates: bool,
}

pub const ZOOM_MIN: u32 = 70;
pub const ZOOM_MAX: u32 = 200;

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hotkey: "Alt+Space".into(),
            preview: PreviewMode::Always,
            rect: None,
            one_bar: true,
            zoom: 100,
            compact: true,
            striped: true,
            type_counts: true,
            theme: Theme::Dark,
            accent: "blue".into(),
            show_size: true,
            show_modified: true,
            fuzzy: true,
            hidden: false,
            excludes_off: Vec::new(),
            excludes_added: Vec::new(),
            start_fresh: false,
            keep_filter: KeepFilter::Minutes(60),
            keep_tray: false,
            start_tray: false,
            click_away: false,
            esc_clears_filters: true,
            auto_updates: true,
        }
    }
}

pub fn path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("QuickSearch").join("window.ini"))
}

fn list(v: &str) -> Vec<String> {
    v.split('|').map(str::trim).filter(|x| !x.is_empty()).map(str::to_owned).collect()
}

impl Settings {
    pub fn load() -> Settings {
        path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    /// The folders results are hidden from right now.
    pub fn excludes(&self) -> Vec<String> {
        EXCLUDE_DEFAULTS
            .iter()
            .map(|(f, _)| (*f).to_owned())
            .filter(|f| !self.excludes_off.iter().any(|o| o.eq_ignore_ascii_case(f)))
            .chain(self.excludes_added.iter().cloned())
            .collect()
    }

    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            let on = v != "0";
            match k.trim() {
                // Ctrl+Alt+F was the old default, saved before the hotkey could be changed: move it to the new one.
                "hotkey" if parse_hotkey(v).is_some() && !v.eq_ignore_ascii_case("Ctrl+Alt+F") => s.hotkey = v.to_owned(),
                "preview" => {
                    s.preview = match v {
                        "0" | "off" => PreviewMode::Off,
                        "space" => PreviewMode::Space,
                        _ => PreviewMode::Always,
                    }
                }
                "topbar" => s.one_bar = v != "title",
                "zoom" => {
                    if let Ok(z) = v.parse::<u32>() {
                        s.zoom = z.clamp(ZOOM_MIN, ZOOM_MAX);
                    }
                }
                "rows" => s.compact = v != "comfortable",
                "striped" => s.striped = on,
                "counts" => s.type_counts = on,
                "theme" => {
                    s.theme = match v {
                        "light" => Theme::Light,
                        "system" => Theme::System,
                        _ => Theme::Dark,
                    }
                }
                "accent" if !v.is_empty() => s.accent = v.to_owned(),
                "sizecol" => s.show_size = on,
                "modcol" => s.show_modified = on,
                "typos" => s.fuzzy = on,
                "hidden" => s.hidden = on,
                "exclude_off" => s.excludes_off = list(v),
                "exclude" => s.excludes_added = list(v),
                "open" => s.start_fresh = v == "fresh",
                "keepfilter" => {
                    s.keep_filter = match v {
                        "off" => KeepFilter::Off,
                        "always" => KeepFilter::Always,
                        n => n.parse().map(|m: u32| KeepFilter::Minutes(m.max(1))).unwrap_or(s.keep_filter),
                    }
                }
                "keeptray" => s.keep_tray = on,
                "starttray" => s.start_tray = on,
                "clickaway" => s.click_away = on,
                "escfilters" => s.esc_clears_filters = on,
                "updates" => s.auto_updates = on,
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
        let b = |x: bool| if x { "1" } else { "0" };
        let mut text = String::new();
        let mut kv = |k: &str, v: &str| {
            text.push_str(k);
            text.push('=');
            text.push_str(v);
            text.push('\n');
        };
        kv("hotkey", &self.hotkey);
        kv(
            "preview",
            match self.preview {
                PreviewMode::Off => "off",
                PreviewMode::Space => "space",
                PreviewMode::Always => "always",
            },
        );
        kv("topbar", if self.one_bar { "one" } else { "title" });
        kv("zoom", &self.zoom.to_string());
        kv("rows", if self.compact { "compact" } else { "comfortable" });
        kv("striped", b(self.striped));
        kv("counts", b(self.type_counts));
        kv(
            "theme",
            match self.theme {
                Theme::Dark => "dark",
                Theme::Light => "light",
                Theme::System => "system",
            },
        );
        kv("accent", &self.accent);
        kv("sizecol", b(self.show_size));
        kv("modcol", b(self.show_modified));
        kv("typos", b(self.fuzzy));
        kv("hidden", b(self.hidden));
        kv("exclude_off", &self.excludes_off.join("|"));
        kv("exclude", &self.excludes_added.join("|"));
        kv("open", if self.start_fresh { "fresh" } else { "last" });
        let kf = match self.keep_filter {
            KeepFilter::Off => "off".to_owned(),
            KeepFilter::Always => "always".to_owned(),
            KeepFilter::Minutes(m) => m.to_string(),
        };
        kv("keepfilter", &kf);
        kv("keeptray", b(self.keep_tray));
        kv("starttray", b(self.start_tray));
        kv("clickaway", b(self.click_away));
        kv("escfilters", b(self.esc_clears_filters));
        kv("updates", b(self.auto_updates));
        if let Some((x, y, w, h)) = self.rect {
            kv("rect", &format!("{x},{y},{w},{h}"));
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

    /// Adds (`"<this exe>"`, with `--tray` to start hidden) or removes the Run key value. Returns the new state.
    pub fn set(on: bool, tray: bool) -> bool {
        let Some(h) = open(KEY_SET_VALUE) else {
            return enabled();
        };
        let v = wide(VALUE);
        unsafe {
            if on {
                if let Ok(exe) = std::env::current_exe() {
                    let cmd = wide(&if tray { format!("\"{}\" --tray", exe.display()) } else { format!("\"{}\"", exe.display()) });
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
                preview: PreviewMode::Off,
                rect: Some((10, 20, 800, 600)),
                one_bar: false,
                zoom: ZOOM_MAX,
                ..Settings::default()
            }
        );
        assert_eq!(Settings::parse("hotkey=Ctrl+Alt+F").hotkey, "Alt+Space"); // old default moves to the new one
        let round = Settings {
            zoom: 120,
            compact: false,
            striped: false,
            theme: Theme::System,
            accent: "#4fc3e8".into(),
            preview: PreviewMode::Space,
            excludes_off: vec![".git".into()],
            excludes_added: vec![r"D:\Games".into(), "build".into()],
            start_fresh: true,
            keep_filter: KeepFilter::Minutes(90),
            keep_tray: true,
            ..Settings::default()
        };
        assert_eq!(Settings::parse(&round.to_text()), round);
        assert_eq!(Settings::parse("rect=1,2,3,4").rect, None); // too small
        assert_eq!(Settings::parse(""), Settings::default());
    }

    #[test]
    fn excludes_combine_defaults_and_added() {
        let s = Settings { excludes_off: vec![".GIT".into()], excludes_added: vec!["build".into()], ..Settings::default() };
        let e = s.excludes();
        assert!(e.contains(&"node_modules".to_owned()) && e.contains(&"build".to_owned()));
        assert!(!e.iter().any(|x| x == ".git"));
    }
}
