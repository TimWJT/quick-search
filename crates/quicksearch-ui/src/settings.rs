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

/// Shortcuts that can be changed: (id in window.ini, what it does, default).
pub const ACTIONS: [(&str, &str, &str); 13] = [
    ("open", "Open", "Enter"),
    ("reveal", "Show in folder", "Ctrl+Enter"),
    ("term", "Open terminal here", "Ctrl+Shift+T"),
    ("props", "Properties", "Alt+Enter"),
    ("copy", "Copy (files and full path)", "Ctrl+C"),
    ("paste", "Paste files next to the selected one", "Ctrl+V"),
    ("dup", "Duplicate", "Alt+Shift+D"),
    ("delete", "Move to Recycle Bin", "Delete"),
    ("copydir", "Copy folder path", "Ctrl+Shift+C"),
    ("copyname", "Copy file name", "Ctrl+Shift+N"),
    ("focus", "Go to search box", "Ctrl+L"),
    ("preview", "Show / hide preview", "Space"),
    ("settings", "Open Settings", "Ctrl+,"),
];

/// Index of an action in [`ACTIONS`].
pub fn action(id: &str) -> usize {
    ACTIONS.iter().position(|(i, _, _)| *i == id).unwrap_or(0)
}

/// The type filters, in their default order: (id, label, on by default).
pub const TYPES: [(&str, &str, bool); 10] = [
    ("all", "All", true),
    ("image", "Images", true),
    ("file", "Files", true),
    ("dir", "Folders", true),
    ("doc", "Documents", true),
    ("code", "Code", true),
    ("video", "Video", true),
    ("audio", "Audio", false),
    ("archive", "Archives", false),
    ("app", "Apps", false),
];

pub fn default_types() -> Vec<(String, bool)> {
    TYPES.iter().map(|(id, _, on)| ((*id).to_owned(), *on)).collect()
}

/// `all,image,-audio,…` → the order and which are on. Unknown ids are dropped, missing ones
/// added at the end (off), and All is always on.
fn parse_types(v: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for part in v.split(',').map(str::trim) {
        let (id, on) = match part.strip_prefix('-') {
            Some(id) => (id, false),
            None => (part, true),
        };
        if TYPES.iter().any(|(t, _, _)| *t == id) && !out.iter().any(|(o, _)| o == id) {
            out.push((id.to_owned(), on || id == "all"));
        }
    }
    for (id, _, _) in TYPES {
        if !out.iter().any(|(o, _)| o == id) {
            out.push((id.to_owned(), id == "all"));
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Like `Alt+Space` (the default; pressing it again hides the window) or `Ctrl+Shift+F`. See [`parse_hotkey`].
    pub hotkey: String,
    pub preview: PreviewMode,
    /// Last window position and size in pixels (`None` until the window was first moved).
    pub rect: Option<(i32, i32, i32, i32)>,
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
    /// Esc in an empty search box (with no filters left) hides the window.
    pub esc_hides: bool,
    /// Opening a folder (or showing a file in its folder) hides the window too. Opening a file always does.
    pub hide_on_folder: bool,
    pub auto_updates: bool,
    /// One combo per [`ACTIONS`] entry, like `Ctrl+Shift+T`.
    pub keys: Vec<String>,
    /// Mouse: double-click opens; right-click shows in folder; Shift+right-click shows
    /// Explorer's menu; double-click on the folder copies the path.
    pub mouse_open: bool,
    pub mouse_reveal: bool,
    pub mouse_menu: bool,
    pub mouse_copy: bool,
    /// The type filter row: (id from [`TYPES`], shown), in order.
    pub types: Vec<(String, bool)>,
    pub sound: bool,
    /// 10–100.
    pub volume: u32,
    pub sound_hover: bool,
    /// The Delete key (Settings > Shortcut) moves the selected items to the Recycle Bin.
    pub del_key: bool,
    /// Width of the Name column, in percent of the list (the Folder column gets the rest).
    pub name_pct: u32,
    /// Width of the preview pane, in percent of the window.
    pub preview_pct: u32,
}

pub const ZOOM_MIN: u32 = 70;
pub const NAME_PCT_DEFAULT: u32 = 34;
pub const NAME_PCT_MIN: u32 = 12;
pub const NAME_PCT_MAX: u32 = 75;
pub const PREVIEW_PCT_DEFAULT: u32 = 30;
pub const PREVIEW_PCT_MIN: u32 = 15;
pub const PREVIEW_PCT_MAX: u32 = 60;
pub const ZOOM_MAX: u32 = 200;
/// The size a new install starts at (and Ctrl+0 goes back to).
pub const ZOOM_DEFAULT: u32 = 130;

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hotkey: "Alt+Space".into(),
            preview: PreviewMode::Always,
            rect: None,
            zoom: ZOOM_DEFAULT,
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
            esc_hides: true,
            hide_on_folder: false,
            auto_updates: true,
            keys: ACTIONS.iter().map(|(_, _, d)| (*d).to_owned()).collect(),
            mouse_open: true,
            mouse_reveal: true,
            mouse_menu: true,
            mouse_copy: true,
            types: default_types(),
            sound: true,
            volume: 60,
            sound_hover: true,
            del_key: true,
            name_pct: NAME_PCT_DEFAULT,
            preview_pct: PREVIEW_PCT_DEFAULT,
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
                "eschide" => s.esc_hides = on,
                "folderhide" => s.hide_on_folder = on,
                "updates" => s.auto_updates = on,
                "mouseopen" => s.mouse_open = on,
                "mousereveal" => s.mouse_reveal = on,
                "mousemenu" => s.mouse_menu = on,
                "mousecopy" => s.mouse_copy = on,
                "types" => s.types = parse_types(v),
                "sound" => s.sound = on,
                "volume" => {
                    if let Ok(n) = v.parse::<u32>() {
                        s.volume = n.clamp(10, 100);
                    }
                }
                "soundhover" => s.sound_hover = on,
                "delkey" => s.del_key = on,
                "namecol" => {
                    if let Ok(n) = v.parse::<u32>() {
                        s.name_pct = n.clamp(NAME_PCT_MIN, NAME_PCT_MAX);
                    }
                }
                "previewcol" => {
                    if let Ok(n) = v.parse::<u32>() {
                        s.preview_pct = n.clamp(PREVIEW_PCT_MIN, PREVIEW_PCT_MAX);
                    }
                }
                k if k.starts_with("key.") => {
                    if let Some(i) = ACTIONS.iter().position(|(id, _, _)| *id == &k[4..])
                        && let Some(c) = parse_combo(v)
                    {
                        s.keys[i] = combo_text(c.0, c.1);
                    }
                }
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
        kv("eschide", b(self.esc_hides));
        kv("folderhide", b(self.hide_on_folder));
        kv("updates", b(self.auto_updates));
        kv("mouseopen", b(self.mouse_open));
        kv("mousereveal", b(self.mouse_reveal));
        kv("mousemenu", b(self.mouse_menu));
        kv("mousecopy", b(self.mouse_copy));
        let types: Vec<String> = self.types.iter().map(|(id, on)| if *on { id.clone() } else { format!("-{id}") }).collect();
        kv("types", &types.join(","));
        kv("sound", b(self.sound));
        kv("volume", &self.volume.to_string());
        kv("soundhover", b(self.sound_hover));
        kv("delkey", b(self.del_key));
        kv("namecol", &self.name_pct.to_string());
        kv("previewcol", &self.preview_pct.to_string());
        for (i, (id, _, d)) in ACTIONS.iter().enumerate() {
            if let Some(k) = self.keys.get(i)
                && k != d
            {
                kv(&format!("key.{id}"), k);
            }
        }
        if let Some((x, y, w, h)) = self.rect {
            kv("rect", &format!("{x},{y},{w},{h}"));
        }
        text
    }

    /// Writes the settings file and returns its new modified time, or why it couldn't.
    pub fn save(&self) -> Result<std::time::SystemTime, String> {
        let p = path().ok_or("no settings folder")?;
        save_to(&p, &self.to_text()).map_err(|e| e.to_string())
    }
}

/// Writes `text` to `p` through a temp file, so a failed write never leaves half a file.
fn save_to(p: &std::path::Path, text: &str) -> std::io::Result<std::time::SystemTime> {
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    if let Err(e) = std::fs::rename(&tmp, p) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::metadata(p)?.modified()
}

#[cfg(test)]
mod save_tests {
    #[test]
    fn a_failed_save_is_an_error() {
        let dir = std::env::temp_dir().join(format!("qs-settings-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("window.ini");
        assert!(super::save_to(&p, "a=1").is_ok());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a=1");
        // The target is a folder: the rename fails, and so does the save.
        let blocked = dir.join("blocked.ini");
        std::fs::create_dir_all(blocked.join("inside")).unwrap();
        assert!(super::save_to(&blocked, "a=2").is_err());
        assert!(!dir.join("blocked.tmp").exists(), "the temp file is cleaned up");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

pub const MOD_ALT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_SHIFT: u32 = 4;
pub const MOD_WIN: u32 = 8;

/// Key names in shortcuts and the virtual keys they stand for. Letters and digits are
/// handled separately.
const KEY_NAMES: [(&str, u16); 29] = [
    ("Space", 0x20),
    ("Enter", 0x0D),
    ("Tab", 0x09),
    ("Esc", 0x1B),
    ("Backspace", 0x08),
    ("Delete", 0x2E),
    ("Insert", 0x2D),
    ("Home", 0x24),
    ("End", 0x23),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("↑", 0x26),
    ("↓", 0x28),
    ("←", 0x25),
    ("→", 0x27),
    (",", 0xBC),
    (".", 0xBE),
    ("/", 0xBF),
    (";", 0xBA),
    ("`", 0xC0),
    ("-", 0xBD),
    ("=", 0xBB),
    ("[", 0xDB),
    ("]", 0xDD),
    ("'", 0xDE),
    ("\\", 0xDC),
    ("Up", 0x26),
    ("Down", 0x28),
    ("Left", 0x25),
];

/// The name a shortcut shows for virtual key `vk` (`None`: not usable in a shortcut).
pub fn key_name(vk: u16) -> Option<String> {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => Some(char::from(vk as u8).to_string()),
        0x60..=0x69 => Some(char::from(b'0' + (vk - 0x60) as u8).to_string()),
        0x70..=0x87 => Some(format!("F{}", vk - 0x6F)),
        0x27 => Some("→".into()),
        _ => KEY_NAMES.iter().find(|(_, v)| *v == vk).map(|(n, _)| (*n).to_owned()),
    }
}

fn key_vk(name: &str) -> Option<u16> {
    let b = name.as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphanumeric() {
        return Some(b[0].to_ascii_uppercase() as u16);
    }
    if let Some(n) = name.strip_prefix(['F', 'f']).and_then(|n| n.parse::<u16>().ok()) {
        return (1..=24).contains(&n).then_some(0x6F + n);
    }
    KEY_NAMES.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| *v)
}

/// `Ctrl+Shift+T` → (modifiers, virtual key). Any key from [`key_name`]; modifiers optional.
pub fn parse_combo(s: &str) -> Option<(u32, u16)> {
    let mut mods = 0;
    let mut key = None;
    // `Ctrl+,` splits fine; a trailing `+` would be the plus key, which shortcuts can't use.
    for part in s.split('+').map(str::trim) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "windows" => mods |= MOD_WIN,
            _ if key.is_none() => key = Some(key_vk(part)?),
            _ => return None,
        }
    }
    Some((mods, key?))
}

/// (modifiers, virtual key) → `Ctrl+Shift+Alt+Win+Key`, the one way shortcuts are written.
pub fn combo_text(mods: u32, vk: u16) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (m, n) in [(MOD_CONTROL, "Ctrl"), (MOD_SHIFT, "Shift"), (MOD_ALT, "Alt"), (MOD_WIN, "Win")] {
        if mods & m != 0 {
            parts.push(n.into());
        }
    }
    parts.push(key_name(vk).unwrap_or_else(|| "?".into()));
    parts.join("+")
}

/// The open/close shortcut → (modifiers, virtual key). Needs at least one modifier.
pub fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    let (mods, vk) = parse_combo(s)?;
    if mods == 0 { None } else { Some((mods, vk as u32)) }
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
        assert_eq!(parse_hotkey("Alt+Foo"), None);
        assert_eq!(parse_combo("Ctrl+,"), Some((MOD_CONTROL, 0xBC)));
        assert_eq!(parse_combo("Enter"), Some((0, 0x0D)));
        assert_eq!(combo_text(MOD_SHIFT | MOD_CONTROL, b'T' as u16), "Ctrl+Shift+T");
        assert_eq!(combo_text(0, 0x26), "↑");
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
            esc_hides: false,
            hide_on_folder: true,
            mouse_copy: false,
            sound: false,
            volume: 35,
            types: parse_types("all,-image,code,audio"),
            ..Settings::default()
        };
        let mut round = round;
        round.keys[action("term")] = "Ctrl+Alt+T".into();
        assert_eq!(Settings::parse(&round.to_text()), round);
        assert_eq!(Settings::parse("rect=1,2,3,4").rect, None); // too small
        assert_eq!(Settings::parse(""), Settings::default());
    }

    #[test]
    fn types_keep_every_filter_once() {
        let t = parse_types("code,-all,bogus,code,-image");
        assert_eq!(t[0], ("code".to_owned(), true));
        assert_eq!(t[1], ("all".to_owned(), true)); // All can't be turned off
        assert_eq!(t[2], ("image".to_owned(), false));
        assert_eq!(t.len(), TYPES.len());
    }

    #[test]
    fn excludes_combine_defaults_and_added() {
        let s = Settings { excludes_off: vec![".GIT".into()], excludes_added: vec!["build".into()], ..Settings::default() };
        let e = s.excludes();
        assert!(e.contains(&"node_modules".to_owned()) && e.contains(&"build".to_owned()));
        assert!(!e.iter().any(|x| x == ".git"));
    }
}
