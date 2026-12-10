//! Matte-black visual theme (matching `mouse-settings`), DWM dark titlebar, GDI drawing
//! helpers, and search-term highlight span extraction.

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW,
    FillRect, GetStockObject, HDC, HFONT, HGDIOBJ, NULL_BRUSH, PS_SOLID, RoundRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};

pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

/// Every colour the window draws with, for the current theme and accent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub dark: bool,
    pub bg_canvas: COLORREF,
    pub bg_chrome: COLORREF,
    pub bg_panel: COLORREF,
    pub bg_card: COLORREF,
    pub bg_elev: COLORREF,
    pub bg_active: COLORREF,
    pub bg_zebra: COLORREF,
    pub divider: COLORREF,
    pub input_border: COLORREF,
    pub win_border: COLORREF,
    pub accent: COLORREF,
    pub accent_hover: COLORREF,
    pub accent_fg: COLORREF,
    pub accent_soft: COLORREF,
    pub accent_text: COLORREF,
    pub match_bg: COLORREF,
    pub match_fg: COLORREF,
    pub banner_bg: COLORREF,
    pub banner_div: COLORREF,
    pub text_primary: COLORREF,
    pub text_secondary: COLORREF,
    pub text_muted: COLORREF,
    pub text_faint: COLORREF,
    pub close_hover: COLORREF,
}

/// The accent presets: (settings name, label, colour).
pub const ACCENTS: [(&str, &str, COLORREF); 8] = [
    ("blue", "Blue", rgb(0x5b, 0x9b, 0xf8)),
    ("teal", "Teal", rgb(0x2b, 0xb3, 0xc0)),
    ("green", "Green", rgb(0x2f, 0xbf, 0x8a)),
    ("amber", "Amber", rgb(0xe8, 0xac, 0x2e)),
    ("orange", "Orange", rgb(0xf2, 0x80, 0x4a)),
    ("rose", "Rose", rgb(0xf0, 0x60, 0x7a)),
    ("violet", "Violet", rgb(0x9b, 0x7e, 0xf8)),
    ("grey", "Grey", rgb(0x8b, 0x93, 0xa5)),
];

fn parts(c: COLORREF) -> (f32, f32, f32) {
    ((c.0 & 0xff) as f32, ((c.0 >> 8) & 0xff) as f32, ((c.0 >> 16) & 0xff) as f32)
}

/// `amount` of `a` over `b` (0.0 → b, 1.0 → a).
pub fn mix(a: COLORREF, amount: f32, b: COLORREF) -> COLORREF {
    let (ar, ag, ab) = parts(a);
    let (br, bg, bb) = parts(b);
    let m = |x: f32, y: f32| (y + (x - y) * amount).round().clamp(0.0, 255.0) as u8;
    rgb(m(ar, br), m(ag, bg), m(ab, bb))
}

/// Dark text on light accents, white on dark ones.
pub fn text_on(c: COLORREF) -> COLORREF {
    let (r, g, b) = parts(c);
    if 0.299 * r + 0.587 * g + 0.114 * b > 140.0 { rgb(0x0b, 0x0d, 0x12) } else { rgb(0xff, 0xff, 0xff) }
}

impl Palette {
    pub fn new(dark: bool, accent: COLORREF) -> Palette {
        const WHITE: COLORREF = rgb(0xff, 0xff, 0xff);
        const BLACK: COLORREF = rgb(0, 0, 0);
        if dark {
            let canvas = rgb(0x13, 0x14, 0x17);
            let soft = mix(accent, 0.22, canvas);
            let text = mix(accent, 0.60, WHITE);
            Palette {
                dark,
                bg_canvas: canvas,
                bg_chrome: rgb(0x17, 0x18, 0x1d),
                bg_panel: rgb(0x19, 0x1b, 0x21),
                bg_card: rgb(0x1e, 0x20, 0x25),
                bg_elev: rgb(0x27, 0x2a, 0x31),
                bg_active: rgb(0x32, 0x36, 0x40),
                bg_zebra: rgb(0x1b, 0x1d, 0x22),
                divider: rgb(0x26, 0x29, 0x32),
                input_border: rgb(0x2a, 0x2d, 0x36),
                win_border: rgb(0x2b, 0x2e, 0x38),
                accent,
                accent_hover: mix(accent, 0.85, WHITE),
                accent_fg: text_on(accent),
                accent_soft: soft,
                accent_text: text,
                match_bg: mix(accent, 0.30, canvas),
                match_fg: text,
                banner_bg: mix(accent, 0.14, canvas),
                banner_div: mix(accent, 0.30, canvas),
                text_primary: rgb(0xf0, 0xf1, 0xf5),
                text_secondary: rgb(0xc8, 0xcb, 0xd6),
                text_muted: rgb(0x9e, 0xa3, 0xb2),
                text_faint: rgb(0x6d, 0x72, 0x80),
                close_hover: rgb(0xc4, 0x2b, 0x1c),
            }
        } else {
            let card = WHITE;
            let text = mix(accent, 0.70, BLACK);
            Palette {
                dark,
                bg_canvas: rgb(0xee, 0xf0, 0xf4),
                bg_chrome: rgb(0xf7, 0xf8, 0xfa),
                bg_panel: rgb(0xf3, 0xf4, 0xf7),
                bg_card: card,
                bg_elev: rgb(0xe6, 0xe8, 0xee),
                bg_active: rgb(0xdd, 0xe3, 0xee),
                bg_zebra: rgb(0xfa, 0xfb, 0xfc),
                divider: rgb(0xe2, 0xe5, 0xeb),
                input_border: rgb(0xd3, 0xd7, 0xdf),
                win_border: rgb(0xd5, 0xd9, 0xe1),
                accent,
                accent_hover: mix(accent, 0.85, BLACK),
                accent_fg: text_on(accent),
                accent_soft: mix(accent, 0.18, card),
                accent_text: text,
                match_bg: mix(accent, 0.22, card),
                match_fg: text,
                banner_bg: mix(accent, 0.12, card),
                banner_div: mix(accent, 0.30, card),
                text_primary: rgb(0x15, 0x17, 0x1c),
                text_secondary: rgb(0x3a, 0x3f, 0x4b),
                text_muted: rgb(0x64, 0x6a, 0x78),
                text_faint: rgb(0x92, 0x98, 0xa6),
                close_hover: rgb(0xc4, 0x2b, 0x1c),
            }
        }
    }
}

thread_local! {
    static PAL: std::cell::Cell<Palette> = std::cell::Cell::new(Palette::new(true, ACCENTS[0].2));
}

/// The current palette.
pub fn p() -> Palette {
    PAL.with(|c| c.get())
}

pub fn set_palette(pal: Palette) {
    PAL.with(|c| c.set(pal));
}

/// Is Windows set to light mode for apps (for "Match Windows")?
pub fn windows_uses_light() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut v: u32 = 0;
    let mut n = 4u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut std::ffi::c_void),
            Some(&mut n),
        )
        .is_ok()
            && v != 0
    }
}

/// `#4fc3e8` → colour.
pub fn parse_hex(s: &str) -> Option<COLORREF> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

pub fn to_hex(c: COLORREF) -> String {
    let (r, g, b) = parts(c);
    format!("#{:02x}{:02x}{:02x}", r as u8, g as u8, b as u8)
}

/// Hue 0–360, saturation and lightness 0–100 → colour.
pub fn hsl(h: f32, s: f32, l: f32) -> COLORREF {
    let (s, l) = (s / 100.0, l / 100.0);
    let f = |n: f32| {
        let k = (n + h / 30.0) % 12.0;
        let c = l - s * l.min(1.0 - l) * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0);
        (c * 255.0).round().clamp(0.0, 255.0) as u8
    };
    rgb(f(0.0), f(8.0), f(4.0))
}

/// Colour → (hue, saturation, lightness), the inverse of [`hsl`].
pub fn to_hsl(c: COLORREF) -> (f32, f32, f32) {
    let (r, g, b) = parts(c);
    let (r, g, b) = (r / 255.0, g / 255.0, b / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if max == min {
        return (0.0, 0.0, l * 100.0);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s * 100.0, l * 100.0)
}

/// Makes this app's pop-up menus (filter menu, tray menu, Explorer's menu) dark or light. Uses
/// uxtheme's unnamed `SetPreferredAppMode` (ordinal 135) and `FlushMenuThemes` (136), which
/// Windows 10 1903+ has; on anything older this does nothing.
pub fn use_dark_menus(dark: bool) {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{PCSTR, w};
    unsafe {
        let Ok(m) = LoadLibraryW(w!("uxtheme.dll")) else {
            return;
        };
        if let Some(f) = GetProcAddress(m, PCSTR(135 as *const u8)) {
            let set: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set(if dark { 2 } else { 3 }); // ForceDark / ForceLight
        }
        if let Some(f) = GetProcAddress(m, PCSTR(136 as *const u8)) {
            let flush: extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

/// Sets the title bar (dark or light) and its caption and border colours from the palette.
pub unsafe fn apply_dark_titlebar(hwnd: HWND) {
    unsafe {
        let pal = p();
        let dark: i32 = pal.dark as i32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let caption = pal.bg_chrome.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &caption as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let text = pal.text_primary.0;
        let _ =
            DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR, &text as *const _ as *const std::ffi::c_void, std::mem::size_of::<u32>() as u32);
        let border = pal.win_border.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

pub unsafe fn fill_rect_color(hdc: HDC, rc: &RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, rc, brush);
        let _ = DeleteObject(brush.into());
    }
}

pub unsafe fn fill_round_rect(hdc: HDC, rc: &RECT, radius: i32, fill: COLORREF, border: Option<COLORREF>) {
    unsafe {
        let brush = CreateSolidBrush(fill);
        let pen = CreatePen(PS_SOLID, 1, border.unwrap_or(fill));
        let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
        let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
        SelectObject(hdc, old_b);
        SelectObject(hdc, old_p);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(pen.into());
    }
}

/// A rounded outline `width` pixels thick, drawn just outside `rc` (the keyboard focus ring).
pub unsafe fn frame_round_rect(hdc: HDC, rc: &RECT, radius: i32, color: COLORREF, width: i32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width.max(1), color);
        let old_b = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
        let g = width / 2 + 1;
        let _ = RoundRect(hdc, rc.left - g, rc.top - g, rc.right + g, rc.bottom + g, radius + g * 2, radius + g * 2);
        SelectObject(hdc, old_b);
        SelectObject(hdc, old_p);
        let _ = DeleteObject(pen.into());
    }
}

/// Extracts plain search words from a query string for filename highlighting
/// (skips filter prefixes like `ext:`, `file:`, `dm:`, negations `!word`, and wildcards).
pub fn extract_match_terms(query: &str) -> Vec<String> {
    const FILTERS: [&str; 11] = ["ext", "file", "files", "folder", "folders", "regex", "size", "dm", "dc", "hidden", ""];
    let mut terms = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut push = |w: &mut String| {
        let word = std::mem::take(w);
        if word.is_empty() || word.starts_with('!') || word.contains(['*', '?']) {
            return;
        }
        if let Some((prefix, _)) = word.split_once(':')
            && FILTERS.contains(&prefix.to_ascii_lowercase().as_str())
        {
            return;
        }
        // If user typed a path segment like `src\ui`, highlight the filename part too.
        let cleaned = word.rsplit(['\\', '/']).next().unwrap_or(&word);
        if !cleaned.is_empty() {
            terms.push(cleaned.to_lowercase());
        }
    };
    for c in query.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => push(&mut cur),
            c => cur.push(c),
        }
    }
    push(&mut cur);
    terms.sort_by_key(|a| std::cmp::Reverse(a.len()));
    terms.dedup();
    terms
}

/// Finds non-overlapping `(start_byte, end_byte)` highlight spans in `text` (case-insensitive).
pub fn find_highlight_spans(text: &str, terms: &[String]) -> Vec<(usize, usize)> {
    if terms.is_empty() || text.is_empty() {
        return Vec::new();
    }
    // Map each char in lowercase back to original byte offset (safe for ASCII and common Unicode).
    let lower = text.to_lowercase();
    if lower.len() != text.len() {
        // Fallback for rare Unicode case-expansion: skip highlighting rather than mis-slicing.
        return Vec::new();
    }
    let mut raw: Vec<(usize, usize)> = Vec::new();
    for term in terms {
        if term.is_empty() {
            continue;
        }
        let mut from = 0;
        while let Some(pos) = lower[from..].find(term.as_str()) {
            let start = from + pos;
            let end = start + term.len();
            if text.is_char_boundary(start) && text.is_char_boundary(end) {
                raw.push((start, end));
            }
            from = end;
        }
    }
    if raw.is_empty() {
        return raw;
    }
    raw.sort_by_key(|&(s, e)| (s, std::cmp::Reverse(e)));
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(raw.len());
    for (s, e) in raw {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    merged
}

/// Draws `text` vertically centered inside `rc`, painting match-coloured chips behind matched
/// substrings. Returns the right-most x pixel drawn (for placing a `Pinned` badge right after).
pub unsafe fn draw_highlighted_text(
    hdc: HDC,
    text: &str,
    terms: &[String],
    rc: RECT,
    font: HFONT,
    bold_font: HFONT,
    normal_color: COLORREF,
) -> i32 {
    unsafe {
        if text.is_empty() || rc.right <= rc.left {
            return rc.left;
        }
        SetBkMode(hdc, TRANSPARENT);
        let spans = find_highlight_spans(text, terms);
        if spans.is_empty() {
            let prev = SelectObject(hdc, HGDIOBJ(font.0));
            SetTextColor(hdc, normal_color);
            let mut w: Vec<u16> = text.encode_utf16().collect();
            let mut r = rc;
            DrawTextW(hdc, &mut w, &mut r, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS);
            let mut calc = rc;
            DrawTextW(hdc, &mut w, &mut calc, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_CALCRECT);
            SelectObject(hdc, prev);
            return calc.right.min(rc.right);
        }

        let mut x = rc.left;
        let mut cursor = 0usize;
        let mut segments: Vec<(&str, bool)> = Vec::new();
        for (s, e) in spans {
            if s > cursor {
                segments.push((&text[cursor..s], false));
            }
            segments.push((&text[s..e], true));
            cursor = e;
        }
        if cursor < text.len() {
            segments.push((&text[cursor..], false));
        }

        let prev = SelectObject(hdc, HGDIOBJ(font.0));
        for (seg, is_match) in segments {
            if x >= rc.right {
                break;
            }
            SelectObject(hdc, HGDIOBJ(if is_match { bold_font.0 } else { font.0 }));
            let mut w: Vec<u16> = seg.encode_utf16().collect();
            let mut calc = RECT { left: x, top: rc.top, right: rc.right, bottom: rc.bottom };
            DrawTextW(hdc, &mut w, &mut calc, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_CALCRECT);
            let seg_w = (calc.right - x).min(rc.right - x);
            let mut draw_rc = RECT { left: x, top: rc.top, right: (x + seg_w).min(rc.right), bottom: rc.bottom };
            if is_match && draw_rc.right > draw_rc.left {
                let chip = RECT {
                    left: (draw_rc.left - 1).max(rc.left),
                    top: rc.top + 1,
                    right: (draw_rc.right + 1).min(rc.right),
                    bottom: rc.bottom - 1,
                };
                fill_round_rect(hdc, &chip, 4, p().match_bg, None);
                SetTextColor(hdc, p().match_fg);
            } else {
                SetTextColor(hdc, normal_color);
            }
            DrawTextW(hdc, &mut w, &mut draw_rc, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS);
            x += seg_w;
        }
        SelectObject(hdc, prev);
        x.min(rc.right)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_plain_terms_and_ignores_filters() {
        assert_eq!(extract_match_terms("quick ext:rs !target dm:today"), vec!["quick"]);
        assert_eq!(extract_match_terms("src\\ui.rs"), vec!["ui.rs"]);
        assert_eq!(extract_match_terms("\"quick search\" file:"), vec!["quick search"]);
    }

    #[test]
    fn finds_and_merges_highlight_spans() {
        let terms = vec!["quick".to_owned(), "search".to_owned()];
        assert_eq!(find_highlight_spans("quick-search.iss", &terms), vec![(0, 5), (6, 12)]);
        assert_eq!(find_highlight_spans("QuickSearch.exe", &terms), vec![(0, 11)]);
        assert!(find_highlight_spans("notes.txt", &terms).is_empty());
    }
}
