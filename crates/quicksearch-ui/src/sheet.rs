//! The Settings screen: a child window laid over the main one (⚙ or Ctrl+,), drawn with the
//! same palette. Each paint lays the page out as a list of [`Item`]s; clicks and hovers look
//! up the item under the mouse, so drawing and hit testing never disagree.

use super::*;
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetTextMetricsW, IntersectClipRect, StretchDIBits, TEXTMETRICW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, ReleaseCapture, SetCapture, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Page {
    Appearance,
    Shortcut,
    Results,
    Filters,
    Search,
    General,
    About,
}

const PAGES: [(Page, &str); 7] = [
    (Page::Appearance, "Appearance"),
    (Page::Shortcut, "Shortcut"),
    (Page::Results, "Results"),
    (Page::Filters, "Filter bar"),
    (Page::Search, "Search"),
    (Page::General, "General"),
    (Page::About, "About & updates"),
];

/// A setting a segmented control or switch changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Key {
    Theme,
    Rows,
    Striped,
    Preview,
    SizeCol,
    ModCol,
    Counts,
    Fuzzy,
    Hidden,
    Open,
    KeepTray,
    Autostart,
    StartTray,
    ClickAway,
    EscFilters,
    EscHides,
    FolderHide,
    Updates,
    MouseOpen,
    MouseReveal,
    MouseMenu,
    MouseCopy,
    Sound,
    SoundHover,
    DeleteWorks,
}

#[derive(Clone, PartialEq, Debug)]
pub(super) enum Act {
    Back,
    Page(Page),
    Seg(Key, usize),
    Toggle(Key),
    Accent(usize),
    Rainbow,
    Wheel,
    Bright,
    ColorDone,
    KeepMenu,
    UnitMenu,
    ExBrowse,
    ExAdd,
    ExRemove(String),
    ExAddBack(String),
    CheckNow,
    CopyReport,
    /// Write the settings file again after it failed.
    SaveRetry,
    /// Press or drag on the volume slider.
    Volume,
    /// Open the key editor for a shortcut (`settings::ACTIONS` index, or [`GLOBAL`]).
    KeyOpen(usize),
    KeyReset(usize),
    /// Turn a modifier (a `settings::MOD_*` bit) on or off in the key editor.
    KeyMod(u32),
    KeyListen,
    KeyCancel,
    KeySave,
    /// Press on a Filter bar row: starts dragging it.
    TypeDrag(usize),
    TypeTick(usize),
    /// Move a Filter bar row up (-1) or down (1).
    TypeMove(usize, i32),
    TypesReset,
    TypesCancel,
    TypesSave,
}

#[derive(Clone, Copy)]
enum Font {
    Title,
    Label,
    Hint,
    Small,
    SmallBold,
    Icon,
    IconSmall,
}

enum Draw {
    Fill(COLORREF, i32),
    Card,
    Line,
    Text(String, Font, COLORREF, DRAW_TEXT_FORMAT),
    Nav(String, bool),
    Switch(bool),
    SegTrack,
    SegBtn(String, bool),
    Swatch(COLORREF, bool),
    Rainbow(bool, Option<COLORREF>),
    Wheel,
    Bright,
    Button(String, bool),
    Dropdown(String),
    Glyph(char, Font, COLORREF),
    /// The frame drawn around a text box (the box itself is a borderless EDIT).
    Box,
    /// A subtle background while the item is hovered.
    Hover,
    /// A key cap. The `Act` is the button it belongs to (for its hover look).
    Cap(String, CapStyle, Option<Act>),
    /// An on/off button (the key editor's modifiers).
    Toggle(String, bool),
    /// A tick box: (ticked, locked).
    Check(bool, bool),
    /// A button that can't be pressed right now.
    ButtonOff(String),
    /// Where the key editor shows the keys pressed: (listening).
    CaptureBox(bool),
    /// A slider, filled to this fraction.
    Slider(f32),
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct CapStyle {
    big: bool,
    /// Not the default.
    changed: bool,
    /// Its editor is open.
    rec: bool,
    /// Can't be changed (drawn quieter).
    fixed: bool,
}

/// The key editor's id for the open/close shortcut.
pub(super) const GLOBAL: usize = usize::MAX;

/// The key editor, open under one shortcut.
#[derive(Clone)]
pub(super) struct KeyEdit {
    id: usize,
    mods: u32,
    key: Option<u16>,
    /// Modifiers turned on by clicking (kept while other keys are pressed).
    clicked: Option<u32>,
    listen: bool,
    /// Why Save didn't work (Windows refused the shortcut).
    error: Option<String>,
}

pub(super) struct Item {
    rect: RECT,
    draw: Draw,
    act: Option<Act>,
    /// Lies in the scrolling pane (clipped to it).
    pane: bool,
}

/// Where the text boxes go this paint (`None`: not on this page or scrolled away).
#[derive(Default, Clone, Copy)]
struct Edits {
    exclude: Option<RECT>,
    hex: Option<RECT>,
    minutes: Option<RECT>,
    find: Option<RECT>,
}

pub(super) struct Sheet {
    pub hwnd: HWND,
    pub open: bool,
    pub page: Page,
    scroll: i32,
    max_scroll: i32,
    hover: Option<Act>,
    items: Vec<Item>,
    wheel_open: bool,
    /// The custom colour being picked: hue 0–360, saturation and lightness 0–100.
    hsl: (f32, f32, f32),
    dragging: Option<Act>,
    /// Index info for the About page, once the service answered.
    pub status_line: Option<String>,
    /// The problem report was copied (the button says so).
    report_copied: bool,
    pane: RECT,
    ex_edit: HWND,
    hex_edit: HWND,
    min_edit: HWND,
    /// "Search settings" box at the top of the left list.
    find_edit: HWND,
    /// What's typed in it: the page shows matching settings from every page.
    query: String,
    edit_brush: (COLORREF, HBRUSH),
    edit_font: HFONT,
    key_edit: Option<KeyEdit>,
    /// Unsaved Filter bar changes.
    types_draft: Option<Vec<(String, bool)>>,
    /// While dragging a Filter bar row: the row it would land before.
    drop_at: Option<usize>,
    /// The control the arrow keys, Tab, Enter and Space work on.
    focus: Option<Act>,
    /// The focus ring shows once the keyboard was used (a click hides it again).
    kbd: bool,
}

/// Minutes in the "Keep the last type filter" menu; anything else is Custom.
const KEEP_PRESETS: [(KeepFilter, &str); 5] = [
    (KeepFilter::Off, "Off"),
    (KeepFilter::Minutes(5), "5 minutes"),
    (KeepFilter::Minutes(60), "1 hour"),
    (KeepFilter::Minutes(1440), "1 day"),
    (KeepFilter::Always, "Always"),
];
const CMD_KEEP: usize = 3000;
const CMD_KEEP_CUSTOM: usize = 3010;
const CMD_UNIT: usize = 3020;
const SHEET_CLASS: PCWSTR = w!("QuickSearchSettings");
const ID_EX_EDIT: usize = 40;
const ID_HEX_EDIT: usize = 41;
const ID_MIN_EDIT: usize = 42;
const ID_FIND_EDIT: usize = 43;

/// A custom-time value shown as (number, unit index: 0 minutes, 1 hours, 2 days).
fn split_minutes(m: u32) -> (u32, usize) {
    if m % 1440 == 0 {
        (m / 1440, 2)
    } else if m % 60 == 0 {
        (m / 60, 1)
    } else {
        (m, 0)
    }
}
const UNITS: [(&str, u32); 3] = [("minutes", 1), ("hours", 60), ("days", 1440)];

pub(super) fn register(inst: HINSTANCE) {
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(sheet_proc),
        hInstance: inst,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: SHEET_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassExW(&wc);
    }
}

/// Makes the (hidden) settings window and its text boxes.
pub(super) fn create(parent: HWND, inst: HINSTANCE) -> Sheet {
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            SHEET_CLASS,
            PCWSTR::null(),
            WS_CHILD | WS_CLIPCHILDREN,
            0,
            0,
            10,
            10,
            Some(parent),
            None,
            Some(inst),
            None,
        )
        .unwrap_or_default();
        let edit = |id: usize, style: u32| {
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                PCWSTR::null(),
                WS_CHILD | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32 | style),
                0,
                0,
                10,
                10,
                Some(hwnd),
                Some(HMENU(id as *mut c_void)),
                Some(inst),
                None,
            )
            .unwrap_or_default();
            let _ = SetWindowSubclass(h, Some(sheet_edit_proc), 3, 0);
            h
        };
        let ex_edit = edit(ID_EX_EDIT, 0);
        let cue = wide("Folder name, like build, or a full path");
        send(ex_edit, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
        let hex_edit = edit(ID_HEX_EDIT, 0);
        send(hex_edit, EM_SETLIMITTEXT, 7, 0);
        let min_edit = edit(ID_MIN_EDIT, ES_NUMBER as u32);
        send(min_edit, EM_SETLIMITTEXT, 5, 0);
        let find_edit = edit(ID_FIND_EDIT, 0);
        let cue = wide("Search settings");
        send(find_edit, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
        Sheet {
            hwnd,
            open: false,
            page: Page::Appearance,
            scroll: 0,
            max_scroll: 0,
            hover: None,
            items: Vec::new(),
            wheel_open: false,
            hsl: (200.0, 80.0, 62.0),
            dragging: None,
            status_line: None,
            report_copied: false,
            pane: RECT::default(),
            ex_edit,
            hex_edit,
            min_edit,
            find_edit,
            query: String::new(),
            edit_brush: (COLORREF(u32::MAX), HBRUSH::default()),
            edit_font: HFONT::default(),
            key_edit: None,
            types_draft: None,
            drop_at: None,
            focus: None,
            kbd: false,
        }
    }
}

/// Opens or closes Settings.
pub(super) fn set_open(main: HWND, open: bool) {
    let Some((sheet, edit, list, preview, was)) = with(|a| {
        let was = a.sheet.open;
        a.sheet.open = open;
        if !open {
            a.sheet.types_draft = None;
        }
        if open && !was {
            a.sheet.query.clear();
            unsafe {
                let _ = SetWindowTextW(a.sheet.find_edit, PCWSTR::null());
            }
            a.sheet.scroll = 0;
            a.sheet.wheel_open = false;
            a.sheet.focus = Some(Act::Page(a.sheet.page));
            a.sheet.kbd = false;
        }
        (a.sheet.hwnd, a.edit, a.list, a.preview, was)
    }) else {
        return;
    };
    if open == was {
        return;
    }
    if !open {
        end_edit(main);
    }
    unsafe {
        for h in [edit, list] {
            let _ = ShowWindow(h, if open { SW_HIDE } else { SW_SHOWNA });
        }
        if open {
            let _ = ShowWindow(preview, SW_HIDE);
        }
    }
    layout(main);
    unsafe {
        if open {
            let _ = ShowWindow(sheet, SW_SHOW);
            let _ = SetFocus(Some(sheet));
            if with(|a| a.sheet.page == Page::About).unwrap_or(false) {
                fetch_status(main);
            }
        } else {
            let _ = ShowWindow(sheet, SW_HIDE);
            let _ = SetFocus(Some(edit));
        }
        let _ = InvalidateRect(Some(main), None, false);
    }
}

/// Asks the service for index numbers for the About page, off the UI thread.
pub(super) fn fetch_status(main: HWND) {
    let h = main.0 as isize;
    std::thread::spawn(move || {
        let line = match quicksearch_client::Conn::open().and_then(|mut c| c.status()) {
            Ok(s) => {
                let roots: Vec<String> = s.volumes.iter().map(|v| v.root.trim_end_matches('\\').to_owned()).collect();
                format!(
                    "{} files and folders indexed ({}) · the service uses {}",
                    fmt::group(s.total_entries),
                    roots.join(", "),
                    fmt::size(s.memory_bytes)
                )
            }
            Err(_) => "The search service isn't answering.".to_owned(),
        };
        *STATUS_SLOT.lock().unwrap() = Some(line);
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut c_void)), WM_APP_STATUS, WPARAM(0), LPARAM(0));
        }
    });
}

static STATUS_SLOT: Mutex<Option<String>> = Mutex::new(None);

pub(super) fn take_status() {
    let line = STATUS_SLOT.lock().unwrap().take();
    if let Some(h) = with(|a| {
        a.sheet.status_line = line;
        a.sheet.hwnd
    }) {
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

// ---- Laying a page out ------------------------------------------------------------------

struct B<'a> {
    a: &'a App,
    items: Vec<Item>,
    y: i32,
    x0: i32,
    x1: i32,
    card: Option<usize>,
    rows_in_card: usize,
    edits: Edits,
    /// The settings search, lower-cased words (empty: show the page as usual).
    q: Vec<String>,
    /// Where the next card starts if it ends up empty (items, y): set by a heading.
    pending: Option<(usize, i32)>,
    card_mark: (usize, i32),
}

enum Ctl {
    None,
    Seg(Key, &'static [&'static str], usize),
    Switch(Key, bool),
    Dropdown(Act, String),
    Button(Act, String, bool),
}

impl B<'_> {
    fn px(&self, v: i32) -> i32 {
        px(self.a.dpi, v)
    }

    fn push(&mut self, rect: RECT, draw: Draw, act: Option<Act>) {
        self.items.push(Item { rect, draw, act, pane: true });
    }

    /// Whether something labelled `text` matches the settings search (always, with none).
    fn shows(&self, text: &str) -> bool {
        let t = text.to_lowercase();
        self.q.iter().all(|w| t.contains(w.as_str()))
    }

    fn searching(&self) -> bool {
        !self.q.is_empty()
    }

    fn title(&mut self, t: &str) {
        // While searching, the page names are put in by `build`.
        if self.searching() {
            return;
        }
        let r = RECT { left: self.x0, top: self.y, right: self.x1, bottom: self.y + self.px(24) };
        self.push(r, Draw::Text(t.into(), Font::Title, theme::p().text_primary, DT_LEFT | DT_VCENTER), None);
        self.y += self.px(36);
    }

    fn card_begin(&mut self) {
        self.card_mark = self.pending.take().unwrap_or((self.items.len(), self.y));
        self.items.push(Item { rect: RECT::default(), draw: Draw::Card, act: None, pane: true });
        self.card = Some(self.items.len() - 1);
        self.rows_in_card = 0;
        self.y_card_top();
    }

    fn y_card_top(&mut self) {
        if let Some(i) = self.card {
            self.items[i].rect = RECT { left: self.x0, top: self.y, right: self.x1, bottom: self.y };
        }
    }

    fn card_end(&mut self) {
        // A card the search left empty goes, with its heading.
        if self.searching() && self.rows_in_card == 0 {
            self.card = None;
            self.items.truncate(self.card_mark.0);
            self.y = self.card_mark.1;
            return;
        }
        if let Some(i) = self.card.take() {
            self.items[i].rect.bottom = self.y;
        }
        self.y += self.px(14);
    }

    /// A divider before every row but the first in a card; returns the row's top.
    fn row_top(&mut self) -> i32 {
        if self.rows_in_card > 0 {
            let r = RECT { left: self.x0 + self.px(1), top: self.y, right: self.x1 - self.px(1), bottom: self.y + 1 };
            self.push(r, Draw::Line, None);
        }
        self.rows_in_card += 1;
        self.y
    }

    fn ctl_width(&self, c: &Ctl) -> i32 {
        let small = self.a.small_font;
        match c {
            Ctl::None => 0,
            Ctl::Seg(_, opts, _) => {
                opts.iter().map(|o| text_w(small, o) + self.px(20)).sum::<i32>() + self.px(6) + self.px(2) * (opts.len() as i32 - 1)
            }
            Ctl::Switch(..) => self.px(36),
            Ctl::Dropdown(_, t) => text_w(small, t) + self.px(36),
            Ctl::Button(_, t, _) => text_w(small, t) + self.px(26),
        }
    }

    /// Places control `c` right-aligned, vertically centred on `cy`.
    fn place_ctl(&mut self, c: Ctl, right: i32, cy: i32) {
        let w = self.ctl_width(&c);
        let left = right - w;
        match c {
            Ctl::None => {}
            Ctl::Seg(key, opts, value) => {
                let h = self.px(30);
                let track = RECT { left, top: cy - h / 2, right, bottom: cy + h / 2 };
                self.push(track, Draw::SegTrack, None);
                let mut x = left + self.px(3);
                for (i, o) in opts.iter().enumerate() {
                    let bw = text_w(self.a.small_font, o) + self.px(20);
                    let r = RECT { left: x, top: track.top + self.px(3), right: x + bw, bottom: track.bottom - self.px(3) };
                    self.push(r, Draw::SegBtn((*o).into(), i == value), Some(Act::Seg(key, i)));
                    x += bw + self.px(2);
                }
            }
            Ctl::Switch(key, on) => {
                let h = self.px(20);
                let r = RECT { left, top: cy - h / 2, right, bottom: cy + h / 2 };
                self.push(r, Draw::Switch(on), Some(Act::Toggle(key)));
            }
            Ctl::Dropdown(act, t) => {
                let h = self.px(30);
                let r = RECT { left, top: cy - h / 2, right, bottom: cy + h / 2 };
                self.push(r, Draw::Dropdown(t), Some(act));
            }
            Ctl::Button(act, t, accent) => {
                let h = self.px(30);
                let r = RECT { left, top: cy - h / 2, right, bottom: cy + h / 2 };
                self.push(r, Draw::Button(t, accent), Some(act));
            }
        }
    }

    fn row(&mut self, label: &str, hint: Option<&str>, c: Ctl) {
        if !self.shows(&format!("{label} {}", hint.unwrap_or(""))) {
            return;
        }
        let top = self.row_top();
        let h = self.px(if hint.is_some() { 60 } else { 48 });
        let cy = top + h / 2;
        let cw = self.ctl_width(&c);
        let text_right = self.x1 - self.px(14) - cw - self.px(16);
        let p = theme::p();
        if let Some(hint) = hint {
            let l = RECT { left: self.x0 + self.px(14), top: top + self.px(11), right: text_right, bottom: top + self.px(31) };
            self.push(l, Draw::Text(label.into(), Font::Label, p.text_primary, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS), None);
            let hr = RECT { left: l.left, top: l.bottom, right: text_right, bottom: l.bottom + self.px(18) };
            self.push(hr, Draw::Text(hint.into(), Font::Hint, p.text_muted, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS), None);
        } else {
            let l = RECT { left: self.x0 + self.px(14), top, right: text_right, bottom: top + h };
            self.push(l, Draw::Text(label.into(), Font::Label, p.text_primary, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS), None);
        }
        let right = self.x1 - self.px(14);
        self.place_ctl(c, right, cy);
        self.y = top + h;
    }

    /// A small heading above a card.
    fn heading(&mut self, t: &str, upper: bool) {
        self.pending = Some((self.items.len(), self.y));
        let (text, font, color, h) = if upper {
            (t.to_uppercase(), Font::SmallBold, theme::p().text_faint, 22)
        } else {
            (t.to_owned(), Font::Label, theme::p().text_secondary, 30)
        };
        let r = RECT { left: self.x0 + self.px(2), top: self.y, right: self.x1, bottom: self.y + self.px(h - 6) };
        self.push(r, Draw::Text(text, font, color, DT_LEFT | DT_VCENTER), None);
        self.y += self.px(h);
    }

    fn cap_w(&self, t: &str, big: bool) -> i32 {
        let font = if big { self.a.row_font } else { self.a.small_bold_font };
        (text_w(font, t) + self.px(if big { 18 } else { 12 })).max(self.px(if big { 30 } else { 22 }))
    }

    /// Width of caps for `parts` (`None` entries are the word "or" between alternatives).
    fn caps_w(&self, parts: &[Option<String>], big: bool) -> i32 {
        let gap = self.px(4);
        parts
            .iter()
            .map(|p| match p {
                Some(t) => self.cap_w(t, big),
                None => text_w(self.a.small_font, "or") + self.px(8),
            })
            .sum::<i32>()
            + gap * (parts.len() as i32 - 1).max(0)
    }

    /// Key caps ending at `right`, centred on `cy`; returns their left edge.
    fn caps(&mut self, parts: &[Option<String>], right: i32, cy: i32, style: CapStyle, owner: Option<Act>) -> i32 {
        let left = right - self.caps_w(parts, style.big);
        let h = self.px(if style.big { 28 } else { 22 });
        let mut x = left;
        for part in parts {
            match part {
                Some(t) => {
                    let w = self.cap_w(t, style.big);
                    let r = RECT { left: x, top: cy - h / 2, right: x + w, bottom: cy + h / 2 };
                    self.push(r, Draw::Cap(t.clone(), style, owner.clone()), None);
                    x += w;
                }
                None => {
                    let w = text_w(self.a.small_font, "or") + self.px(8);
                    let r = RECT { left: x, top: cy - h / 2, right: x + w, bottom: cy + h / 2 };
                    self.push(r, Draw::Text("or".into(), Font::Hint, theme::p().text_faint, DT_CENTER | DT_VCENTER), None);
                    x += w;
                }
            }
            x += self.px(4);
        }
        left
    }

    /// A shortcut row: the keys are a button that opens the key editor under it.
    fn key_row(&mut self, label: &str, id: usize, combo: &str, default: &str, editing: Option<&KeyEdit>) {
        if !self.shows(&format!("{label} {combo} shortcut key")) {
            return;
        }
        let top = self.row_top();
        let big = id == GLOBAL;
        let h = self.px(if big { 54 } else { 44 });
        let cy = top + h / 2;
        let parts: Vec<Option<String>> = combo.split('+').map(|k| Some(k.to_owned())).collect();
        let changed = !combo.eq_ignore_ascii_case(default);
        let rec = editing.is_some_and(|e| e.id == id);
        let style = CapStyle { big, changed, rec, fixed: false };
        let right = self.x1 - self.px(14);
        let w = self.caps_w(&parts, big) + self.px(8);
        let area =
            RECT { left: right - w, top: cy - self.px(if big { 19 } else { 16 }), right, bottom: cy + self.px(if big { 19 } else { 16 }) };
        self.push(area, Draw::Hover, Some(Act::KeyOpen(id)));
        let left = self.caps(&parts, right - self.px(4), cy, style, Some(Act::KeyOpen(id)));
        let mut text_right = left - self.px(12);
        if changed {
            let d = self.px(28);
            let r = RECT { left: area.left - self.px(4) - d, top: cy - d / 2, right: area.left - self.px(4), bottom: cy + d / 2 };
            self.push(r, Draw::Hover, Some(Act::KeyReset(id)));
            self.push(r, Draw::Glyph('\u{E7A7}', Font::IconSmall, theme::p().text_muted), None);
            text_right = r.left - self.px(8);
        }
        let l = RECT { left: self.x0 + self.px(14), top, right: text_right, bottom: top + h };
        self.push(l, Draw::Text(label.into(), Font::Label, theme::p().text_primary, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS), None);
        self.y = top + h;
        if rec && let Some(ed) = editing {
            self.key_editor(ed);
        }
    }

    /// A shortcut that can't be changed, or a mouse action with its on/off switch.
    fn fixed_row(&mut self, label: &str, keys: &str, switch: Option<(Key, bool)>) {
        if !self.shows(&format!("{label} {keys} shortcut key")) {
            return;
        }
        let top = self.row_top();
        let h = self.px(44);
        let cy = top + h / 2;
        let mut right = self.x1 - self.px(14);
        let on = switch.is_none_or(|(_, on)| on);
        if let Some((key, on)) = switch {
            self.place_ctl(Ctl::Switch(key, on), right, cy);
            right -= self.px(36 + 14);
        }
        let mut parts: Vec<Option<String>> = Vec::new();
        for (i, alt) in keys.split(" / ").enumerate() {
            if i > 0 {
                parts.push(None);
            }
            parts.push(Some(alt.to_owned()));
        }
        let left = self.caps(&parts, right, cy, CapStyle { fixed: true, ..Default::default() }, None);
        let p = theme::p();
        let l = RECT { left: self.x0 + self.px(14), top, right: left - self.px(12), bottom: top + h };
        self.push(
            l,
            Draw::Text(label.into(), Font::Label, if on { p.text_primary } else { p.text_faint }, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS),
            None,
        );
        self.y = top + h;
    }

    /// The key editor: the keys pressed, modifier buttons, what's wrong, Cancel and Save.
    fn key_editor(&mut self, ed: &KeyEdit) {
        let p = theme::p();
        let top = self.y;
        let panel_i = self.items.len();
        self.push(RECT::default(), Draw::Fill(p.bg_canvas, self.px(10)), None);
        let (l, r) = (self.x0 + self.px(26), self.x1 - self.px(26));
        let mut y = top + self.px(12);
        // What's pressed
        let cap = RECT { left: l, top: y, right: r, bottom: y + self.px(54) };
        self.push(cap, Draw::CaptureBox(ed.listen), Some(Act::KeyListen));
        let mut parts: Vec<String> = Vec::new();
        for (bit, n) in
            [(settings::MOD_CONTROL, "Ctrl"), (settings::MOD_SHIFT, "Shift"), (settings::MOD_ALT, "Alt"), (settings::MOD_WIN, "Win")]
        {
            if ed.mods & bit != 0 {
                parts.push(n.into());
            }
        }
        if let Some(name) = ed.key.and_then(settings::key_name) {
            parts.push(name);
        }
        let cy = (cap.top + cap.bottom) / 2;
        if parts.is_empty() {
            self.push(cap, Draw::Text("Press keys · Esc clears".into(), Font::Small, p.text_muted, DT_CENTER | DT_VCENTER), None);
        } else {
            let plus = text_w(self.a.small_font, "+") + self.px(10);
            let total: i32 = parts.iter().map(|t| self.cap_w(t, true)).sum::<i32>() + plus * (parts.len() as i32 - 1);
            let mut x = (cap.left + cap.right - total) / 2;
            for (i, t) in parts.iter().enumerate() {
                if i > 0 {
                    let pr = RECT { left: x, top: cap.top, right: x + plus, bottom: cap.bottom };
                    self.push(pr, Draw::Text("+".into(), Font::Small, p.text_muted, DT_CENTER | DT_VCENTER), None);
                    x += plus;
                }
                let w = self.cap_w(t, true);
                let cr = RECT { left: x, top: cy - self.px(15), right: x + w, bottom: cy + self.px(15) };
                self.push(cr, Draw::Cap(t.clone(), CapStyle { big: true, ..Default::default() }, None), None);
                x += w;
            }
        }
        y = cap.bottom + self.px(10);
        // Modifier buttons
        let gap = self.px(6);
        let bw = (r - l - gap * 3) / 4;
        for (i, (bit, n)) in
            [(settings::MOD_CONTROL, "Ctrl"), (settings::MOD_SHIFT, "Shift"), (settings::MOD_ALT, "Alt"), (settings::MOD_WIN, "Win")]
                .into_iter()
                .enumerate()
        {
            let x = l + (bw + gap) * i as i32;
            let br = RECT { left: x, top: y, right: x + bw, bottom: y + self.px(32) };
            self.push(br, Draw::Toggle(n.into(), ed.mods & bit != 0), Some(Act::KeyMod(bit)));
        }
        y += self.px(32) + self.px(10);
        // What's wrong, Cancel, Save
        let problem = ed.error.clone().or_else(|| key_problem(&self.a.settings, ed));
        let save_w = text_w(self.a.small_font, "Save") + self.px(30);
        let cancel_w = text_w(self.a.small_font, "Cancel") + self.px(26);
        let save = RECT { left: r - save_w, top: y, right: r, bottom: y + self.px(32) };
        let cancel = RECT { left: save.left - self.px(6) - cancel_w, top: y, right: save.left - self.px(6), bottom: y + self.px(32) };
        if problem.is_some() && ed.error.is_none() {
            self.push(save, Draw::ButtonOff("Save".into()), None);
        } else {
            self.push(save, Draw::Button("Save".into(), true), Some(Act::KeySave));
        }
        self.push(cancel, Draw::Button("Cancel".into(), false), Some(Act::KeyCancel));
        if let Some(msg) = problem.filter(|_| ed.key.is_some() || ed.error.is_some()) {
            let mr = RECT { left: l, top: y, right: cancel.left - self.px(10), bottom: y + self.px(32) };
            self.push(mr, Draw::Text(msg, Font::Small, theme::rgb(0xf0, 0x60, 0x7a), DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS), None);
        }
        let bottom = y + self.px(32) + self.px(12);
        self.items[panel_i].rect = RECT { left: self.x0 + self.px(14), top, right: self.x1 - self.px(14), bottom };
        self.y = bottom + self.px(12);
    }

    /// A label on its own line at the top of a tall row (the row's body follows).
    fn row_label(&mut self, label: &str) {
        let top = self.row_top();
        let l = RECT { left: self.x0 + self.px(14), top: top + self.px(12), right: self.x1 - self.px(14), bottom: top + self.px(32) };
        self.push(l, Draw::Text(label.into(), Font::Label, theme::p().text_primary, DT_LEFT | DT_VCENTER), None);
        self.y = l.bottom + self.px(10);
    }
}

enum KRow {
    /// A changeable shortcut: its `settings::ACTIONS` id.
    Edit(&'static str),
    /// (what it does, keys; " / " between alternatives).
    Fixed(&'static str, &'static str),
    Mouse(&'static str, &'static str, Key),
    /// An on/off setting among the shortcuts: (label, hint).
    Switch(&'static str, &'static str, Key),
}

const SHORTCUT_GROUPS: [(&str, &[KRow]); 6] = [
    (
        "Opening",
        &[KRow::Edit("open"), KRow::Edit("reveal"), KRow::Fixed("Open result 1–9", "Ctrl+1…9"), KRow::Edit("term"), KRow::Edit("props")],
    ),
    (
        "Files",
        &[
            KRow::Edit("copy"),
            KRow::Edit("paste"),
            KRow::Edit("dup"),
            KRow::Edit("delete"),
            KRow::Switch("Delete key works", "Off: the Delete key does nothing in the results", Key::DeleteWorks),
        ],
    ),
    ("Copying paths", &[KRow::Edit("copydir"), KRow::Edit("copyname")]),
    (
        "Moving around",
        &[
            KRow::Fixed("Move up / down", "↑ ↓"),
            KRow::Fixed("Next / previous result", "Ctrl+Tab / Ctrl+Shift+Tab"),
            KRow::Edit("focus"),
            KRow::Fixed("Go to filter 1–9", "Alt+1…9"),
            KRow::Fixed("Past searches", "↑ ↓ in empty box"),
            KRow::Edit("preview"),
        ],
    ),
    (
        "Window",
        &[
            KRow::Fixed("Clear search, then hide", "Esc"),
            KRow::Fixed("Undo", "Ctrl+Z"),
            KRow::Fixed("Redo", "Ctrl+Y / Ctrl+Shift+Z"),
            KRow::Fixed("Bigger / smaller", "Ctrl+plus / Ctrl+minus"),
            KRow::Edit("settings"),
        ],
    ),
    (
        "Mouse",
        &[
            KRow::Mouse("Open", "Double-click", Key::MouseOpen),
            KRow::Mouse("Show in folder", "Right-click", Key::MouseReveal),
            KRow::Mouse("Show Explorer menu", "Shift+Right-click", Key::MouseMenu),
            KRow::Mouse("Copy full path", "Double-click path", Key::MouseCopy),
        ],
    ),
];

/// Keys Quick Search keeps for itself: they can't be given to a shortcut.
fn fixed_keys() -> Vec<String> {
    let mut v: Vec<String> = [
        "Ctrl+Z",
        "Ctrl+Y",
        "Ctrl+Shift+Z",
        "Ctrl+Tab",
        "Ctrl+Shift+Tab",
        "Esc",
        "↑",
        "↓",
        "Tab",
        "Shift+Tab",
        "Ctrl+=",
        "Ctrl+-",
        "Ctrl+0",
        "F5",
        "Ctrl+A",
    ]
    .iter()
    .map(|k| (*k).to_owned())
    .collect();
    for d in '1'..='9' {
        v.push(format!("Ctrl+{d}"));
        v.push(format!("Alt+{d}"));
    }
    v
}

fn canonical(k: &str) -> Option<String> {
    settings::parse_combo(k).map(|(m, v)| settings::combo_text(m, v))
}

/// Why the key editor's shortcut can't be saved (`None`: it can).
fn key_problem(s: &Settings, ed: &KeyEdit) -> Option<String> {
    let Some(vk) = ed.key else { return Some("Press the key you want.".into()) };
    let combo = settings::combo_text(ed.mods, vk);
    if ed.id == GLOBAL {
        if ed.mods == 0 {
            return Some("Add Ctrl, Alt, Shift or Win so normal typing still works.".into());
        }
    } else {
        // Delete is fine for "Move to Recycle Bin": in the search box it still deletes text.
        let types = matches!(vk, 0x30..=0x39 | 0x41..=0x5A | 0xBA..=0xC0 | 0xDB..=0xDE | 0x08 | 0x2E)
            && !(vk == 0x2E && ed.id == settings::action("delete"));
        if types && ed.mods & (settings::MOD_CONTROL | settings::MOD_ALT | settings::MOD_WIN) == 0 {
            return Some("That key types in the search box. Add Ctrl or Alt.".into());
        }
        if fixed_keys().iter().any(|k| canonical(k).as_deref() == Some(combo.as_str())) {
            return Some(format!("{combo} is already used by Quick Search."));
        }
        if canonical(&s.hotkey).as_deref() == Some(combo.as_str()) {
            return Some(format!("{combo} is your open/close shortcut."));
        }
    }
    for (i, k) in s.keys.iter().enumerate() {
        if i != ed.id && canonical(k).as_deref() == Some(combo.as_str()) {
            return Some(format!("{combo} is already used for “{}”.", settings::ACTIONS[i].1));
        }
    }
    None
}

/// Is one of Settings' text boxes focused (Ctrl+Z there undoes its typing)?
pub(super) fn typing() -> bool {
    let f = unsafe { GetFocus() };
    with(|a| [a.sheet.ex_edit, a.sheet.hex_edit, a.sheet.min_edit, a.sheet.find_edit].contains(&f)).unwrap_or(false)
}

/// Is a shortcut being recorded (keys go to the editor, not to Quick Search)?
pub(super) fn recording() -> bool {
    with(|a| a.sheet.open && a.sheet.key_edit.is_some()).unwrap_or(false)
}

/// Closes the key editor. The open/close shortcut was switched off while recording: back on.
pub(super) fn end_edit(main: HWND) {
    if with(|a| a.sheet.key_edit.take()).flatten().is_some_and(|e| e.id == GLOBAL) {
        unsafe {
            let _ = UnregisterHotKey(Some(main), HOTKEY_ID);
        }
        register_hotkey(main);
    }
}

/// A key pressed while the editor listens.
fn record_key(vk: u16) {
    sfx(Sfx::Tick);
    let held = [
        (VK_CONTROL, settings::MOD_CONTROL),
        (VK_SHIFT, settings::MOD_SHIFT),
        (VK_MENU, settings::MOD_ALT),
        (VK_LWIN, settings::MOD_WIN),
        (VK_RWIN, settings::MOD_WIN),
    ]
    .iter()
    .filter(|(k, _)| key_down(*k))
    .fold(0, |m, (_, b)| m | b);
    with(|a| {
        let Some(ed) = a.sheet.key_edit.as_mut() else { return };
        ed.error = None;
        ed.listen = true;
        match vk {
            0x1B => {
                ed.mods = 0;
                ed.key = None;
                ed.clicked = None;
            }
            0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5 => ed.mods = ed.clicked.unwrap_or(0) | held,
            _ if settings::key_name(vk).is_some() => {
                // Number-pad digits are saved as the number-row ones (both work).
                ed.key = Some(if (0x60..=0x69).contains(&vk) { vk - 0x30 } else { vk });
                ed.mods = ed.clicked.unwrap_or(0) | held;
                ed.clicked = None;
            }
            _ => {}
        }
    });
    redraw();
}

fn accent_index(s: &Settings) -> Option<usize> {
    theme::ACCENTS.iter().position(|(n, _, _)| n.eq_ignore_ascii_case(&s.accent))
}

/// The accent colour a setting names (a preset or `#rrggbb`), blue if it's neither.
pub(super) fn accent_color(name: &str) -> COLORREF {
    theme::ACCENTS
        .iter()
        .find(|(n, _, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, _, c)| *c)
        .or_else(|| theme::parse_hex(name))
        .unwrap_or(theme::ACCENTS[0].2)
}

fn build(a: &App, sh: &Sheet, w: i32, h: i32) -> (Vec<Item>, Edits, RECT, i32) {
    let dpi = a.dpi;
    let p = theme::p();
    let mut items: Vec<Item> = Vec::new();
    let strip_h = 0;

    // Left nav
    let nav_w = px(dpi, 188);
    let nav = RECT { left: 0, top: strip_h, right: nav_w, bottom: h };
    items.push(Item { rect: nav, draw: Draw::Fill(p.bg_chrome, 0), act: None, pane: false });
    let mut y = strip_h + px(dpi, 10);
    let back = RECT { left: px(dpi, 8), top: y, right: nav_w - px(dpi, 8), bottom: y + px(dpi, 30) };
    items.push(Item { rect: back, draw: Draw::Nav("←  Back".into(), false), act: Some(Act::Back), pane: false });
    y = back.bottom + px(dpi, 8);
    // Search settings
    let find = RECT { left: px(dpi, 8), top: y, right: nav_w - px(dpi, 8), bottom: y + px(dpi, 32) };
    items.push(Item { rect: find, draw: Draw::Box, act: None, pane: false });
    let find_edit = RECT { left: find.left + px(dpi, 22), ..find };
    items.push(Item {
        rect: RECT { left: find.left + px(dpi, 4), right: find.left + px(dpi, 26), ..find },
        draw: Draw::Glyph('\u{E721}', Font::IconSmall, p.text_muted),
        act: None,
        pane: false,
    });
    y = find.bottom + px(dpi, 8);
    let searching = !sh.query.trim().is_empty();
    for (page, label) in PAGES {
        let r = RECT { left: px(dpi, 8), top: y, right: nav_w - px(dpi, 8), bottom: y + px(dpi, 34) };
        items.push(Item { rect: r, draw: Draw::Nav(label.into(), page == sh.page && !searching), act: Some(Act::Page(page)), pane: false });
        y = r.bottom + px(dpi, 2);
    }
    let div = RECT { left: nav_w - 1, top: strip_h, right: nav_w, bottom: h };
    items.push(Item { rect: div, draw: Draw::Fill(p.divider, 0), act: None, pane: false });

    // The page, in a column at most 640 wide
    let pane = RECT { left: nav_w, top: strip_h, right: w, bottom: h };
    let x0 = nav_w + px(dpi, 24);
    let x1 = (w - px(dpi, 24)).min(x0 + px(dpi, 640)).max(x0 + px(dpi, 200));
    let q: Vec<String> = sh.query.to_lowercase().split_whitespace().map(str::to_owned).collect();
    let mut b = B {
        a,
        items: Vec::new(),
        y: strip_h + px(dpi, 18) - sh.scroll,
        x0,
        x1,
        card: None,
        rows_in_card: 0,
        edits: Edits::default(),
        q,
        pending: None,
        card_mark: (0, 0),
    };
    b.edits.find = Some(find_edit);
    if let Some(e) = &a.settings_error {
        b.card_begin();
        b.row(
            "Couldn't save your settings",
            Some(&format!("{e}. Your changes work until Quick Search closes.")),
            Ctl::Button(Act::SaveRetry, "Try again".into(), true),
        );
        b.card_end();
    }
    if b.searching() {
        // Matching settings from every page, under each page's name.
        for (page, label) in PAGES {
            let mark = (b.items.len(), b.y);
            let r = RECT { left: b.x0, top: b.y, right: b.x1, bottom: b.y + b.px(24) };
            b.push(r, Draw::Text(label.into(), Font::Title, p.text_primary, DT_LEFT | DT_VCENTER), None);
            b.y += b.px(36);
            let after = b.items.len();
            page_body(&mut b, sh, page);
            if b.items.len() == after {
                b.items.truncate(mark.0);
                b.y = mark.1;
            }
        }
        if b.items.is_empty() {
            let r = RECT { left: b.x0, top: b.y, right: b.x1, bottom: b.y + b.px(40) };
            let t = format!("No settings match “{}”", sh.query.trim());
            b.push(r, Draw::Text(t, Font::Label, p.text_muted, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS), None);
            b.y = r.bottom;
        }
    } else {
        page_body(&mut b, sh, sh.page);
    }
    let content_bottom = b.y + sh.scroll + px(dpi, 24);
    let max_scroll = (content_bottom - h).max(0);
    let edits = b.edits;
    items.extend(b.items);
    (items, edits, pane, max_scroll)
}

/// One page's cards. While searching, rows that don't match leave themselves out.
fn page_body(b: &mut B<'_>, sh: &Sheet, page: Page) {
    let a = b.a;
    let s = &a.settings;
    let p = theme::p();
    match page {
        Page::Appearance => {
            b.title("Appearance");
            b.card_begin();
            let theme_i = match s.theme {
                settings::Theme::Dark => 0,
                settings::Theme::Light => 1,
                settings::Theme::System => 2,
            };
            b.row("Theme", None, Ctl::Seg(Key::Theme, &["Dark", "Light", "Match Windows"], theme_i));
            if b.shows("Accent colour color") {
                b.row_label("Accent colour");
                let sz = b.px(26);
                let mut x = b.x0 + b.px(14);
                let sel = accent_index(s);
                for (i, (_, _, c)) in theme::ACCENTS.iter().enumerate() {
                    let r = RECT { left: x, top: b.y, right: x + sz, bottom: b.y + sz };
                    b.push(r, Draw::Swatch(*c, sel == Some(i)), Some(Act::Accent(i)));
                    x += sz + b.px(8);
                }
                let r = RECT { left: x, top: b.y, right: x + sz, bottom: b.y + sz };
                let custom = if sel.is_none() { theme::parse_hex(&s.accent) } else { None };
                b.push(r, Draw::Rainbow(sel.is_none(), custom), Some(Act::Rainbow));
                b.y += sz + b.px(14);
                if sh.wheel_open {
                    let d = b.px(170);
                    let wr = RECT { left: b.x0 + b.px(14), top: b.y, right: b.x0 + b.px(14) + d, bottom: b.y + d };
                    b.push(wr, Draw::Wheel, Some(Act::Wheel));
                    let cx = wr.right + b.px(22);
                    let cr = (b.x1 - b.px(14)).min(cx + b.px(220));
                    let lab = RECT { left: cx, top: b.y + b.px(6), right: cr, bottom: b.y + b.px(24) };
                    b.push(lab, Draw::Text("Brightness".into(), Font::Hint, p.text_muted, DT_LEFT | DT_VCENTER), None);
                    let bar = RECT { left: cx, top: lab.bottom + b.px(6), right: cr, bottom: lab.bottom + b.px(28) };
                    b.push(bar, Draw::Bright, Some(Act::Bright));
                    let pv = RECT { left: cx, top: bar.bottom + b.px(16), right: cx + b.px(30), bottom: bar.bottom + b.px(46) };
                    b.push(pv, Draw::Fill(theme::hsl(sh.hsl.0, sh.hsl.1, sh.hsl.2), b.px(8)), None);
                    let hr = RECT { left: pv.right + b.px(10), top: pv.top, right: pv.right + b.px(120), bottom: pv.bottom };
                    b.push(hr, Draw::Box, None);
                    b.edits.hex = Some(hr);
                    let done = RECT { left: cx, top: pv.bottom + b.px(18), right: cx + b.px(80), bottom: pv.bottom + b.px(50) };
                    b.push(done, Draw::Button("Done".into(), true), Some(Act::ColorDone));
                    b.y = wr.bottom + b.px(16);
                }
            }
            b.row("Row size", None, Ctl::Seg(Key::Rows, &["Compact", "Comfortable"], if s.compact { 0 } else { 1 }));
            b.row("Striped rows", None, Ctl::Switch(Key::Striped, s.striped));
            b.card_end();
        }
        Page::Results => {
            b.title("Results");
            b.card_begin();
            let pv = match s.preview {
                PreviewMode::Off => 0,
                PreviewMode::Space => 1,
                PreviewMode::Always => 2,
            };
            b.row("Preview pane", None, Ctl::Seg(Key::Preview, &["Off", "On Space", "Always"], pv));
            b.row("Size column", None, Ctl::Switch(Key::SizeCol, s.show_size));
            b.row("Modified column", None, Ctl::Switch(Key::ModCol, s.show_modified));
            b.card_end();
        }
        Page::Shortcut => {
            let ed = sh.key_edit.as_ref();
            b.title("Shortcut");
            b.card_begin();
            b.key_row("Open and close Quick Search", GLOBAL, &s.hotkey, "Alt+Space", ed);
            b.card_end();
            if !b.searching() {
                b.heading("All shortcuts", false);
                b.pending = None;
            }
            for (group, rows) in SHORTCUT_GROUPS {
                b.heading(group, true);
                b.card_begin();
                for row in rows.iter() {
                    match *row {
                        KRow::Edit(id) => {
                            let i = settings::action(id);
                            let (_, label, default) = settings::ACTIONS[i];
                            let combo = s.keys.get(i).map(String::as_str).unwrap_or(default);
                            b.key_row(label, i, combo, default, ed);
                        }
                        KRow::Fixed(label, keys) => b.fixed_row(label, keys, None),
                        KRow::Switch(label, hint, key) => b.row(label, Some(hint), Ctl::Switch(key, s.del_key)),
                        KRow::Mouse(label, keys, key) => {
                            let on = match key {
                                Key::MouseOpen => s.mouse_open,
                                Key::MouseReveal => s.mouse_reveal,
                                Key::MouseMenu => s.mouse_menu,
                                _ => s.mouse_copy,
                            };
                            b.fixed_row(label, keys, Some((key, on)));
                        }
                    }
                }
                b.card_end();
            }
        }
        Page::Filters => {
            b.title("Filter bar");
            if b.shows("Filter bar order types reorder hide show") {
                let hr = RECT { left: b.x0 + b.px(2), top: b.y - b.px(8), right: b.x1, bottom: b.y + b.px(10) };
                b.push(hr, Draw::Text("Drag to reorder, or use the arrows.".into(), Font::Hint, p.text_muted, DT_LEFT | DT_VCENTER), None);
                b.y += b.px(18);
                let draft = sh.types_draft.clone().unwrap_or_else(|| s.types.clone());
                let n = draft.len();
                b.card_begin();
                for (i, (id, on)) in draft.iter().enumerate() {
                    let top = b.row_top();
                    let h = b.px(44);
                    let cy = top + h / 2;
                    let row = RECT { left: b.x0 + b.px(1), top, right: b.x1 - b.px(1), bottom: top + h };
                    b.push(row, Draw::Hover, Some(Act::TypeDrag(i)));
                    if sh.drop_at == Some(i) || (sh.drop_at == Some(n) && i + 1 == n) {
                        let ly = if sh.drop_at == Some(i) { top } else { top + h - b.px(2) };
                        let lr = RECT { left: b.x0 + b.px(8), top: ly, right: b.x1 - b.px(8), bottom: ly + b.px(2) };
                        b.push(lr, Draw::Fill(p.accent, 0), None);
                    }
                    let gr = RECT { left: b.x0 + b.px(12), top, right: b.x0 + b.px(30), bottom: top + h };
                    b.push(gr, Draw::Text("⋮⋮".into(), Font::Small, p.text_faint, DT_CENTER | DT_VCENTER), None);
                    let d = b.px(18);
                    let cr = RECT { left: b.x0 + b.px(38), top: cy - d / 2, right: b.x0 + b.px(38) + d, bottom: cy + d / 2 };
                    let locked = id == "all";
                    b.push(cr, Draw::Check(*on, locked), if locked { None } else { Some(Act::TypeTick(i)) });
                    let label = settings::TYPES.iter().find(|(t, _, _)| t == id).map(|(_, l, _)| *l).unwrap_or("?");
                    let lr = RECT { left: cr.right + b.px(12), top, right: b.x1 - b.px(100), bottom: top + h };
                    b.push(
                        lr,
                        Draw::Text(label.into(), Font::Label, if *on { p.text_primary } else { p.text_muted }, DT_LEFT | DT_VCENTER),
                        None,
                    );
                    let aw = b.px(30);
                    let down = RECT { left: b.x1 - b.px(14) - aw, top: cy - b.px(14), right: b.x1 - b.px(14), bottom: cy + b.px(14) };
                    let up = RECT { left: down.left - b.px(6) - aw, right: down.left - b.px(6), ..down };
                    for (r, dir, t, ok) in [(up, -1, "↑", i > 0), (down, 1, "↓", i + 1 < n)] {
                        if ok {
                            b.push(r, Draw::Button(t.into(), false), Some(Act::TypeMove(i, dir)));
                        } else {
                            b.push(r, Draw::ButtonOff(t.into()), None);
                        }
                    }
                    b.y = top + h;
                }
                b.card_end();
                // Save bar
                let dirty = sh.types_draft.as_ref().is_some_and(|d| *d != s.types);
                let bh = b.px(32);
                let y = b.y - b.px(4);
                let reset_w = text_w(a.small_font, "Reset to default") + b.px(26);
                b.push(
                    RECT { left: b.x0, top: y, right: b.x0 + reset_w, bottom: y + bh },
                    Draw::Button("Reset to default".into(), false),
                    Some(Act::TypesReset),
                );
                let save_w = text_w(a.small_font, "Save") + b.px(30);
                let save = RECT { left: b.x1 - save_w, top: y, right: b.x1, bottom: y + bh };
                if dirty {
                    b.push(save, Draw::Button("Save".into(), true), Some(Act::TypesSave));
                    let cw = text_w(a.small_font, "Cancel") + b.px(26);
                    let cancel = RECT { left: save.left - b.px(6) - cw, top: y, right: save.left - b.px(6), bottom: y + bh };
                    b.push(cancel, Draw::Button("Cancel".into(), false), Some(Act::TypesCancel));
                    let ur = RECT { left: b.x0 + reset_w + b.px(10), top: y, right: cancel.left - b.px(10), bottom: y + bh };
                    b.push(ur, Draw::Text("Unsaved changes".into(), Font::Small, p.accent_text, DT_RIGHT | DT_VCENTER), None);
                } else {
                    b.push(save, Draw::ButtonOff("Save".into()), None);
                }
                b.y = y + bh + b.px(16);
            }
            b.card_begin();
            b.row("Counts on type filters", None, Ctl::Switch(Key::Counts, s.type_counts));
            b.card_end();
        }
        Page::Search => {
            b.title("Search");
            b.card_begin();
            b.row("Allow small typos", Some("“ntoepad” still finds Notepad."), Ctl::Switch(Key::Fuzzy, s.fuzzy));
            b.row("Include hidden and system files", None, Ctl::Switch(Key::Hidden, s.hidden));
            if b.shows("Never show results from exclude hide folders") {
                b.row_label("Never show results from");
                // Add box on top, so new folders appear right under it.
                let rh = b.px(32);
                let add_w = text_w(a.small_font, "Add") + b.px(28);
                let browse_w = text_w(a.small_font, "Browse…") + b.px(26);
                let right = b.x1 - b.px(14);
                let add = RECT { left: right - add_w, top: b.y, right, bottom: b.y + rh };
                let browse = RECT { left: add.left - b.px(6) - browse_w, top: b.y, right: add.left - b.px(6), bottom: b.y + rh };
                b.push(add, Draw::Button("Add".into(), true), Some(Act::ExAdd));
                b.push(browse, Draw::Button("Browse…".into(), false), Some(Act::ExBrowse));
                let er = RECT { left: b.x0 + b.px(14), top: b.y, right: browse.left - b.px(6), bottom: b.y + rh };
                b.push(er, Draw::Box, None);
                b.edits.exclude = Some(er);
                b.y += rh + b.px(10);
                let mut rows: Vec<(String, String, bool)> =
                    s.excludes_added.iter().rev().map(|f| (f.clone(), "Added by you".to_owned(), true)).collect();
                for (f, why) in settings::EXCLUDE_DEFAULTS {
                    let on = !s.excludes_off.iter().any(|o| o.eq_ignore_ascii_case(f));
                    rows.push((f.to_owned(), if on { why.to_owned() } else { "Not hidden".to_owned() }, on));
                }
                let list_top = b.y;
                for (i, (f, why, on)) in rows.into_iter().enumerate() {
                    let top = b.y;
                    let rh = b.px(46);
                    if i > 0 {
                        let r = RECT { left: b.x0 + b.px(14), top, right: b.x1 - b.px(14), bottom: top + 1 };
                        b.push(r, Draw::Line, None);
                    }
                    let fg = if on { p.text_primary } else { p.text_faint };
                    let ic = RECT { left: b.x0 + b.px(22), top, right: b.x0 + b.px(42), bottom: top + rh };
                    b.push(ic, Draw::Glyph('\u{E8B7}', Font::Icon, if on { p.text_muted } else { p.text_faint }), None);
                    let btn_text = if on { "Remove" } else { "Add back" };
                    let bw = text_w(a.small_font, btn_text) + b.px(24);
                    let br = RECT {
                        left: b.x1 - b.px(22) - bw,
                        top: top + (rh - b.px(28)) / 2,
                        right: b.x1 - b.px(22),
                        bottom: top + (rh + b.px(28)) / 2,
                    };
                    let act = if on { Act::ExRemove(f.clone()) } else { Act::ExAddBack(f.clone()) };
                    b.push(br, Draw::Button(btn_text.into(), false), Some(act));
                    let tl = ic.right + b.px(10);
                    let pr = RECT { left: tl, top: top + b.px(6), right: br.left - b.px(10), bottom: top + b.px(25) };
                    b.push(pr, Draw::Text(f, Font::Label, fg, DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS), None);
                    let wr = RECT { left: tl, top: pr.bottom, right: br.left - b.px(10), bottom: pr.bottom + b.px(16) };
                    b.push(wr, Draw::Text(why, Font::Hint, p.text_muted, DT_LEFT | DT_VCENTER), None);
                    b.y = top + rh;
                }
                let _ = list_top;
                b.y += b.px(8);
            }
            b.card_end();
        }
        Page::General => {
            b.title("General");
            b.card_begin();
            b.row("When it opens", None, Ctl::Seg(Key::Open, &["Where you left off", "Start fresh"], if s.start_fresh { 1 } else { 0 }));
            if s.start_fresh {
                let preset = KEEP_PRESETS.iter().find(|(k, _)| *k == s.keep_filter).map(|(_, l)| *l);
                b.row("Keep the last type filter", None, Ctl::Dropdown(Act::KeepMenu, preset.unwrap_or("Custom…").to_owned()));
                if preset.is_none()
                    && b.shows("Keep the last type filter custom time")
                    && let KeepFilter::Minutes(m) = s.keep_filter
                {
                    let (_, unit) = split_minutes(m);
                    let top = b.row_top();
                    let hgt = b.px(48);
                    let l = RECT { left: b.x0 + b.px(14), top, right: b.x0 + b.px(200), bottom: top + hgt };
                    b.push(l, Draw::Text("Custom time".into(), Font::Label, p.text_primary, DT_LEFT | DT_VCENTER), None);
                    let ut = UNITS[unit].0.to_owned();
                    let uw = text_w(a.small_font, &ut) + b.px(36);
                    let right = b.x1 - b.px(14);
                    let cy = top + hgt / 2;
                    let ur = RECT { left: right - uw, top: cy - b.px(15), right, bottom: cy + b.px(15) };
                    b.push(ur, Draw::Dropdown(ut), Some(Act::UnitMenu));
                    let mr = RECT { left: ur.left - b.px(8) - b.px(70), top: ur.top, right: ur.left - b.px(8), bottom: ur.bottom };
                    b.push(mr, Draw::Box, None);
                    b.edits.minutes = Some(mr);
                    b.y = top + hgt;
                }
            }
            b.row("Keep running in the tray after closing", Some("So the shortcut still works."), Ctl::Switch(Key::KeepTray, s.keep_tray));
            let auto = settings::autostart_enabled();
            b.row("Open when your PC starts", None, Ctl::Switch(Key::Autostart, auto));
            if auto {
                b.row("Open hidden in the tray", None, Ctl::Switch(Key::StartTray, s.start_tray));
            }
            b.row("Hide when I click away", None, Ctl::Switch(Key::ClickAway, s.click_away));
            b.row("Esc clears filters too", None, Ctl::Switch(Key::EscFilters, s.esc_clears_filters));
            b.row("Esc closes Quick Search", Some("Once the search box and filters are empty"), Ctl::Switch(Key::EscHides, s.esc_hides));
            b.row("Close after opening a folder", Some("Opening a file always closes it"), Ctl::Switch(Key::FolderHide, s.hide_on_folder));
            b.card_end();
            b.heading("Sounds", true);
            b.card_begin();
            b.row("Sounds", None, Ctl::Switch(Key::Sound, s.sound));
            if s.sound {
                if b.shows("Volume sound") {
                    let top = b.row_top();
                    let h = b.px(48);
                    let l = RECT { left: b.x0 + b.px(14), top, right: b.x0 + b.px(200), bottom: top + h };
                    b.push(l, Draw::Text("Volume".into(), Font::Label, p.text_primary, DT_LEFT | DT_VCENTER), None);
                    let right = b.x1 - b.px(14);
                    let cy = top + h / 2;
                    let sr = RECT { left: right - b.px(220), top: cy - b.px(11), right, bottom: cy + b.px(11) };
                    b.push(sr, Draw::Slider((s.volume.clamp(10, 100) - 10) as f32 / 90.0), Some(Act::Volume));
                    b.y = top + h;
                }
                b.row("Sound when hovering", None, Ctl::Switch(Key::SoundHover, s.sound_hover));
            }
            b.card_end();
        }
        Page::About => {
            b.title("About & updates");
            b.card_begin();
            let info = sh.status_line.clone().unwrap_or_else(|| "Asking the search service…".into());
            b.row(&format!("Quick Search {}", updater::current()), Some(&info), Ctl::None);
            b.row("Check for updates automatically", None, Ctl::Switch(Key::Updates, s.auto_updates));
            let (msg, hint) = match (a.available_update, a.update_state) {
                (_, UpdateState::Checking) => ("Checking for updates…".to_owned(), None),
                (_, UpdateState::Downloading(v)) => (format!("Downloading v{v}…"), None),
                (Some(v), _) => (format!("Version {v} is ready"), Some("Check now installs it.")),
                (None, _) => ("Updates".to_owned(), None),
            };
            b.row(&msg, hint, Ctl::Button(Act::CheckNow, "Check now".into(), true));
            b.row(
                "Something not working?",
                Some("Copies versions, drives and recent crashes (no file names) to paste in a message"),
                Ctl::Button(
                    Act::CopyReport,
                    if sh.report_copied { "Copied, paste it in a message" } else { "Copy problem report" }.into(),
                    false,
                ),
            );
            b.card_end();
        }
    }
}

// ---- Painting ---------------------------------------------------------------------------

fn font_of(a: &App, f: Font) -> HFONT {
    match f {
        Font::Title => a.semi_font,
        Font::Label => a.row_font,
        Font::Hint => a.small_font,
        Font::Small => a.small_font,
        Font::SmallBold => a.small_bold_font,
        Font::Icon => a.icon_font,
        Font::IconSmall => a.icon_small_font,
    }
}

/// Paints a hue/saturation disc (lightness `l`) into `r`, outside the circle in `bg`.
/// With `swatch` (a corner radius) it paints a rainbow rounded square instead, like the accent swatches.
unsafe fn paint_wheel(hdc: HDC, r: RECT, l: f32, bg: COLORREF, swatch: Option<f32>) {
    let conic = swatch.is_some();
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    if w <= 0 || h <= 0 {
        return;
    }
    let mut px_buf = vec![0u32; (w * h) as usize];
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let rad = cx.min(cy);
    let bgc = bg.0;
    for y in 0..h {
        for x in 0..w {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let d = (dx * dx + dy * dy).sqrt();
            let outside = match swatch {
                // Distance past the rounded corner's centre, on each axis.
                Some(rc) => {
                    let qx = (dx.abs() - (cx - rc)).max(0.0);
                    let qy = (dy.abs() - (cy - rc)).max(0.0);
                    qx * qx + qy * qy > rc * rc
                }
                None => d > rad,
            };
            let c = if outside {
                bgc
            } else {
                let hue = (dy.atan2(dx).to_degrees() + 360.0) % 360.0;
                let sat = if conic { 85.0 } else { (d / rad * 100.0).min(100.0) };
                theme::hsl(hue, sat, l).0
            };
            // COLORREF is 0x00BBGGRR; a DIB pixel is 0x00RRGGBB.
            px_buf[(y * w + x) as usize] = ((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff);
        }
    }
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        StretchDIBits(hdc, r.left, r.top, w, h, 0, 0, w, h, Some(px_buf.as_ptr() as *const c_void), &bi, DIB_RGB_COLORS, SRCCOPY);
    }
}

unsafe fn paint_sheet(hwnd: HWND, hdc: HDC) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let (w, h) = (rc.right, rc.bottom);
    if w <= 0 || h <= 0 {
        return;
    }
    let Some((items, edits, pane, max_scroll)) = with(|a| build(a, &a.sheet, w, h)) else { return };
    let Some((dpi, hover, hsl, fonts, focus)) = with(|a| {
        let fonts: Vec<HFONT> = [Font::Title, Font::Label, Font::Hint, Font::Small, Font::SmallBold, Font::Icon, Font::IconSmall]
            .iter()
            .map(|f| font_of(a, *f))
            .collect();
        (a.dpi, a.sheet.hover.clone(), a.sheet.hsl, fonts, a.sheet.focus.clone().filter(|_| a.sheet.kbd))
    }) else {
        return;
    };
    let font = |f: Font| fonts[f as usize];
    let p = theme::p();
    unsafe {
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, bmp.into());
        theme::fill_rect_color(mem, &rc, p.bg_canvas);
        // Strip background (One bar)
        theme::fill_rect_color(mem, &RECT { left: 0, top: 0, right: w, bottom: pane.top }, p.bg_chrome);
        if pane.top > 0 {
            theme::fill_rect_color(mem, &RECT { left: 0, top: pane.top - 1, right: w, bottom: pane.top }, p.divider);
        }
        let mut clipped = false;
        for it in &items {
            if it.pane && !clipped {
                let _ = IntersectClipRect(mem, pane.left, pane.top, pane.right, pane.bottom);
                clipped = true;
            }
            if it.pane && (it.rect.bottom < pane.top || it.rect.top > pane.bottom) {
                continue;
            }
            let hov = it.act.is_some() && hover == it.act;
            let r = it.rect;
            match &it.draw {
                Draw::Fill(c, rad) => {
                    if *rad > 0 {
                        theme::fill_round_rect(mem, &r, *rad, *c, None);
                    } else {
                        theme::fill_rect_color(mem, &r, *c);
                    }
                }
                Draw::Card => theme::fill_round_rect(mem, &r, px(dpi, 12), p.bg_card, Some(p.divider)),
                Draw::Line => theme::fill_rect_color(mem, &r, p.divider),
                Draw::Text(t, f, c, flags) => draw_label(mem, t, r, font(*f), *c, *flags),
                Draw::Nav(t, on) => {
                    if *on {
                        // Grey fill with a full-height accent bar, rounded with the row's left corners.
                        theme::fill_round_rect(mem, &r, px(dpi, 8), p.bg_active, None);
                        let saved = windows::Win32::Graphics::Gdi::SaveDC(mem);
                        let _ = IntersectClipRect(mem, r.left, r.top, r.left + px(dpi, 4), r.bottom);
                        theme::fill_round_rect(mem, &r, px(dpi, 8), p.accent, None);
                        let _ = windows::Win32::Graphics::Gdi::RestoreDC(mem, saved);
                    } else if hov {
                        theme::fill_round_rect(mem, &r, px(dpi, 8), p.bg_elev, None);
                    }
                    let tr = RECT { left: r.left + px(dpi, 12), ..r };
                    let fg = if *on || hov { p.text_primary } else { p.text_secondary };
                    draw_label(mem, t, tr, font(Font::Label), fg, DT_LEFT | DT_VCENTER);
                }
                Draw::Switch(on) => {
                    let (bg, knob) = if *on { (p.accent, p.accent_fg) } else { (p.bg_elev, p.text_muted) };
                    let bg = if hov && !*on { p.bg_active } else { bg };
                    theme::fill_round_rect(mem, &r, r.bottom - r.top, bg, Some(if *on { p.accent } else { p.input_border }));
                    let d = r.bottom - r.top - px(dpi, 6);
                    let kx = if *on { r.right - px(dpi, 3) - d } else { r.left + px(dpi, 3) };
                    let k = RECT { left: kx, top: r.top + px(dpi, 3), right: kx + d, bottom: r.top + px(dpi, 3) + d };
                    theme::fill_round_rect(mem, &k, d, knob, None);
                }
                Draw::SegTrack => theme::fill_round_rect(mem, &r, px(dpi, 9), p.bg_canvas, None),
                Draw::SegBtn(t, on) => {
                    if *on {
                        theme::fill_round_rect(mem, &r, px(dpi, 7), p.accent, None);
                        draw_label(mem, t, r, font(Font::SmallBold), p.accent_fg, DT_CENTER | DT_VCENTER);
                    } else {
                        if hov {
                            theme::fill_round_rect(mem, &r, px(dpi, 7), p.bg_elev, None);
                        }
                        draw_label(
                            mem,
                            t,
                            r,
                            font(Font::Small),
                            if hov { p.text_primary } else { p.text_secondary },
                            DT_CENTER | DT_VCENTER,
                        );
                    }
                }
                Draw::Swatch(c, on) => {
                    if *on || hov {
                        let ring = RECT {
                            left: r.left - px(dpi, 3),
                            top: r.top - px(dpi, 3),
                            right: r.right + px(dpi, 3),
                            bottom: r.bottom + px(dpi, 3),
                        };
                        theme::fill_round_rect(mem, &ring, px(dpi, 11), if *on { p.text_primary } else { p.text_faint }, None);
                        let gap = RECT {
                            left: r.left - px(dpi, 1),
                            top: r.top - px(dpi, 1),
                            right: r.right + px(dpi, 1),
                            bottom: r.bottom + px(dpi, 1),
                        };
                        theme::fill_round_rect(mem, &gap, px(dpi, 9), p.bg_card, None);
                    }
                    theme::fill_round_rect(mem, &r, px(dpi, 8), *c, None);
                }
                Draw::Rainbow(on, custom) => {
                    if *on || hov {
                        let ring = RECT {
                            left: r.left - px(dpi, 3),
                            top: r.top - px(dpi, 3),
                            right: r.right + px(dpi, 3),
                            bottom: r.bottom + px(dpi, 3),
                        };
                        theme::fill_round_rect(mem, &ring, px(dpi, 11), if *on { p.text_primary } else { p.text_faint }, None);
                        let gap = RECT {
                            left: r.left - px(dpi, 1),
                            top: r.top - px(dpi, 1),
                            right: r.right + px(dpi, 1),
                            bottom: r.bottom + px(dpi, 1),
                        };
                        theme::fill_round_rect(mem, &gap, px(dpi, 9), p.bg_card, None);
                    }
                    // Same corners as the other swatches (RoundRect's 8 px ellipse = 4 px radius).
                    paint_wheel(mem, r, 58.0, p.bg_card, Some(px(dpi, 8) as f32 / 2.0));
                    if let Some(c) = custom {
                        let d = px(dpi, 12);
                        let cx = (r.left + r.right) / 2;
                        let cy = (r.top + r.bottom) / 2;
                        let dot = RECT { left: cx - d / 2, top: cy - d / 2, right: cx + d / 2, bottom: cy + d / 2 };
                        theme::fill_round_rect(mem, &dot, d, *c, Some(p.bg_card));
                    }
                }
                Draw::Wheel => {
                    paint_wheel(mem, r, hsl.2, p.bg_card, None);
                    let rad = ((r.right - r.left) / 2) as f32;
                    let ang = hsl.0.to_radians();
                    let dist = hsl.1 / 100.0 * rad;
                    let mx = (r.left + r.right) / 2 + (ang.cos() * dist) as i32;
                    let my = (r.top + r.bottom) / 2 + (ang.sin() * dist) as i32;
                    let d = px(dpi, 14);
                    let m = RECT { left: mx - d / 2, top: my - d / 2, right: mx + d / 2, bottom: my + d / 2 };
                    theme::fill_round_rect(mem, &m, d, theme::rgb(0xff, 0xff, 0xff), Some(theme::rgb(0, 0, 0)));
                    let inner = RECT {
                        left: m.left + px(dpi, 3),
                        top: m.top + px(dpi, 3),
                        right: m.right - px(dpi, 3),
                        bottom: m.bottom - px(dpi, 3),
                    };
                    theme::fill_round_rect(mem, &inner, d, theme::hsl(hsl.0, hsl.1, hsl.2), None);
                }
                Draw::Bright => {
                    let cy = (r.top + r.bottom) / 2;
                    let track = RECT { left: r.left, top: cy - px(dpi, 3), right: r.right, bottom: cy + px(dpi, 3) };
                    theme::fill_round_rect(mem, &track, px(dpi, 6), p.bg_elev, None);
                    let t = ((hsl.2 - 25.0) / 60.0).clamp(0.0, 1.0);
                    let x = r.left + ((r.right - r.left) as f32 * t) as i32;
                    let fill = RECT { left: r.left, top: track.top, right: x, bottom: track.bottom };
                    theme::fill_round_rect(mem, &fill, px(dpi, 6), p.accent, None);
                    let d = px(dpi, 16);
                    let k = RECT { left: x - d / 2, top: cy - d / 2, right: x + d / 2, bottom: cy + d / 2 };
                    theme::fill_round_rect(mem, &k, d, p.text_primary, None);
                }
                Draw::Slider(t) => {
                    let cy = (r.top + r.bottom) / 2;
                    let track = RECT { left: r.left, top: cy - px(dpi, 3), right: r.right, bottom: cy + px(dpi, 3) };
                    theme::fill_round_rect(mem, &track, px(dpi, 6), p.bg_elev, None);
                    let x = r.left + ((r.right - r.left) as f32 * t.clamp(0.0, 1.0)) as i32;
                    let fill = RECT { left: r.left, top: track.top, right: x, bottom: track.bottom };
                    theme::fill_round_rect(mem, &fill, px(dpi, 6), p.accent, None);
                    let d = px(dpi, 16);
                    let k = RECT { left: x - d / 2, top: cy - d / 2, right: x + d / 2, bottom: cy + d / 2 };
                    theme::fill_round_rect(mem, &k, d, if hov { p.accent_text } else { p.text_primary }, None);
                }
                Draw::Button(t, accent) => {
                    let (bg, fg) = if *accent {
                        (if hov { p.accent_hover } else { p.accent }, p.accent_fg)
                    } else {
                        (if hov { p.bg_active } else { p.bg_elev }, p.text_primary)
                    };
                    theme::fill_round_rect(mem, &r, px(dpi, 8), bg, None);
                    draw_label(mem, t, r, font(if *accent { Font::SmallBold } else { Font::Small }), fg, DT_CENTER | DT_VCENTER);
                }
                Draw::Dropdown(t) => {
                    theme::fill_round_rect(mem, &r, px(dpi, 8), if hov { p.bg_active } else { p.bg_canvas }, Some(p.input_border));
                    let tr = RECT { left: r.left + px(dpi, 11), right: r.right - px(dpi, 24), ..r };
                    draw_label(mem, t, tr, font(Font::Small), p.text_primary, DT_LEFT | DT_VCENTER);
                    let ar = RECT { left: r.right - px(dpi, 26), right: r.right - px(dpi, 6), ..r };
                    draw_glyph(mem, '\u{E70D}', ar, font(Font::IconSmall), p.text_muted);
                }
                Draw::Glyph(g, f, c) => draw_glyph(mem, *g, r, font(*f), *c),
                Draw::Box => theme::fill_round_rect(mem, &r, px(dpi, 8), p.bg_canvas, Some(p.input_border)),
                Draw::Hover => {
                    if hov {
                        theme::fill_round_rect(mem, &r, px(dpi, 8), p.bg_elev, None);
                    }
                }
                Draw::Cap(t, style, owner) => {
                    let lit = style.rec || (owner.is_some() && hover == *owner);
                    let border = if style.fixed { None } else { Some(if lit { p.accent } else { p.input_border }) };
                    theme::fill_round_rect(mem, &r, px(dpi, 6), p.bg_elev, border);
                    let fg = if style.fixed {
                        p.text_muted
                    } else if style.changed {
                        p.accent_text
                    } else {
                        p.text_primary
                    };
                    draw_label(mem, t, r, font(if style.big { Font::Label } else { Font::SmallBold }), fg, DT_CENTER | DT_VCENTER);
                }
                Draw::Toggle(t, on) => {
                    let (bg, fg) = if *on {
                        (p.accent, p.accent_fg)
                    } else {
                        (if hov { p.bg_active } else { p.bg_elev }, if hov { p.text_primary } else { p.text_secondary })
                    };
                    theme::fill_round_rect(mem, &r, px(dpi, 7), bg, None);
                    draw_label(mem, t, r, font(Font::SmallBold), fg, DT_CENTER | DT_VCENTER);
                }
                Draw::Check(on, locked) => {
                    if *on {
                        let bg = if *locked { p.text_faint } else { p.accent };
                        theme::fill_round_rect(mem, &r, px(dpi, 5), bg, None);
                        draw_glyph(mem, '\u{E73E}', r, font(Font::IconSmall), if *locked { p.bg_card } else { p.accent_fg });
                    } else {
                        theme::fill_round_rect(mem, &r, px(dpi, 5), if hov { p.bg_elev } else { p.bg_canvas }, Some(p.input_border));
                    }
                }
                Draw::ButtonOff(t) => {
                    theme::fill_round_rect(mem, &r, px(dpi, 8), p.bg_elev, None);
                    draw_label(mem, t, r, font(Font::Small), p.text_faint, DT_CENTER | DT_VCENTER);
                }
                Draw::CaptureBox(listen) => {
                    theme::fill_round_rect(mem, &r, px(dpi, 9), p.bg_card, Some(if *listen { p.accent } else { p.divider }));
                }
            }
        }
        // Keyboard focus ring (in the pane it stays inside the pane's clip).
        if let Some(it) = focus.and_then(|f| items.iter().find(|it| it.act.as_ref() == Some(&f))) {
            let _ = windows::Win32::Graphics::Gdi::SelectClipRgn(mem, None);
            if it.pane {
                let _ = IntersectClipRect(mem, pane.left, pane.top, pane.right, pane.bottom);
            }
            theme::frame_round_rect(mem, &it.rect, px(dpi, 8), p.accent, px(dpi, 2));
        }
        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
    // Text boxes follow the layout.
    let Some((ex, hex, min, find, font, new_font)) = with(|a| {
        a.sheet.items = items;
        a.sheet.max_scroll = max_scroll;
        a.sheet.pane = pane;
        let new_font = a.sheet.edit_font != a.small_font;
        a.sheet.edit_font = a.small_font;
        (a.sheet.ex_edit, a.sheet.hex_edit, a.sheet.min_edit, a.sheet.find_edit, a.small_font, new_font)
    }) else {
        return;
    };
    let eh = text_h(font);
    for (h, r) in [(ex, edits.exclude), (hex, edits.hex), (min, edits.minutes), (find, edits.find)] {
        if new_font {
            send(h, WM_SETFONT, font.0 as usize, 0);
        }
        place_edit(h, r, pane, dpi, eh);
    }
}

/// Line height of `font`.
fn text_h(font: HFONT) -> i32 {
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, font.into());
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(dc, &mut tm);
        SelectObject(dc, old);
        ReleaseDC(None, dc);
        tm.tmHeight
    }
}

fn place_edit(h: HWND, r: Option<RECT>, pane: RECT, dpi: u32, eh: i32) {
    unsafe {
        match r {
            Some(r) if r.top >= pane.top && r.bottom <= pane.bottom => {
                // The EDIT draws only its text: inset it inside the box painted around it.
                let top = r.top + (r.bottom - r.top - eh) / 2;
                let _ = SetWindowPos(
                    h,
                    None,
                    r.left + px(dpi, 10),
                    top,
                    r.right - r.left - px(dpi, 20),
                    eh,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            _ => {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }
}

// ---- Input ------------------------------------------------------------------------------

fn hit(pt: POINT) -> Option<Act> {
    with(|a| {
        a.sheet
            .items
            .iter()
            .rev()
            .find(|it| it.act.is_some() && pt_in_rect(&it.rect, pt) && (!it.pane || pt_in_rect(&a.sheet.pane, pt)))
            .and_then(|it| it.act.clone())
    })
    .flatten()
}

fn rect_of(act: &Act) -> Option<RECT> {
    with(|a| a.sheet.items.iter().find(|it| it.act.as_ref() == Some(act)).map(|it| it.rect)).flatten()
}

/// Changes the settings, saves them, and applies what changed.
pub(super) fn change(main: HWND, f: impl FnOnce(&mut Settings)) {
    let Some(old) = with(|a| {
        let old = a.settings.clone();
        f(&mut a.settings);
        if a.settings != old {
            super::save_settings(a);
        }
        old
    }) else {
        return;
    };
    settings_changed(main, &old);
    redraw();
}

pub(super) fn redraw() {
    if let Some(h) = with(|a| a.sheet.hwnd) {
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

fn set_custom(main: HWND, hsl: (f32, f32, f32), sync_hex: bool) {
    let hex = theme::to_hex(theme::hsl(hsl.0, hsl.1, hsl.2));
    with(|a| a.sheet.hsl = hsl);
    if sync_hex && let Some(h) = with(|a| a.sheet.hex_edit) {
        let w = wide(&hex);
        unsafe {
            let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
        }
    }
    change(main, |s| s.accent = hex);
}

/// Mouse at `pt` while pressing or dragging on the colour wheel or the brightness bar.
fn drag_to(main: HWND, act: &Act, pt: POINT) {
    let Some(r) = rect_of(act) else { return };
    if *act == Act::Volume {
        let t = ((pt.x - r.left) as f32 / (r.right - r.left).max(1) as f32).clamp(0.0, 1.0);
        let v = 10 + (t * 90.0).round() as u32;
        if with(|a| a.settings.volume != v).unwrap_or(false) {
            change(main, |s| s.volume = v);
            sfx(Sfx::Tick);
        }
        return;
    }
    let Some(mut hsl) = with(|a| a.sheet.hsl) else { return };
    match act {
        Act::Wheel => {
            let cx = (r.left + r.right) as f32 / 2.0;
            let cy = (r.top + r.bottom) as f32 / 2.0;
            let rad = (r.right - r.left) as f32 / 2.0;
            let (dx, dy) = (pt.x as f32 - cx, pt.y as f32 - cy);
            hsl.0 = (dy.atan2(dx).to_degrees() + 360.0) % 360.0;
            hsl.1 = ((dx * dx + dy * dy).sqrt() / rad * 100.0).min(100.0);
        }
        Act::Bright => {
            let t = ((pt.x - r.left) as f32 / (r.right - r.left).max(1) as f32).clamp(0.0, 1.0);
            hsl.2 = 25.0 + t * 60.0;
        }
        Act::TypeDrag(from) => {
            let rows: Vec<RECT> =
                with(|a| a.sheet.items.iter().filter(|it| matches!(it.act, Some(Act::TypeDrag(_)))).map(|it| it.rect).collect())
                    .unwrap_or_default();
            let target = rows.iter().position(|r| pt.y < (r.top + r.bottom) / 2).unwrap_or(rows.len());
            let at = (target != *from && target != from + 1).then_some(target);
            if with(|a| std::mem::replace(&mut a.sheet.drop_at, at) != at).unwrap_or(false) {
                redraw();
            }
            return;
        }
        _ => return,
    }
    set_custom(main, hsl, true);
}

fn popup(main: HWND, anchor: RECT, entries: &[(usize, String, bool)]) -> usize {
    let Some(sheet) = with(|a| a.sheet.hwnd) else { return 0 };
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        for (id, text, checked) in entries {
            let t = wide(text);
            let _ = AppendMenuW(menu, MF_STRING | if *checked { MF_CHECKED } else { MF_UNCHECKED }, *id, PCWSTR(t.as_ptr()));
        }
        let mut pt = POINT { x: anchor.left, y: anchor.bottom + 4 };
        let _ = ClientToScreen(sheet, &mut pt);
        let picked =
            TrackPopupMenuEx(menu, (TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY).0, pt.x, pt.y, main, None).0 as usize;
        let _ = DestroyMenu(menu);
        picked
    }
}

/// The folder in the add box, or picked with Browse…, goes to the top of the list.
fn add_exclude(main: HWND, folder: String) {
    let folder = folder.trim().trim_end_matches('\\').replace('|', "").to_owned();
    if folder.is_empty() {
        return;
    }
    change(main, |s| {
        if let Some(d) = settings::EXCLUDE_DEFAULTS.iter().find(|(f, _)| f.eq_ignore_ascii_case(&folder)) {
            s.excludes_off.retain(|o| !o.eq_ignore_ascii_case(d.0));
        } else if !s.excludes_added.iter().any(|f| f.eq_ignore_ascii_case(&folder)) {
            s.excludes_added.push(folder.clone());
        }
    });
}

fn pick_folder(owner: HWND) -> Option<String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dlg.GetOptions().ok()?;
        dlg.SetOptions(opts | FOS_PICKFOLDERS).ok()?;
        dlg.Show(Some(owner)).ok()?;
        let item = dlg.GetResult().ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

fn edit_text(h: HWND) -> String {
    super::search_text(h)
}

fn act(main: HWND, a: Act, pt: POINT) {
    let sound = match &a {
        Act::Page(_) | Act::Seg(..) => Some(Sfx::Tab),
        Act::Toggle(_) | Act::KeySave | Act::TypesSave | Act::ExAdd | Act::ExAddBack(_) | Act::ColorDone | Act::Accent(_) => {
            Some(Sfx::Bind)
        }
        Act::ExRemove(_) | Act::KeyReset(_) | Act::TypesReset => Some(Sfx::Del),
        Act::Wheel | Act::Bright | Act::Volume | Act::TypeDrag(_) => None,
        _ => Some(Sfx::Click),
    };
    act_now(main, a, pt);
    if let Some(s) = sound {
        sfx(s);
    }
}

/// Empties the "Search settings" box (picking a page shows that page again).
fn clear_find() {
    if let Some((h, had)) = with(|a| (a.sheet.find_edit, !a.sheet.query.is_empty())) {
        with(|a| a.sheet.query.clear());
        if had {
            unsafe {
                let _ = SetWindowTextW(h, PCWSTR::null());
            }
        }
    }
}

/// Ctrl+F, or typing anywhere in Settings: into the "Search settings" box.
fn focus_find(ch: Option<usize>) {
    let Some(h) = with(|a| a.sheet.find_edit) else { return };
    unsafe {
        let _ = SetFocus(Some(h));
        let len = GetWindowTextLengthW(h);
        if let Some(c) = ch {
            send(h, EM_SETSEL, len as usize, len as isize);
            send(h, WM_CHAR, c, 0);
        } else {
            send(h, EM_SETSEL, 0, -1);
        }
    }
}

fn act_now(main: HWND, act: Act, pt: POINT) {
    match act {
        Act::Back => set_open(main, false),
        Act::Page(pg) => {
            end_edit(main);
            clear_find();
            with(|a| {
                a.sheet.types_draft = None;
                a.sheet.page = pg;
                a.sheet.scroll = 0;
                a.sheet.wheel_open = false;
            });
            if pg == Page::About {
                fetch_status(main);
            }
            redraw();
        }
        Act::Seg(key, i) => change(main, |s| match key {
            Key::Theme => s.theme = [settings::Theme::Dark, settings::Theme::Light, settings::Theme::System][i],
            Key::Rows => s.compact = i == 0,
            Key::Preview => s.preview = [PreviewMode::Off, PreviewMode::Space, PreviewMode::Always][i],
            Key::Open => s.start_fresh = i == 1,
            _ => {}
        }),
        Act::Toggle(Key::Autostart) => {
            let tray = with(|a| a.settings.start_tray).unwrap_or(false);
            let _ = settings::set_autostart(!settings::autostart_enabled(), tray);
            redraw();
        }
        Act::Toggle(key) => {
            change(main, |s| match key {
                Key::Striped => s.striped = !s.striped,
                Key::SizeCol => s.show_size = !s.show_size,
                Key::ModCol => s.show_modified = !s.show_modified,
                Key::Counts => s.type_counts = !s.type_counts,
                Key::Fuzzy => s.fuzzy = !s.fuzzy,
                Key::Hidden => s.hidden = !s.hidden,
                Key::KeepTray => s.keep_tray = !s.keep_tray,
                Key::StartTray => s.start_tray = !s.start_tray,
                Key::ClickAway => s.click_away = !s.click_away,
                Key::EscFilters => s.esc_clears_filters = !s.esc_clears_filters,
                Key::EscHides => s.esc_hides = !s.esc_hides,
                Key::FolderHide => s.hide_on_folder = !s.hide_on_folder,
                Key::Updates => s.auto_updates = !s.auto_updates,
                Key::MouseOpen => s.mouse_open = !s.mouse_open,
                Key::MouseReveal => s.mouse_reveal = !s.mouse_reveal,
                Key::MouseMenu => s.mouse_menu = !s.mouse_menu,
                Key::MouseCopy => s.mouse_copy = !s.mouse_copy,
                Key::Sound => s.sound = !s.sound,
                Key::SoundHover => s.sound_hover = !s.sound_hover,
                Key::DeleteWorks => s.del_key = !s.del_key,
                _ => {}
            });
            if key == Key::StartTray && settings::autostart_enabled() {
                let tray = with(|a| a.settings.start_tray).unwrap_or(false);
                let _ = settings::set_autostart(true, tray);
            }
        }
        Act::Accent(i) => {
            with(|a| a.sheet.wheel_open = false);
            change(main, |s| s.accent = theme::ACCENTS[i].0.to_owned());
        }
        Act::Rainbow => {
            let Some((open, accent)) = with(|a| (a.sheet.wheel_open, a.settings.accent.clone())) else { return };
            let hsl = theme::to_hsl(accent_color(&accent));
            let hsl = (hsl.0, hsl.1, hsl.2.clamp(25.0, 85.0));
            with(|a| a.sheet.wheel_open = !open);
            with(|a| a.sheet.hsl = hsl);
            sync_boxes();
            redraw();
        }
        Act::Wheel | Act::Bright | Act::Volume => {
            drag_to(main, &act, pt);
            with(|a| a.sheet.dragging = Some(act));
            if let Some(h) = with(|a| a.sheet.hwnd) {
                unsafe {
                    SetCapture(h);
                }
            }
        }
        Act::ColorDone => {
            with(|a| a.sheet.wheel_open = false);
            redraw();
        }
        Act::KeepMenu => {
            let Some((cur, anchor)) = with(|a| a.settings.keep_filter).zip(rect_of(&Act::KeepMenu)) else { return };
            let mut entries: Vec<(usize, String, bool)> =
                KEEP_PRESETS.iter().enumerate().map(|(i, (k, l))| (CMD_KEEP + i, (*l).to_owned(), *k == cur)).collect();
            let custom = !KEEP_PRESETS.iter().any(|(k, _)| *k == cur);
            entries.push((CMD_KEEP_CUSTOM, "Custom…".into(), custom));
            let picked = popup(main, anchor, &entries);
            if (CMD_KEEP..CMD_KEEP + KEEP_PRESETS.len()).contains(&picked) {
                change(main, |s| s.keep_filter = KEEP_PRESETS[picked - CMD_KEEP].0);
            } else if picked == CMD_KEEP_CUSTOM && !custom {
                change(main, |s| s.keep_filter = KeepFilter::Minutes(120));
                sync_minutes_box();
            }
        }
        Act::UnitMenu => {
            let Some((KeepFilter::Minutes(m), anchor)) = with(|a| a.settings.keep_filter).zip(rect_of(&Act::UnitMenu)) else { return };
            let (n, unit) = split_minutes(m);
            let entries: Vec<(usize, String, bool)> =
                UNITS.iter().enumerate().map(|(i, (l, _))| (CMD_UNIT + i, (*l).to_owned(), i == unit)).collect();
            let picked = popup(main, anchor, &entries);
            if (CMD_UNIT..CMD_UNIT + UNITS.len()).contains(&picked) {
                let mins = custom_minutes(n, UNITS[picked - CMD_UNIT].1);
                change(main, |s| s.keep_filter = KeepFilter::Minutes(mins));
            }
        }
        Act::ExBrowse => {
            if let Some(f) = pick_folder(main) {
                add_exclude(main, f);
            }
        }
        Act::ExAdd => {
            let Some(h) = with(|a| a.sheet.ex_edit) else { return };
            let text = edit_text(h);
            if !text.trim().is_empty() {
                add_exclude(main, text);
                unsafe {
                    let _ = SetWindowTextW(h, PCWSTR::null());
                }
            }
        }
        Act::ExRemove(f) => change(main, |s| {
            if settings::EXCLUDE_DEFAULTS.iter().any(|(d, _)| d.eq_ignore_ascii_case(&f)) {
                s.excludes_off.push(f.clone());
            } else {
                s.excludes_added.retain(|x| !x.eq_ignore_ascii_case(&f));
            }
        }),
        Act::ExAddBack(f) => change(main, |s| s.excludes_off.retain(|x| !x.eq_ignore_ascii_case(&f))),
        Act::CheckNow => {
            if let Some(v) = with(|a| a.available_update).flatten() {
                prompt_and_install_update(main, v);
            } else {
                start_update_check(main, true);
            }
            redraw();
        }
        Act::SaveRetry => {
            with(super::save_settings);
            redraw();
        }
        Act::CopyReport => {
            let text = crate::report::problem_report();
            let ok = crate::shell::copy_text(main, &text);
            with(|a| a.sheet.report_copied = ok);
            redraw();
        }
        Act::KeyOpen(id) => {
            let same = with(|a| a.sheet.key_edit.as_ref().is_some_and(|e| e.id == id)).unwrap_or(false);
            end_edit(main);
            if !same {
                let Some((combo, sheet)) = with(|a| {
                    let combo = if id == GLOBAL { a.settings.hotkey.clone() } else { a.settings.keys.get(id).cloned().unwrap_or_default() };
                    (combo, a.sheet.hwnd)
                }) else {
                    return;
                };
                let (mods, key) = settings::parse_combo(&combo).map(|(m, k)| (m, Some(k))).unwrap_or((0, None));
                if id == GLOBAL {
                    // So pressing the current shortcut records it instead of hiding the window.
                    unsafe {
                        let _ = UnregisterHotKey(Some(main), HOTKEY_ID);
                    }
                }
                with(|a| a.sheet.key_edit = Some(KeyEdit { id, mods, key, clicked: None, listen: true, error: None }));
                unsafe {
                    let _ = SetFocus(Some(sheet));
                }
            }
            redraw();
        }
        Act::KeyReset(id) => {
            end_edit(main);
            change(main, |s| {
                if id == GLOBAL {
                    s.hotkey = "Alt+Space".into();
                } else if let Some(k) = s.keys.get_mut(id) {
                    *k = settings::ACTIONS[id].2.to_owned();
                }
            });
        }
        Act::KeyMod(bit) => {
            with(|a| {
                if let Some(ed) = a.sheet.key_edit.as_mut() {
                    ed.mods ^= bit;
                    ed.clicked = Some(ed.mods);
                    ed.listen = true;
                    ed.error = None;
                }
            });
            redraw();
        }
        Act::KeyListen => {
            with(|a| {
                if let Some(ed) = a.sheet.key_edit.as_mut() {
                    ed.listen = true;
                }
            });
            redraw();
        }
        Act::KeyCancel => {
            end_edit(main);
            redraw();
        }
        Act::KeySave => {
            let Some((ed, problem)) =
                with(|a| a.sheet.key_edit.clone().map(|ed| (key_problem(&a.settings, &ed), ed))).flatten().map(|(p, e)| (e, p))
            else {
                return;
            };
            let Some(vk) = ed.key else { return };
            if problem.is_some() {
                return;
            }
            let combo = settings::combo_text(ed.mods, vk);
            if ed.id == GLOBAL {
                // Ask Windows first: another app may own it.
                let ok = unsafe { RegisterHotKey(Some(main), 0x7FFE, HOT_KEY_MODIFIERS(ed.mods) | MOD_NOREPEAT, vk as u32) }.is_ok();
                if !ok {
                    with(|a| {
                        if let Some(e) = a.sheet.key_edit.as_mut() {
                            e.error = Some(format!("{combo} is already used by Windows or another app."));
                        }
                    });
                    redraw();
                    return;
                }
                unsafe {
                    let _ = UnregisterHotKey(Some(main), 0x7FFE);
                }
                with(|a| a.sheet.key_edit = None);
                change(main, |s| s.hotkey = combo);
                unsafe {
                    let _ = UnregisterHotKey(Some(main), HOTKEY_ID);
                }
                register_hotkey(main);
            } else {
                end_edit(main);
                change(main, |s| {
                    if let Some(k) = s.keys.get_mut(ed.id) {
                        *k = combo;
                    }
                });
            }
        }
        Act::TypeDrag(_) => {}
        Act::TypeTick(i) => {
            with(|a| {
                let mut d = a.sheet.types_draft.clone().unwrap_or_else(|| a.settings.types.clone());
                if let Some(t) = d.get_mut(i) {
                    t.1 = !t.1;
                }
                a.sheet.types_draft = Some(d);
            });
            redraw();
        }
        Act::TypeMove(i, dir) => {
            with(|a| {
                let mut d = a.sheet.types_draft.clone().unwrap_or_else(|| a.settings.types.clone());
                let j = i as i32 + dir;
                if j >= 0 && (j as usize) < d.len() {
                    d.swap(i, j as usize);
                }
                a.sheet.types_draft = Some(d);
            });
            redraw();
        }
        Act::TypesReset => {
            with(|a| a.sheet.types_draft = Some(settings::default_types()));
            redraw();
        }
        Act::TypesCancel => {
            with(|a| a.sheet.types_draft = None);
            redraw();
        }
        Act::TypesSave => {
            if let Some(d) = with(|a| a.sheet.types_draft.take()).flatten() {
                change(main, |s| s.types = d);
            }
        }
    }
}

/// Esc in Settings: closes the colour picker if it is open, otherwise goes back to the search.
fn escape(main: HWND) {
    let wheel = with(|a| {
        let open = a.sheet.wheel_open;
        a.sheet.wheel_open = false;
        if open {
            a.sheet.focus = Some(Act::Rainbow);
        }
        (open, a.sheet.hwnd)
    });
    match wheel {
        Some((true, sheet)) => {
            unsafe {
                let _ = SetFocus(Some(sheet));
            }
            sfx(Sfx::Click);
            redraw();
        }
        _ => set_open(main, false),
    }
}

/// Controls the keyboard can reach (not the colour wheel, brightness bar or drag handles).
fn focusable(a: &Act) -> bool {
    !matches!(a, Act::Wheel | Act::Bright | Act::TypeDrag(_))
}

/// Arrow keys, Tab, Home/End, Enter and Space in Settings. ↑/↓ move between rows (in the
/// left list they switch pages), ←/→ between controls in a row and between the list and the
/// page, Tab/Shift+Tab through everything, Ctrl+Tab through the pages. Returns false for other keys.
fn nav_key(main: HWND, vk: u16) -> bool {
    let ctrl = key_down(VK_CONTROL);
    let shift = key_down(VK_SHIFT);
    if !matches!(vk, 0x09 | 0x0D | 0x20 | 0x23 | 0x24 | 0x25..=0x28) || key_down(VK_MENU) {
        return false;
    }
    // Ctrl+Tab / Ctrl+Shift+Tab: next / previous page.
    if ctrl && vk == VK_TAB.0 {
        let Some(cur) = with(|a| a.sheet.page) else { return true };
        let i = PAGES.iter().position(|(p, _)| *p == cur).unwrap_or(0) as isize;
        let next = PAGES[(i + if shift { -1 } else { 1 }).rem_euclid(PAGES.len() as isize) as usize].0;
        with(|a| {
            a.sheet.focus = Some(Act::Page(next));
            a.sheet.kbd = true;
        });
        act(main, Act::Page(next), POINT::default());
        return true;
    }
    if ctrl {
        return false;
    }
    let Some((items, pane, focus)) = with(|a| {
        let items: Vec<(Act, RECT, bool)> =
            a.sheet.items.iter().filter_map(|it| it.act.clone().filter(focusable).map(|act| (act, it.rect, it.pane))).fold(
                Vec::new(),
                |mut v, (act, r, p)| {
                    if !v.iter().any(|(x, _, _): &(Act, RECT, bool)| *x == act) {
                        v.push((act, r, p));
                    }
                    v
                },
            );
        (items, a.sheet.pane, a.sheet.focus.clone())
    }) else {
        return false;
    };
    if items.is_empty() {
        return false;
    }
    let cur = focus.as_ref().and_then(|f| items.iter().position(|(a, _, _)| a == f));
    let Some(cur) = cur else {
        // Nothing focused yet: start on the current page in the left list.
        if let Some(start) = with(|a| Act::Page(a.sheet.page)) {
            set_focus(start, pane);
        }
        return true;
    };
    let (cur_act, cr, in_pane) = items[cur].clone();
    // Enter / Space: press the focused control.
    if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
        with(|a| a.sheet.kbd = true);
        if cur_act == Act::Volume {
            return true;
        }
        let pt = POINT { x: (cr.left + cr.right) / 2, y: (cr.top + cr.bottom) / 2 };
        act(main, cur_act, pt);
        return true;
    }
    // ←/→ on the volume slider change the volume.
    if cur_act == Act::Volume && (vk == VK_LEFT.0 || vk == VK_RIGHT.0) {
        let v = with(|a| a.settings.volume).unwrap_or(60) as i32 + if vk == VK_LEFT.0 { -10 } else { 10 };
        change(main, |s| s.volume = v.clamp(10, 100) as u32);
        sfx(Sfx::Tick);
        with(|a| a.sheet.kbd = true);
        redraw();
        return true;
    }
    let cy = |r: &RECT| (r.top + r.bottom) / 2;
    let cx = |r: &RECT| (r.left + r.right) / 2;
    let tol = with(|a| px(a.dpi, 8)).unwrap_or(8);
    let n = items.len();
    let target: Option<usize> = if vk == VK_TAB.0 {
        Some(if shift { (cur + n - 1) % n } else { (cur + 1) % n })
    } else if vk == VK_HOME.0 || vk == VK_END.0 {
        let same: Vec<usize> = (0..n).filter(|&i| items[i].2 == in_pane).collect();
        if vk == VK_HOME.0 { same.first().copied() } else { same.last().copied() }
    } else if !in_pane {
        // The left list: ↑/↓ move (and switch page), → goes into the page.
        let nav: Vec<usize> = (0..n).filter(|&i| !items[i].2).collect();
        let at = nav.iter().position(|&i| i == cur).unwrap_or(0);
        match vk {
            v if v == VK_UP.0 => at.checked_sub(1).map(|j| nav[j]),
            v if v == VK_DOWN.0 => nav.get(at + 1).copied(),
            v if v == VK_RIGHT.0 => {
                // The first control that is on screen, else the first one.
                (0..n)
                    .find(|&i| items[i].2 && items[i].1.top >= pane.top && items[i].1.bottom <= pane.bottom)
                    .or((0..n).find(|&i| items[i].2))
            }
            _ => None,
        }
    } else {
        let pane_items: Vec<usize> = (0..n).filter(|&i| items[i].2).collect();
        match vk {
            v if v == VK_UP.0 || v == VK_DOWN.0 => {
                let down = v == VK_DOWN.0;
                let y0 = cy(&cr);
                // The nearest row above / below, then the control in it closest across.
                let row_y = pane_items
                    .iter()
                    .map(|&i| cy(&items[i].1))
                    .filter(|&y| if down { y > y0 + tol } else { y < y0 - tol })
                    .min_by_key(|&y| (y - y0).abs());
                row_y.and_then(|ry| {
                    pane_items
                        .iter()
                        .copied()
                        .filter(|&i| (cy(&items[i].1) - ry).abs() <= tol)
                        .min_by_key(|&i| (cx(&items[i].1) - cx(&cr)).abs())
                })
            }
            v if v == VK_LEFT.0 || v == VK_RIGHT.0 => {
                let right = v == VK_RIGHT.0;
                let x0 = cx(&cr);
                let same_row = pane_items
                    .iter()
                    .copied()
                    .filter(|&i| (cy(&items[i].1) - cy(&cr)).abs() <= tol)
                    .filter(|&i| if right { cx(&items[i].1) > x0 } else { cx(&items[i].1) < x0 })
                    .min_by_key(|&i| (cx(&items[i].1) - x0).abs());
                match same_row {
                    Some(i) => Some(i),
                    // ← from the first control in a row goes back to the left list.
                    None if !right => with(|a| Act::Page(a.sheet.page)).and_then(|p| items.iter().position(|(a, _, _)| *a == p)),
                    None => None,
                }
            }
            _ => None,
        }
    };
    with(|a| a.sheet.kbd = true);
    if let Some(t) = target {
        let next = items[t].0.clone();
        // Moving through the left list opens that page, like tabs.
        if let Act::Page(pg) = next
            && (vk == VK_UP.0 || vk == VK_DOWN.0)
        {
            set_focus(next.clone(), pane);
            act(main, Act::Page(pg), POINT::default());
            return true;
        }
        if next != cur_act {
            sfx(Sfx::Tick);
        }
        set_focus(next, pane);
    } else {
        redraw();
    }
    true
}

/// Focuses `act` (shows the ring) and scrolls the page so it is in view.
fn set_focus(act: Act, pane: RECT) {
    with(|a| {
        let rect = a.sheet.items.iter().find(|it| it.act.as_ref() == Some(&act) && it.pane).map(|it| it.rect);
        if let Some(r) = rect {
            let margin = px(a.dpi, 16);
            if r.top < pane.top + margin {
                a.sheet.scroll = (a.sheet.scroll - (pane.top + margin - r.top)).clamp(0, a.sheet.max_scroll);
            } else if r.bottom > pane.bottom - margin {
                a.sheet.scroll = (a.sheet.scroll + (r.bottom - (pane.bottom - margin))).clamp(0, a.sheet.max_scroll);
            }
        }
        a.sheet.focus = Some(act);
        a.sheet.kbd = true;
    });
    redraw();
}

/// `n` of a unit, in minutes, at least 1 and at most a year.
fn custom_minutes(n: u32, unit: u32) -> u32 {
    (n.max(1) * unit).min(525_600)
}

/// Puts the custom time into its box (after it changed by a menu).
fn sync_minutes_box() {
    let Some((h, kf)) = with(|a| (a.sheet.min_edit, a.settings.keep_filter)) else { return };
    if let KeepFilter::Minutes(m) = kf {
        let w = wide(&split_minutes(m).0.to_string());
        unsafe {
            let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
        }
    }
}

/// Fills the boxes from the settings when Settings opens or the page changes.
fn sync_boxes() {
    sync_minutes_box();
    if let Some((h, accent)) = with(|a| (a.sheet.hex_edit, a.settings.accent.clone())) {
        let w = wide(&theme::to_hex(accent_color(&accent)));
        unsafe {
            let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
        }
    }
}

unsafe extern "system" fn sheet_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let main = GetParent(hwnd).unwrap_or_default();
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_sheet(hwnd, hdc);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_SHOWWINDOW if wp.0 != 0 => sync_boxes(),
            WM_SIZE => {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_MOUSEMOVE => {
                let pt = pt_from_lp(lp);
                if let Some(d) = with(|a| a.sheet.dragging.clone()).flatten() {
                    drag_to(main, &d, pt);
                    return LRESULT(0);
                }
                let next = hit(pt);
                let changed = with(|a| {
                    let c = a.sheet.hover != next;
                    a.sheet.hover = next.clone();
                    c
                })
                .unwrap_or(false);
                if changed && next.is_some() {
                    sfx(Sfx::Hover);
                }
                if changed {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                if with(|a| a.sheet.hover.take().is_some()).unwrap_or(false) {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_SETCURSOR if loword(lp.0 as usize) == HTCLIENT => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                let h = hit(pt);
                if matches!(h, Some(Act::TypeDrag(_)))
                    && let Ok(c) = LoadCursorW(None, IDC_SIZENS)
                {
                    SetCursor(Some(c));
                    return LRESULT(1);
                }
                if h.is_some()
                    && let Ok(hand) = LoadCursorW(None, IDC_HAND)
                {
                    SetCursor(Some(hand));
                    return LRESULT(1);
                }
            }
            WM_LBUTTONDOWN => {
                let pt = pt_from_lp(lp);
                let _ = SetFocus(Some(hwnd));
                let clicked = hit(pt);
                with(|a| {
                    a.sheet.kbd = false;
                    if clicked.is_some() {
                        a.sheet.focus = clicked;
                    }
                });
                match hit(pt) {
                    Some(a @ (Act::Wheel | Act::Bright | Act::Volume)) => act(main, a, pt),
                    Some(Act::TypeDrag(i)) => {
                        with(|a| {
                            a.sheet.dragging = Some(Act::TypeDrag(i));
                            a.sheet.drop_at = None;
                        });
                        SetCapture(hwnd);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_LBUTTONDBLCLK => {}
            WM_LBUTTONUP => {
                if let Some(d) = with(|a| a.sheet.dragging.take()).flatten() {
                    let _ = ReleaseCapture();
                    if d == Act::Volume {
                        sfx(Sfx::Bind);
                    }
                    if let Act::TypeDrag(from) = d {
                        with(|a| {
                            if let Some(to) = a.sheet.drop_at.take() {
                                let mut list = a.sheet.types_draft.clone().unwrap_or_else(|| a.settings.types.clone());
                                if from < list.len() {
                                    let item = list.remove(from);
                                    list.insert(if to > from { to - 1 } else { to }.min(list.len()), item);
                                    a.sheet.types_draft = Some(list);
                                }
                            }
                        });
                        redraw();
                    }
                    return LRESULT(0);
                }
                let pt = pt_from_lp(lp);
                if let Some(a) = hit(pt)
                    && !matches!(a, Act::Wheel | Act::Bright | Act::Volume | Act::TypeDrag(_))
                {
                    act(main, a, pt);
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                let delta = (hiword(wp.0) as i16) as i32;
                let step = with(|a| px(a.dpi, 48)).unwrap_or(48);
                with(|a| a.sheet.scroll = (a.sheet.scroll - delta * step / 120).clamp(0, a.sheet.max_scroll));
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if recording() => {
                record_key(wp.0 as u16);
                return LRESULT(0);
            }
            WM_CHAR | WM_SYSCHAR | WM_SYSKEYUP if recording() => return LRESULT(0),
            WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
                escape(main);
                return LRESULT(0);
            }
            WM_KEYDOWN if wp.0 as u16 == b'F' as u16 && key_down(VK_CONTROL) => {
                focus_find(None);
                return LRESULT(0);
            }
            WM_KEYDOWN if nav_key(main, wp.0 as u16) => return LRESULT(0),
            WM_CHAR if matches!(wp.0, 0x09 | 0x20 | 0x0D) => return LRESULT(0),
            // Typing in Settings searches them.
            WM_CHAR if wp.0 > 0x20 && wp.0 != 0x7F && !key_down(VK_CONTROL) => {
                focus_find(Some(wp.0));
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = loword(wp.0) as usize;
                if hiword(wp.0) == EN_CHANGE {
                    let Some((hex, min, find)) = with(|a| (a.sheet.hex_edit, a.sheet.min_edit, a.sheet.find_edit)) else {
                        return LRESULT(0);
                    };
                    if id == ID_FIND_EDIT {
                        let q = edit_text(find);
                        if with(|a| {
                            let changed = a.sheet.query != q;
                            a.sheet.query = q;
                            a.sheet.scroll = 0;
                            a.sheet.focus = None;
                            changed
                        })
                        .unwrap_or(false)
                        {
                            redraw();
                        }
                    } else if id == ID_HEX_EDIT && GetFocus() == hex {
                        if let Some(c) = theme::parse_hex(&edit_text(hex)) {
                            let hsl = theme::to_hsl(c);
                            with(|a| a.sheet.hsl = hsl);
                            change(main, |s| s.accent = theme::to_hex(c));
                        }
                    } else if id == ID_MIN_EDIT
                        && GetFocus() == min
                        && let Ok(n) = edit_text(min).trim().parse::<u32>()
                        && let Some(KeepFilter::Minutes(m)) = with(|a| a.settings.keep_filter)
                    {
                        let unit = UNITS[split_minutes(m).1].1;
                        change(main, |s| s.keep_filter = KeepFilter::Minutes(custom_minutes(n, unit)));
                    }
                }
                return LRESULT(0);
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wp.0 as *mut c_void);
                let p = theme::p();
                SetTextColor(hdc, p.text_primary);
                SetBkColor(hdc, p.bg_canvas);
                let brush = with(|a| {
                    if a.sheet.edit_brush.0 != p.bg_canvas {
                        if !a.sheet.edit_brush.1.0.is_null() {
                            let _ = DeleteObject(a.sheet.edit_brush.1.into());
                        }
                        a.sheet.edit_brush = (p.bg_canvas, CreateSolidBrush(p.bg_canvas));
                    }
                    a.sheet.edit_brush.1
                });
                if let Some(b) = brush {
                    return LRESULT(b.0 as isize);
                }
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// The sheet's text boxes: Enter adds (folder box) or finishes (colour box); Esc closes Settings.
unsafe extern "system" fn sheet_edit_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    unsafe {
        if msg == WM_KEYDOWN || msg == WM_CHAR {
            let key = wp.0 as u16;
            let main = GetParent(GetParent(h).unwrap_or_default()).unwrap_or_default();
            if key == VK_RETURN.0 || key == 0x0D {
                if msg == WM_KEYDOWN {
                    let id = GetDlgCtrlID(h) as usize;
                    if id == ID_EX_EDIT {
                        act(main, Act::ExAdd, POINT::default());
                    } else if id == ID_HEX_EDIT {
                        act(main, Act::ColorDone, POINT::default());
                    }
                }
                return LRESULT(0);
            }
            if key == VK_ESCAPE.0 || key == 0x1B {
                if msg == WM_KEYDOWN {
                    // Esc in "Search settings" clears it first.
                    if GetDlgCtrlID(h) as usize == ID_FIND_EDIT && GetWindowTextLengthW(h) > 0 {
                        let _ = SetWindowTextW(h, PCWSTR::null());
                    } else {
                        escape(main);
                    }
                }
                return LRESULT(0);
            }
            // Tab leaves the box for the next control.
            if key == VK_TAB.0 || key == 0x09 {
                if msg == WM_KEYDOWN
                    && let Some(sheet) = with(|a| a.sheet.hwnd)
                {
                    let _ = SetFocus(Some(sheet));
                    nav_key(main, VK_TAB.0);
                }
                return LRESULT(0);
            }
        }
        DefSubclassProc(h, msg, wp, lp)
    }
}
