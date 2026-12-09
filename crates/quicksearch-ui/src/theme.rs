//! Matte-black visual theme (matching `mouse-settings`), DWM dark titlebar, GDI drawing
//! helpers, and search-term highlight span extraction.

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW,
    FillRect, HDC, HFONT, HGDIOBJ, PS_SOLID, RoundRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};

pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

// Matte-black tonal layers (zero transparency)
pub const BG_CANVAS: COLORREF = rgb(0x13, 0x14, 0x17); // #131417 recessed search, tracks, code well
pub const BG_CHROME: COLORREF = rgb(0x17, 0x18, 0x1d); // #17181d titlebar, header, col header, footer
pub const BG_PANEL: COLORREF = rgb(0x19, 0x1b, 0x21); // #191b21 preview pane, help drawer
pub const BG_CARD: COLORREF = rgb(0x1e, 0x20, 0x25); // #1e2025 list surface, metadata card
pub const BG_ELEV: COLORREF = rgb(0x27, 0x2a, 0x31); // #272a31 buttons, row hover, keycaps
pub const BG_ACTIVE: COLORREF = rgb(0x32, 0x36, 0x40); // #323640 selected row, button hover

pub const DIVIDER: COLORREF = rgb(0x26, 0x29, 0x32); // #262932 subtle hairline divider
pub const INPUT_BORDER: COLORREF = rgb(0x2a, 0x2d, 0x36); // #2a2d36 resting search input border
pub const WIN_BORDER: COLORREF = rgb(0x2b, 0x2e, 0x38); // #2b2e38 outer window border

// Solid opaque accents & badges
pub const ACCENT: COLORREF = rgb(0x5b, 0x9b, 0xf8); // #5b9bf8 solid primary accent
pub const ACCENT_HOVER: COLORREF = rgb(0x74, 0xab, 0xfa); // #74abfa
pub const ACCENT_FG: COLORREF = rgb(0x0b, 0x12, 0x20); // #0b1220 high-contrast text on accent/gold
pub const MATCH_BG: COLORREF = rgb(0x24, 0x3b, 0x5e); // #243b5e solid match highlight chip
pub const MATCH_FG: COLORREF = rgb(0x93, 0xc5, 0xfd); // #93c5fd match highlight text
pub const BANNER_BG: COLORREF = rgb(0x1d, 0x2d, 0x44); // #1d2d44 inline update banner
pub const BANNER_DIV: COLORREF = rgb(0x2b, 0x44, 0x68); // #2b4468

// High-legibility text
pub const TEXT_PRIMARY: COLORREF = rgb(0xf0, 0xf1, 0xf5); // #f0f1f5
pub const TEXT_SECONDARY: COLORREF = rgb(0xc8, 0xcb, 0xd6); // #c8cbd6
pub const TEXT_MUTED: COLORREF = rgb(0x9e, 0xa3, 0xb2); // #9ea3b2

pub const BG_ZEBRA: COLORREF = rgb(0x1b, 0x1d, 0x22); // #1b1d22 every other row
pub const TEXT_FAINT: COLORREF = rgb(0x6d, 0x72, 0x80); // #6d7280 counts, placeholders
pub const ACCENT_SOFT: COLORREF = rgb(0x23, 0x32, 0x48); // accent 22% over the canvas: filter chips
pub const ACCENT_TEXT: COLORREF = rgb(0x9d, 0xc3, 0xfb); // accent 60% toward white: text on ACCENT_SOFT
pub const CLOSE_HOVER: COLORREF = rgb(0xc4, 0x2b, 0x1c); // Windows' red close button

/// Makes this app's pop-up menus (filter menu, tray menu, Explorer's menu) dark. Uses
/// uxtheme's unnamed `SetPreferredAppMode` (ordinal 135) and `FlushMenuThemes` (136), which
/// Windows 10 1903+ has; on anything older this does nothing.
pub fn use_dark_menus() {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{PCSTR, w};
    unsafe {
        let Ok(m) = LoadLibraryW(w!("uxtheme.dll")) else {
            return;
        };
        if let Some(f) = GetProcAddress(m, PCSTR(135 as *const u8)) {
            let set: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set(2); // ForceDark
        }
        if let Some(f) = GetProcAddress(m, PCSTR(136 as *const u8)) {
            let flush: extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

/// Enables Windows 10/11 dark titlebar and sets exact matte-black Win11 caption/border colors.
pub unsafe fn apply_dark_titlebar(hwnd: HWND) {
    unsafe {
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let caption = BG_CHROME.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &caption as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let text = TEXT_PRIMARY.0;
        let _ =
            DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR, &text as *const _ as *const std::ffi::c_void, std::mem::size_of::<u32>() as u32);
        let border = WIN_BORDER.0;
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

/// Extracts plain search words from a query string for filename highlighting
/// (skips filter prefixes like `ext:`, `file:`, `dm:`, negations `!word`, and wildcards).
pub fn extract_match_terms(query: &str) -> Vec<String> {
    const FILTERS: [&str; 10] = ["ext", "file", "files", "folder", "folders", "regex", "size", "dm", "dc", ""];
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

/// Draws `text` vertically centered inside `rc`, painting solid `MATCH_BG` chips behind matched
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
                fill_round_rect(hdc, &chip, 4, MATCH_BG, None);
                SetTextColor(hdc, MATCH_FG);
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
