//! The window: layout, the results list, keys, the tray icon and the hotkey.
//!
//! State lives in one [`App`] per UI thread. Win32 calls that can send messages back to us
//! synchronously (resizing, list view updates) are made after the state is released, so a
//! nested message never finds it borrowed.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use quicksearch_proto::{QueryOptions, QueryRequest, Row, Sort};
use windows::Win32::Foundation::{COLORREF, ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BITMAP, BLENDFUNCTION, BeginPaint, COLOR_GRAYTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    ClientToScreen, CreateCompatibleDC, CreateFontIndirectW, DT_END_ELLIPSIS, DT_NOPREFIX, DT_PATH_ELLIPSIS, DT_SINGLELINE, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, FW_BOLD, FillRect, GetMonitorInfoW, GetObjectW, GetSysColor, GetSysColorBrush, HALFTONE, HBITMAP,
    HDC, HFONT, HGDIOBJ, InvalidateRect, LOGFONTW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow, PAINTSTRUCT,
    SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetStretchBltMode, SetTextColor, StretchBlt, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, SetFocus, UnregisterHotKey, VK_APPS, VK_BACK, VK_CONTROL, VK_DOWN,
    VK_ESCAPE, VK_F1, VK_F4, VK_F5, VK_F10, VK_HOME, VK_MENU, VK_NEXT, VK_RETURN, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK,
    NOTIFYICONDATAW, SHFILEINFOW, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SetWindowSubclass,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::fmt::{self, wide};
use crate::preview::{Preview, PreviewWorker};
use crate::settings::{self, Settings};
use crate::shell::{self, Picked};
use crate::updater::{self, Version};
use crate::worker::{self, Batch, Job, Worker};
use crate::{WM_APP_PREVIEW, WM_APP_RESULTS, WM_APP_UPDATE};

const CLASS: PCWSTR = w!("QuickSearchWindow");
const PREVIEW_CLASS: PCWSTR = w!("QuickSearchPreview");
const WM_APP_TRAY: u32 = WM_APP + 3;
const WM_APP_SHOW: u32 = WM_APP + 4;
const WM_APP_QUIT: u32 = WM_APP + 5;

const ID_EDIT: usize = 10;
const ID_LIST: usize = 11;
const ID_STATUS: usize = 12;
const ID_PREVIEW_TEXT: usize = 13;
const TIMER_SEARCH: usize = 1;
const TIMER_PREVIEW: usize = 2;
const TIMER_UPDATE_INIT: usize = 3;
const TIMER_UPDATE_DAILY: usize = 4;
const TIMER_TOAST: usize = 5;
const HOTKEY_ID: i32 = 1;

const CMD_SHOW: usize = 1001;
const CMD_AUTOSTART: usize = 1002;
const CMD_SETTINGS: usize = 1003;
const CMD_EXIT: usize = 1004;
const CMD_UPDATE: usize = 1005;
const CMD_HELP: usize = 1006;

const UPDATE_INIT_DELAY_MS: u32 = 30_000;
const UPDATE_DAILY_MS: u32 = 24 * 60 * 60 * 1000;
const TOAST_MS: u32 = 2_000;

enum UpdateEvent {
    Checked { manual: bool, result: Result<Option<Version>, String> },
    Downloaded { result: Result<PathBuf, String> },
}

/// Wait this long after the last keystroke before searching (a query takes a few ms).
const TYPE_DELAY_MS: u32 = 15;
/// Wait this long after the selection moves before building a preview (arrow-key scrolling).
const PREVIEW_DELAY_MS: u32 = 60;

const COLUMNS: [(&str, i32); 4] = [("Name", 260), ("Folder", 380), ("Size", 90), ("Modified", 130)];

struct App {
    hwnd: HWND,
    edit: HWND,
    list: HWND,
    status: HWND,
    preview: HWND,
    preview_text: HWND,
    dpi: u32,
    font: HFONT,
    big_font: HFONT,
    bold_font: HFONT,
    mono_font: HFONT,
    tray_icon: HICON,
    worker: Worker,
    previewer: PreviewWorker,
    settings: Settings,
    /// Hotkey actually registered, for the tray tooltip ("" if none worked).
    hotkey: String,
    taskbar_created: u32,

    generation: u64,
    loaded_generation: u64,
    req: QueryRequest,
    sort: Sort,
    rows: Vec<Row>,
    pinned: usize,
    /// Service rows fetched so far for this search (pins excluded): the next page's offset.
    fetched: u32,
    total: u64,
    elapsed_us: u32,
    recent: bool,
    loading_more: bool,
    error: Option<String>,

    icons: HashMap<String, i32>,
    preview_generation: u64,
    shown_preview: Option<Preview>,
    preview_row: Option<usize>,

    update_busy: bool,
    available_update: Option<Version>,
    update_event: Arc<Mutex<Option<UpdateEvent>>>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` on the app state, unless it's already in use further up the stack.
fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn send(h: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    unsafe { SendMessageW(h, msg, Some(WPARAM(wp)), Some(LPARAM(lp))).0 }
}

fn loword(x: usize) -> u32 {
    (x & 0xFFFF) as u32
}

fn hiword(x: usize) -> u32 {
    ((x >> 16) & 0xFFFF) as u32
}

fn key_down(vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

pub fn run() {
    let quit = std::env::args().any(|a| a == "--quit");
    if quit {
        unsafe {
            if let Ok(h) = FindWindowW(CLASS, PCWSTR::null()) {
                let _ = PostMessageW(Some(h), WM_APP_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        return;
    }
    let tray_only = std::env::args().any(|a| a == "--tray");
    updater::clean_up();
    unsafe {
        // One window per user session: a second start brings the first one forward.
        let _mutex = windows::Win32::System::Threading::CreateMutexW(None, true, w!("Local\\QuickSearch.Window"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !tray_only && let Ok(h) = FindWindowW(CLASS, PCWSTR::null()) {
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(h, Some(&mut pid));
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
                let _ = PostMessageW(Some(h), WM_APP_SHOW, WPARAM(0), LPARAM(0));
            }
            return;
        }
        let _ = OleInitialize(None); // drag and drop, the shell's menus
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let inst: HINSTANCE = GetModuleHandleW(None).map(|m| HINSTANCE(m.0)).unwrap_or_default();
        let icon = app_icon(32);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hIcon: icon,
            hIconSm: app_icon(16),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let pc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(preview_proc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: PREVIEW_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&pc);

        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("Quick Search"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            960,
            600,
            None,
            None,
            Some(inst),
            None,
        ) else {
            return;
        };
        create_children(hwnd, inst);
        register_hotkey(hwnd);
        add_tray_icon(hwnd);
        place_window(hwnd);
        layout(hwnd);
        if !tray_only {
            show(hwnd);
        }
        start_search(hwnd); // fills the recent list
        SetTimer(Some(hwnd), TIMER_UPDATE_INIT, UPDATE_INIT_DELAY_MS, None);
        SetTimer(Some(hwnd), TIMER_UPDATE_DAILY, UPDATE_DAILY_MS, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN) && global_key(hwnd, msg.wParam.0 as u16) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---- Building the window ----------------------------------------------------------------

unsafe fn create_children(hwnd: HWND, inst: HINSTANCE) {
    unsafe {
        let child = |ex: WINDOW_EX_STYLE, class: PCWSTR, style: WINDOW_STYLE, id: usize, parent: HWND| -> HWND {
            CreateWindowExW(
                ex,
                class,
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                10,
                10,
                Some(parent),
                Some(HMENU(id as *mut c_void)),
                Some(inst),
                None,
            )
            .unwrap_or_default()
        };
        let edit = child(WS_EX_CLIENTEDGE, w!("EDIT"), WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_TABSTOP, ID_EDIT, hwnd);
        let cue = wide("Search files & folders (Alt+D to focus · F1 for shortcuts & filters)");
        send(edit, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
        let list = child(
            WS_EX_CLIENTEDGE,
            WC_LISTVIEWW,
            WINDOW_STYLE(LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS) | WS_TABSTOP,
            ID_LIST,
            hwnd,
        );
        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_HEADERDRAGDROP | LVS_EX_LABELTIP;
        send(list, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex as isize);
        let _ = windows::Win32::UI::Controls::SetWindowTheme(list, w!("Explorer"), PCWSTR::null());
        let mut info = SHFILEINFOW::default();
        let images = SHGetFileInfoW(
            w!("C:\\"),
            FILE_ATTRIBUTE_DIRECTORY,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        );
        send(list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, images as isize);
        for (i, (name, width)) in COLUMNS.iter().enumerate() {
            let text = wide(name);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                fmt: if i == 2 { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                cx: *width,
                pszText: windows::core::PWSTR(text.as_ptr() as *mut u16),
                ..Default::default()
            };
            send(list, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
        }
        let status = child(WINDOW_EX_STYLE(0), STATUSCLASSNAMEW, WINDOW_STYLE(SBARS_SIZEGRIP), ID_STATUS, hwnd);
        let preview = child(WINDOW_EX_STYLE(0), PREVIEW_CLASS, WS_CLIPCHILDREN, 0, hwnd);
        let preview_text = child(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL) as u32) | WS_VSCROLL | WS_HSCROLL,
            ID_PREVIEW_TEXT,
            preview,
        );
        send(preview_text, EM_SETLIMITTEXT, 0, 0);
        let _ = ShowWindow(preview_text, SW_HIDE);
        let _ = SetWindowSubclass(edit, Some(edit_proc), 1, 0);
        let _ = SetWindowSubclass(list, Some(list_proc), 2, 0);

        let wake = |msg: u32| {
            let h = hwnd.0 as isize;
            move || {
                let _ = PostMessageW(Some(HWND(h as *mut c_void)), msg, WPARAM(0), LPARAM(0));
            }
        };
        let settings = Settings::load();
        let dpi = GetDpiForWindow(hwnd).max(96);
        let fonts = make_fonts(dpi);
        let app = App {
            hwnd,
            edit,
            list,
            status,
            preview,
            preview_text,
            dpi,
            font: fonts.0,
            big_font: fonts.1,
            bold_font: fonts.2,
            mono_font: fonts.3,
            tray_icon: app_icon(16),
            worker: Worker::start(wake(WM_APP_RESULTS)),
            previewer: PreviewWorker::start(wake(WM_APP_PREVIEW)),
            settings,
            hotkey: String::new(),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            generation: 0,
            loaded_generation: 0,
            req: QueryRequest::default(),
            sort: Sort::Relevance,
            rows: Vec::new(),
            pinned: 0,
            fetched: 0,
            total: 0,
            elapsed_us: 0,
            recent: true,
            loading_more: false,
            error: None,
            icons: HashMap::new(),
            preview_generation: 0,
            shown_preview: None,
            preview_row: None,
            update_busy: false,
            available_update: None,
            update_event: Arc::new(Mutex::new(None)),
        };
        APP.with(|c| *c.borrow_mut() = Some(app));
        apply_fonts();
    }
}

/// Message font, a larger one for the search box, bold (pinned rows) and monospace (text
/// previews), at `dpi`.
fn make_fonts(dpi: u32) -> (HFONT, HFONT, HFONT, HFONT) {
    let mut ncm = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
    unsafe {
        let _ = SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, ncm.cbSize, Some(&mut ncm as *mut _ as *mut c_void), 0, dpi);
        let base = ncm.lfMessageFont;
        let font = CreateFontIndirectW(&base);
        let mut big: LOGFONTW = base;
        big.lfHeight = base.lfHeight * 13 / 10;
        let mut bold: LOGFONTW = base;
        bold.lfWeight = FW_BOLD.0 as i32;
        let mut mono: LOGFONTW = base;
        let face = wide("Consolas");
        mono.lfFaceName = [0; 32];
        mono.lfFaceName[..face.len()].copy_from_slice(&face);
        (font, CreateFontIndirectW(&big), CreateFontIndirectW(&bold), CreateFontIndirectW(&mono))
    }
}

fn apply_fonts() {
    let Some((edit, list, status, text, font, big, mono)) =
        with(|a| (a.edit, a.list, a.status, a.preview_text, a.font, a.big_font, a.mono_font))
    else {
        return;
    };
    send(edit, WM_SETFONT, big.0 as usize, 1);
    send(list, WM_SETFONT, font.0 as usize, 1);
    send(status, WM_SETFONT, font.0 as usize, 1);
    send(text, WM_SETFONT, mono.0 as usize, 1);
}

/// Size and Modified keep their width; Name and Folder share the rest (2 : 3), so all four
/// columns always fit without a horizontal scroll bar. When the list is narrow, Size and
/// Modified give up width too (never more than 45% of the list between them).
fn fit_columns(list: HWND, dpi: u32) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(list, &mut rc);
        let scroll = windows::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXVSCROLL, dpi);
        let widths = column_widths(rc.right - scroll, px(dpi, COLUMNS[2].1), px(dpi, COLUMNS[3].1));
        for (i, w) in widths.into_iter().enumerate() {
            send(list, LVM_SETCOLUMNWIDTH, i, w as isize);
        }
    }
}

/// Name, Folder, Size and Modified widths for `avail` pixels; they never add up to more.
fn column_widths(avail: i32, size: i32, modified: i32) -> [i32; 4] {
    let avail = avail.max(0);
    let fixed_max = avail * 45 / 100;
    let (size, modified) = if size + modified > fixed_max {
        let s = size * fixed_max / (size + modified).max(1);
        (s, fixed_max - s)
    } else {
        (size, modified)
    };
    let rest = avail - size - modified;
    let name = rest * 2 / 5;
    [name, rest - name, size, modified]
}

fn px(dpi: u32, v: i32) -> i32 {
    v * dpi as i32 / 96
}

/// Search box on top, results on the left, preview on the right, status bar at the bottom.
fn layout(hwnd: HWND) {
    let Some((edit, list, status, preview, show_preview, dpi, has_text)) = with(|a| {
        (a.edit, a.list, a.status, a.preview, a.settings.preview, a.dpi, a.shown_preview.as_ref().is_some_and(|p| p.text.is_some()))
    }) else {
        return;
    };
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        send(status, WM_SIZE, 0, 0);
        let mut src = RECT::default();
        let _ = GetWindowRect(status, &mut src);
        let status_h = src.bottom - src.top;
        let pad = px(dpi, 8);
        let edit_h = px(dpi, 32);
        let w = rc.right;
        let h = rc.bottom - status_h;
        let _ = MoveWindow(edit, pad, pad, w - 2 * pad, edit_h, true);
        let top = pad + edit_h + pad;
        let body_h = (h - top - pad).max(0);
        let preview_w = if show_preview && w > px(dpi, 700) { (w * 35 / 100).clamp(px(dpi, 240), px(dpi, 520)) } else { 0 };
        let list_w = w - 2 * pad - if preview_w > 0 { preview_w + pad } else { 0 };
        let _ = MoveWindow(list, pad, top, list_w.max(0), body_h, true);
        fit_columns(list, dpi);
        if preview_w > 0 {
            let _ = MoveWindow(preview, pad + list_w + pad, top, preview_w, body_h, true);
            let _ = ShowWindow(preview, SW_SHOWNA);
        } else {
            let _ = ShowWindow(preview, SW_HIDE);
        }
        layout_preview(preview_w, body_h, dpi, has_text);
    }
}

/// Where the thumbnail, the details and the text box go inside the preview pane.
struct PreviewLayout {
    thumb: RECT,
    details: RECT,
    text: RECT,
}

fn preview_layout(w: i32, h: i32, dpi: u32, has_text: bool) -> PreviewLayout {
    let thumb_h = if has_text { px(dpi, 56) } else { (h * 45 / 100).min(px(dpi, 280)) };
    let line = px(dpi, 20);
    let details_h = line * 7;
    let thumb = RECT { left: 0, top: 0, right: w, bottom: thumb_h };
    let details = RECT { left: px(dpi, 4), top: thumb_h + px(dpi, 8), right: w - px(dpi, 4), bottom: thumb_h + px(dpi, 8) + details_h };
    let text = RECT { left: 0, top: details.bottom + px(dpi, 6), right: w, bottom: h };
    PreviewLayout { thumb, details, text }
}

fn layout_preview(w: i32, h: i32, dpi: u32, has_text: bool) {
    let Some(text) = with(|a| a.preview_text) else {
        return;
    };
    let l = preview_layout(w, h, dpi, has_text);
    unsafe {
        let _ = MoveWindow(text, l.text.left, l.text.top, l.text.right - l.text.left, (l.text.bottom - l.text.top).max(0), true);
        let _ = ShowWindow(text, if has_text && w > 0 { SW_SHOWNA } else { SW_HIDE });
    }
}

/// The saved position (clamped onto a visible monitor), or centered on the screen with the
/// mouse at 960×600 (scaled).
fn place_window(hwnd: HWND) {
    let Some((rect, dpi)) = with(|a| (a.settings.rect, a.dpi)) else {
        return;
    };
    unsafe {
        let (x, y, w, h) = match rect {
            Some((rx, ry, rw, rh)) => {
                let target = RECT { left: rx, top: ry, right: rx + rw, bottom: ry + rh };
                let mon = MonitorFromRect(&target, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    let wa = mi.rcWork;
                    let w = rw.min(wa.right - wa.left).max(px(dpi, 480));
                    let h = rh.min(wa.bottom - wa.top).max(px(dpi, 300));
                    let x = rx.clamp(wa.left, (wa.right - w).max(wa.left));
                    let y = ry.clamp(wa.top, (wa.bottom - h).max(wa.top));
                    (x, y, w, h)
                } else {
                    (rx, ry, rw, rh)
                }
            }
            None => {
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(mon, &mut mi);
                let wa = mi.rcWork;
                let (w, h) = (px(dpi, 960).min(wa.right - wa.left), px(dpi, 600).min(wa.bottom - wa.top));
                (wa.left + (wa.right - wa.left - w) / 2, wa.top + (wa.bottom - wa.top - h) / 3, w, h)
            }
        };
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn show(hwnd: HWND) {
    let Some(edit) = with(|a| a.edit) else { return };
    unsafe {
        let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
    }
    send(edit, EM_SETSEL, 0, -1);
}

fn hide(hwnd: HWND) {
    remember_rect(hwnd);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

fn remember_rect(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return;
        }
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if GetWindowPlacement(hwnd, &mut wp).is_ok() {
            let r = wp.rcNormalPosition;
            with(|a| {
                a.settings.rect = Some((r.left, r.top, r.right - r.left, r.bottom - r.top));
                a.settings.save();
            });
        }
    }
}

// ---- Tray icon and hotkey ---------------------------------------------------------------

/// The app icon from `assets/app.ico`, built into the exe (no resource compiler needed).
fn app_icon(size: i32) -> HICON {
    static ICO: &[u8] = include_bytes!("../../../assets/app.ico");
    let count = u16::from_le_bytes([ICO[4], ICO[5]]) as usize;
    let mut best: Option<(i32, usize, usize)> = None;
    for i in 0..count {
        let e = &ICO[6 + i * 16..6 + i * 16 + 16];
        let w = if e[0] == 0 { 256 } else { e[0] as i32 };
        let len = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        if off + len > ICO.len() {
            continue;
        }
        // The smallest image at least as big as wanted, else the biggest.
        let better = match best {
            None => true,
            Some((bw, _, _)) => (w >= size && (bw < size || w < bw)) || (bw < size && w > bw),
        };
        if better {
            best = Some((w, off, len));
        }
    }
    let Some((_, off, len)) = best else {
        return HICON::default();
    };
    unsafe { CreateIconFromResourceEx(&ICO[off..off + len], true, 0x0003_0000, size, size, LR_DEFAULTCOLOR).unwrap_or_default() }
}

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let (hicon, hotkey) = with(|a| (a.tray_icon, a.hotkey.clone())).unwrap_or_default();
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: hicon,
        ..Default::default()
    };
    let tip = if hotkey.is_empty() { "Quick Search".to_owned() } else { format!("Quick Search ({hotkey})") };
    let t = wide(&tip);
    let n = t.len().min(nid.szTip.len().saturating_sub(1));
    nid.szTip[..n].copy_from_slice(&t[..n]);
    nid
}

fn add_tray_icon(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &tray_data(hwnd));
    }
}

/// Registers the hotkey from the settings, or `Ctrl+Alt+F` (then `Ctrl+Alt+Space`) if that one is taken.
fn register_hotkey(hwnd: HWND) {
    let wanted = with(|a| a.settings.hotkey.clone()).unwrap_or_default();
    for key in [wanted.as_str(), "Ctrl+Alt+F", "Ctrl+Alt+Space"] {
        let Some((mods, vk)) = settings::parse_hotkey(key) else {
            continue;
        };
        if unsafe { RegisterHotKey(Some(hwnd), HOTKEY_ID, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, vk) }.is_ok() {
            with(|a| a.hotkey = key.to_owned());
            return;
        }
    }
}

fn tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let (hotkey, avail, busy) = with(|a| (a.hotkey.clone(), a.available_update, a.update_busy)).unwrap_or_default();
        let show_label = wide(&if hotkey.is_empty() { "Show Quick Search".to_owned() } else { format!("Show Quick Search\t{hotkey}") });
        let auto = wide("Start with Windows");
        let settings_label = wide("Edit settings…");
        let help_label = wide("Shortcuts & filters…\tF1");
        let update_label = wide(&match (avail, busy) {
            (_, true) => "Checking for updates…".to_owned(),
            (Some(v), false) => format!("Install update v{v}…"),
            (None, false) => format!("Check for updates (v{})", updater::current()),
        });
        let exit = wide("Exit");
        let _ = AppendMenuW(menu, MF_STRING, CMD_SHOW, PCWSTR(show_label.as_ptr()));
        let checked = if settings::autostart_enabled() { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | checked, CMD_AUTOSTART, PCWSTR(auto.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, PCWSTR(settings_label.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, CMD_HELP, PCWSTR(help_label.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let update_flags = if busy { MF_STRING | MF_GRAYED } else { MF_STRING };
        let _ = AppendMenuW(menu, update_flags, CMD_UPDATE, PCWSTR(update_label.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, PCWSTR(exit.as_ptr()));
        let _ = SetMenuDefaultItem(menu, CMD_SHOW as u32, 0);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Needed so the menu closes when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenuEx(menu, (TPM_RIGHTBUTTON | TPM_BOTTOMALIGN).0, pt.x, pt.y, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

fn show_update_balloon(hwnd: HWND, version: Version) {
    let mut nid = tray_data(hwnd);
    nid.uFlags |= NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    let title = wide("Quick Search update available");
    let body = wide(&format!("Version {version} is ready. Click here or right-click the tray icon to install."));
    let tn = title.len().min(nid.szInfoTitle.len().saturating_sub(1));
    nid.szInfoTitle[..tn].copy_from_slice(&title[..tn]);
    let bn = body.len().min(nid.szInfo.len().saturating_sub(1));
    nid.szInfo[..bn].copy_from_slice(&body[..bn]);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn msg_box(hwnd: HWND, text: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let t = wide(text);
    let cap = wide("Quick Search");
    unsafe {
        let owner = if IsWindowVisible(hwnd).as_bool() { Some(hwnd) } else { None };
        MessageBoxW(owner, PCWSTR(t.as_ptr()), PCWSTR(cap.as_ptr()), flags | MB_SETFOREGROUND)
    }
}

fn show_help(hwnd: HWND) {
    const HELP: &str = "\
Keyboard Shortcuts
  Ctrl+Alt+F           Show / hide Quick Search from anywhere
  Alt+D / Ctrl+L / K   Focus search box & select all
  Tab / Shift+Tab      Switch between search box and results
  Enter                Open selected file or folder
  Ctrl+Enter           Show in File Explorer
  Ctrl+Shift+T         Open terminal in selected folder
  Ctrl+C               Copy full path(s)
  Ctrl+Shift+C         Copy folder path(s)
  Ctrl+Shift+N         Copy file name(s)
  Ctrl+1 .. Ctrl+9     Open result #1–#9 immediately
  Ctrl+P / Alt+P       Toggle preview pane
  Alt+Enter            File properties
  Esc                  Clear search (press again to hide)
  Ctrl+W               Hide to tray

Query Filters
  ext:pdf;docx         Filter by extension
  file: / folder:      Files or folders only
  size:>100mb          Size filter (b, kb, mb, gb)
  dm:today / dc:<7d    Date modified / created (today, 7d, 2026-01..)
  !word                Exclude matches
  regex:pattern        Regular expression";
    msg_box(hwnd, HELP, MB_OK | MB_ICONINFORMATION);
}

fn start_update_check(hwnd: HWND, manual: bool) {
    let Some(slot) = with(|a| {
        if a.update_busy {
            return None;
        }
        a.update_busy = true;
        Some(Arc::clone(&a.update_event))
    })
    .flatten() else {
        return;
    };
    let h = hwnd.0 as isize;
    std::thread::spawn(move || {
        let result = updater::latest();
        *slot.lock().unwrap() = Some(UpdateEvent::Checked { manual, result });
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut c_void)), WM_APP_UPDATE, WPARAM(0), LPARAM(0));
        }
    });
}

fn prompt_and_install_update(hwnd: HWND, version: Version) {
    // Hold `update_busy` across the modal MessageBoxW so timers / tray clicks can't re-enter.
    let Some(slot) = with(|a| {
        if a.update_busy {
            return None;
        }
        a.update_busy = true;
        Some(Arc::clone(&a.update_event))
    })
    .flatten() else {
        return;
    };
    let msg = format!(
        "Quick Search v{version} is available (you have v{}).\n\nDownload and install it now? Windows will ask for administrator permission to update the service.",
        updater::current()
    );
    if msg_box(hwnd, &msg, MB_YESNO | MB_ICONINFORMATION) != IDYES {
        with(|a| a.update_busy = false);
        return;
    }
    let h = hwnd.0 as isize;
    std::thread::spawn(move || {
        let result = updater::download(version);
        *slot.lock().unwrap() = Some(UpdateEvent::Downloaded { result });
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut c_void)), WM_APP_UPDATE, WPARAM(0), LPARAM(0));
        }
    });
}

fn take_update_event(hwnd: HWND) {
    let Some(ev) = with(|a| {
        a.update_busy = false;
        a.update_event.lock().unwrap().take()
    })
    .flatten() else {
        return;
    };
    match ev {
        UpdateEvent::Checked { manual, result } => match result {
            Ok(Some(v)) if v > updater::current() => {
                let first_notice = with(|a| {
                    let was = a.available_update;
                    a.available_update = Some(v);
                    was != Some(v)
                })
                .unwrap_or(false);
                if manual {
                    prompt_and_install_update(hwnd, v);
                } else if first_notice {
                    show_update_balloon(hwnd, v);
                }
            }
            Ok(_) => {
                if manual {
                    msg_box(hwnd, &format!("You're on the latest version (v{}).", updater::current()), MB_OK | MB_ICONINFORMATION);
                }
            }
            Err(e) => {
                if manual {
                    msg_box(hwnd, &format!("Couldn't check for updates:\n{e}"), MB_OK | MB_ICONERROR);
                }
            }
        },
        UpdateEvent::Downloaded { result } => match result {
            Ok(path) => match updater::run_installer(&path) {
                Ok(()) => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                Err(e) => {
                    msg_box(hwnd, &e, MB_OK | MB_ICONWARNING);
                }
            },
            Err(e) => {
                msg_box(hwnd, &format!("Update failed:\n{e}"), MB_OK | MB_ICONERROR);
            }
        },
    }
}

// ---- Searching --------------------------------------------------------------------------

fn search_text(edit: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(edit).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(edit, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..got])
    }
}

/// Starts a search for what's in the box (or the recent list if it's empty).
fn start_search(_hwnd: HWND) {
    let Some(edit) = with(|a| a.edit) else { return };
    let text = search_text(edit);
    with(|a| {
        a.generation += 1;
        a.loading_more = false;
        if text.trim().is_empty() {
            a.worker.send(Job::Recent { generation: a.generation });
        } else {
            a.req = QueryRequest {
                text,
                offset: 0,
                max: worker::PAGE,
                sort: a.sort,
                options: QueryOptions { fuzzy: true, ..Default::default() },
                fields: worker::FIELDS,
            };
            a.worker.send(Job::Query { generation: a.generation, req: a.req.clone() });
        }
    });
}

/// Asks for the next page once the list scrolls near the end of what's loaded.
fn maybe_load_more(upto: usize) {
    with(|a| {
        if a.recent || a.loading_more || a.loaded_generation != a.generation || a.error.is_some() || (a.fetched as u64) >= a.total {
            return;
        }
        if upto + 100 < a.rows.len() {
            return;
        }
        a.loading_more = true;
        let mut req = a.req.clone();
        req.offset = a.fetched;
        a.worker.send(Job::More { generation: a.generation, req });
    });
}

fn take_results() {
    let batches: Vec<Batch> = match with(|a| a.worker.done.lock().unwrap().drain(..).collect()) {
        Some(b) => b,
        None => return,
    };
    for b in batches {
        apply_batch(b);
    }
}

fn apply_batch(b: Batch) {
    let Some(update) = with(|a| {
        if b.generation != a.generation {
            return None; // an older search
        }
        a.error = b.error.clone();
        if b.append {
            a.loading_more = false;
            let pins = &a.rows[..a.pinned];
            let fresh: Vec<Row> =
                b.rows.into_iter().filter(|r| !pins.iter().any(|p| quicksearch_client::frecency::eq_path(&p.path, &r.path))).collect();
            a.rows.extend(fresh);
            a.fetched += b.fetched;
            if b.error.is_none() {
                a.total = if b.fetched == 0 { a.fetched as u64 } else { b.total };
            }
        } else if b.error.is_none() || b.recent {
            a.loaded_generation = b.generation;
            a.rows = b.rows;
            a.pinned = b.pinned;
            a.fetched = b.fetched;
            a.total = b.total;
            a.elapsed_us = b.elapsed_us;
            a.recent = b.recent;
        }
        Some((a.list, a.rows.len(), b.append))
    })
    .flatten() else {
        return;
    };
    let (list, n, append) = update;
    let flags = if append { LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL } else { 0 };
    send(list, LVM_SETITEMCOUNT, n, flags as isize);
    if !append {
        // New results: drop the old selection, or Enter would open whatever now sits in that row.
        let clear = LVITEMW {
            stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
            state: LIST_VIEW_ITEM_STATE_FLAGS(0),
            ..Default::default()
        };
        send(list, LVM_SETITEMSTATE, usize::MAX, &clear as *const _ as isize);
        unsafe {
            let _ = InvalidateRect(Some(list), None, true);
        }
        send(list, LVM_ENSUREVISIBLE, 0, 0);
        queue_preview();
    }
    update_status();
}

fn update_status() {
    let Some((status, text)) = with(|a| {
        let text = if let Some(e) = &a.error {
            e.clone()
        } else if a.recent {
            if a.rows.is_empty() {
                "Type to search. Files you open from here show up when the box is empty.".into()
            } else {
                "Recently opened".into()
            }
        } else {
            let mut s = format!(
                "{} {}  ·  {:.1} ms",
                fmt::group(a.total),
                if a.total == 1 { "result" } else { "results" },
                a.elapsed_us as f64 / 1000.0
            );
            if a.pinned > 0 {
                s.push_str(&format!("  ·  {} you opened before, on top", a.pinned));
            }
            s
        };
        (a.status, text)
    }) else {
        return;
    };
    let t = wide(&text);
    send(status, SB_SETTEXTW, 0, t.as_ptr() as isize);
}

/// Cycles a column through its orders and back to relevance.
fn column_click(col: usize) {
    let next = with(|a| {
        let order: &[Sort] = match col {
            0 => &[Sort::NameAsc, Sort::NameDesc],
            1 => &[Sort::PathAsc, Sort::PathDesc],
            2 => &[Sort::SizeDesc, Sort::SizeAsc],
            _ => &[Sort::ModifiedDesc, Sort::ModifiedAsc],
        };
        a.sort = match order.iter().position(|&s| s == a.sort) {
            None => order[0],
            Some(i) if i + 1 < order.len() => order[i + 1],
            Some(_) => Sort::Relevance,
        };
        (a.hwnd, a.list, a.sort)
    });
    let Some((hwnd, list, sort)) = next else {
        return;
    };
    let header = HWND(send(list, LVM_GETHEADER, 0, 0) as *mut c_void);
    for i in 0..COLUMNS.len() {
        let mut item = HDITEMW { mask: HDI_FORMAT, ..Default::default() };
        send(header, HDM_GETITEMW, i, &mut item as *mut _ as isize);
        item.fmt = HEADER_CONTROL_FORMAT_FLAGS(item.fmt.0 & !(HDF_SORTUP.0 | HDF_SORTDOWN.0));
        let arrow = match (i, sort) {
            (0, Sort::NameAsc) | (1, Sort::PathAsc) | (2, Sort::SizeAsc) | (3, Sort::ModifiedAsc) => HDF_SORTUP,
            (0, Sort::NameDesc) | (1, Sort::PathDesc) | (2, Sort::SizeDesc) | (3, Sort::ModifiedDesc) => HDF_SORTDOWN,
            _ => HEADER_CONTROL_FORMAT_FLAGS(0),
        };
        item.fmt = HEADER_CONTROL_FORMAT_FLAGS(item.fmt.0 | arrow.0);
        send(header, HDM_SETITEMW, i, &item as *const _ as isize);
    }
    start_search(hwnd);
}

// ---- The list ---------------------------------------------------------------------------

fn icon_index(a: &mut App, name: &str, is_dir: bool) -> i32 {
    let key = if is_dir {
        "\\dir".to_owned()
    } else {
        match name.rsplit_once('.') {
            Some((_, ext)) => ext.to_lowercase(),
            None => String::new(),
        }
    };
    if let Some(&i) = a.icons.get(&key) {
        return i;
    }
    let probe = wide(if is_dir { "folder" } else { name });
    let mut info = SHFILEINFOW::default();
    let attrs = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
    unsafe {
        SHGetFileInfoW(
            PCWSTR(probe.as_ptr()),
            attrs,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        );
    }
    a.icons.insert(key, info.iIcon);
    info.iIcon
}

/// Fills one cell of the virtual list.
unsafe fn get_disp_info(di: &mut NMLVDISPINFOW) {
    let item = &mut di.item;
    let row = item.iItem as usize;
    let sub = item.iSubItem;
    let want_text = item.mask & LVIF_TEXT == LVIF_TEXT && !item.pszText.is_null() && item.cchTextMax > 0;
    let want_image = item.mask & LVIF_IMAGE == LVIF_IMAGE;
    let got = with(|a| {
        let r = a.rows.get(row)?;
        let path = quicksearch_proto::wtf8::to_string_lossy(&r.path).into_owned();
        let is_dir = r.is_dir;
        let (name, folder) = fmt::split_path(&path);
        let text = match sub {
            0 => name.to_owned(),
            1 => folder.to_owned(),
            2 => r.size.filter(|_| !is_dir).map(fmt::size).unwrap_or_default(),
            _ => r.modified.map(fmt::filetime).unwrap_or_default(),
        };
        let name = name.to_owned();
        let image = if want_image && sub == 0 { Some(icon_index(a, &name, is_dir)) } else { None };
        Some((text, image))
    })
    .flatten();
    let Some((text, image)) = got else { return };
    if want_text {
        let max = item.cchTextMax as usize - 1;
        let w: Vec<u16> = text.encode_utf16().take(max).collect();
        unsafe {
            std::ptr::copy_nonoverlapping(w.as_ptr(), item.pszText.0, w.len());
            *item.pszText.0.add(w.len()) = 0;
        }
    }
    if let Some(i) = image {
        item.iImage = i;
    }
    maybe_load_more(row);
}

/// Selected rows (or just the focused/first one when none is selected).
fn selected_rows(fallback_first: bool) -> Vec<usize> {
    let Some((list, n)) = with(|a| (a.list, a.rows.len())) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut i: isize = -1;
    loop {
        i = send(list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
        if i < 0 || out.len() >= 1000 {
            break;
        }
        out.push(i as usize);
    }
    if out.is_empty() && fallback_first && n > 0 {
        out.push(0);
    }
    out
}

fn paths_of(rows: &[usize]) -> Vec<Vec<u8>> {
    with(|a| rows.iter().filter_map(|&i| a.rows.get(i).map(|r| r.path.clone())).collect()).unwrap_or_default()
}

/// Enter: open the selected items (at most 10). Ctrl+Enter: show them in their folder.
fn open_selected(in_folder: bool) {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    let paths = paths_of(&selected_rows(true));
    let mut any = false;
    for p in paths.iter().take(10) {
        let ok = if in_folder { shell::show_in_folder(p) } else { shell::open(hwnd, p) };
        if ok {
            any = true;
            with(|a| a.worker.send(Job::Opened(p.clone())));
        }
    }
    if any {
        hide(hwnd);
    }
}

fn flash_status(text: &str) {
    let Some((hwnd, status)) = with(|a| (a.hwnd, a.status)) else { return };
    let msg = wide(text);
    send(status, SB_SETTEXTW, 0, msg.as_ptr() as isize);
    unsafe {
        SetTimer(Some(hwnd), TIMER_TOAST, TOAST_MS, None);
    }
}

fn copy_raw_paths(paths: &[Vec<u8>]) {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    let text: Vec<String> = paths.iter().map(|p| quicksearch_proto::wtf8::to_string_lossy(p).into_owned()).collect();
    if !text.is_empty() && shell::copy_text(hwnd, &text.join("\r\n")) {
        flash_status(&if text.len() == 1 { "Copied full path".to_owned() } else { format!("Copied {} paths", text.len()) });
    }
}

fn copy_paths(rows: &[usize]) {
    copy_raw_paths(&paths_of(rows));
}

fn copy_folder_paths(paths: &[Vec<u8>]) {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    let text: Vec<String> = paths
        .iter()
        .map(|p| {
            let s = quicksearch_proto::wtf8::to_string_lossy(p);
            let (_, folder) = fmt::split_path(&s);
            if folder.is_empty() { s.into_owned() } else { folder.to_owned() }
        })
        .collect();
    if !text.is_empty() && shell::copy_text(hwnd, &text.join("\r\n")) {
        flash_status(&if text.len() == 1 { "Copied folder path".to_owned() } else { format!("Copied {} folder paths", text.len()) });
    }
}

fn copy_names(rows: &[usize]) {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    let text: Vec<String> = paths_of(rows)
        .iter()
        .map(|p| {
            let s = quicksearch_proto::wtf8::to_string_lossy(p);
            let (name, _) = fmt::split_path(&s);
            name.to_owned()
        })
        .collect();
    if !text.is_empty() && shell::copy_text(hwnd, &text.join("\r\n")) {
        flash_status(&if text.len() == 1 { "Copied file name".to_owned() } else { format!("Copied {} file names", text.len()) });
    }
}

fn open_terminal_for_paths(paths: &[Vec<u8>]) {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    if let Some(p) = paths.first()
        && shell::open_terminal(hwnd, p)
    {
        hide(hwnd);
    }
}

fn open_row(index: usize) {
    let Some((hwnd, path)) = with(|a| a.rows.get(index).map(|r| (a.hwnd, r.path.clone()))).flatten() else {
        return;
    };
    if shell::open(hwnd, &path) {
        with(|a| a.worker.send(Job::Opened(path)));
        hide(hwnd);
    }
}

fn handle_escape(hwnd: HWND) {
    let Some(edit) = with(|a| a.edit) else { return };
    if !search_text(edit).is_empty() {
        unsafe {
            let _ = SetWindowTextW(edit, PCWSTR::null());
            let _ = SetFocus(Some(edit));
        }
    } else {
        hide(hwnd);
    }
}

fn properties_of_selected() {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    if let Some(p) = paths_of(&selected_rows(true)).first() {
        shell::properties(hwnd, p);
    }
}

/// Explorer's menu for the selection, at `at` or under the focused row (keyboard).
fn show_context_menu(at: Option<POINT>) {
    let Some((hwnd, list)) = with(|a| (a.hwnd, a.list)) else {
        return;
    };
    let rows = selected_rows(false);
    if rows.is_empty() {
        return;
    }
    let pt = at.unwrap_or_else(|| {
        let mut rc = RECT { left: LVIR_LABEL as i32, ..Default::default() };
        send(list, LVM_GETITEMRECT, rows[0], &mut rc as *mut _ as isize);
        let mut p = POINT { x: rc.left + 8, y: rc.bottom };
        unsafe {
            let _ = ClientToScreen(list, &mut p);
        }
        p
    });
    let paths = paths_of(&rows);
    let refs: Vec<&[u8]> = paths.iter().map(|p| p.as_slice()).collect();
    match shell::context_menu(hwnd, &refs, Some(pt), key_down(VK_SHIFT)) {
        Picked::OpenFolder => {
            if shell::show_in_folder(&paths[0]) {
                with(|a| a.worker.send(Job::Opened(paths[0].clone())));
            }
        }
        Picked::CopyPath => copy_raw_paths(&paths),
        Picked::CopyFolder => copy_folder_paths(&paths),
        Picked::OpenTerminal => open_terminal_for_paths(&paths),
        Picked::Shell => start_search(hwnd), // it may have renamed or deleted something
        Picked::Nothing => {}
    }
}

fn begin_drag() {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    let paths = paths_of(&selected_rows(false));
    let refs: Vec<&[u8]> = paths.iter().map(|p| p.as_slice()).collect();
    shell::drag(hwnd, &refs);
}

/// Bold for pinned rows (files you opened before).
fn custom_draw(cd: &mut NMLVCUSTOMDRAW) -> LRESULT {
    match cd.nmcd.dwDrawStage {
        CDDS_PREPAINT => LRESULT(CDRF_NOTIFYITEMDRAW as isize),
        CDDS_ITEMPREPAINT => {
            let row = cd.nmcd.dwItemSpec;
            let font = with(|a| if row < a.pinned && !a.recent { a.bold_font } else { a.font });
            match font {
                Some(f) => unsafe {
                    SelectObject(cd.nmcd.hdc, HGDIOBJ(f.0));
                    LRESULT(CDRF_NEWFONT as isize)
                },
                None => LRESULT(CDRF_DODEFAULT as isize),
            }
        }
        _ => LRESULT(CDRF_DODEFAULT as isize),
    }
}

// ---- Preview ----------------------------------------------------------------------------

/// The row the preview should show: the focused one, else the first.
fn preview_target() -> Option<usize> {
    let (list, n) = with(|a| (a.list, a.rows.len()))?;
    if n == 0 {
        return None;
    }
    let focused = send(list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize);
    Some(if focused >= 0 && (focused as usize) < n { focused as usize } else { 0 })
}

fn queue_preview() {
    if let Some(hwnd) = with(|a| a.hwnd) {
        unsafe {
            SetTimer(Some(hwnd), TIMER_PREVIEW, PREVIEW_DELAY_MS, None);
        }
    }
}

fn request_preview() {
    let target = preview_target();
    with(|a| {
        if !a.settings.preview {
            return;
        }
        let Some(row) = target else {
            a.preview_row = None;
            a.preview_generation += 1;
            if let Some(old) = a.shown_preview.take().and_then(|p| p.bitmap) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
            return;
        };
        let path = a.rows[row].path.clone();
        if a.preview_row == Some(row) && a.shown_preview.as_ref().is_some_and(|p| p.path == path) {
            return;
        }
        a.preview_row = Some(row);
        a.preview_generation += 1;
        a.previewer.request(a.preview_generation, path, px(a.dpi, 256));
    });
    if let Some((preview, text)) = with(|a| (a.preview, a.preview_text)) {
        if target.is_none() {
            unsafe {
                let _ = SetWindowTextW(text, PCWSTR::null());
                let _ = ShowWindow(text, SW_HIDE);
                let _ = InvalidateRect(Some(preview), None, true);
            }
        }
    }
}

fn take_preview() {
    let Some(p) = with(|a| a.previewer.done.lock().unwrap().take()).flatten() else {
        return;
    };
    let Some(Some((hwnd, preview, text_box, text))) = with(|a| {
        if p.generation != a.preview_generation {
            if let Some(b) = p.bitmap {
                unsafe {
                    let _ = DeleteObject(b.into());
                }
            }
            return None;
        }
        let text = p.text.clone();
        if let Some(old) = a.shown_preview.replace(p).and_then(|o| o.bitmap) {
            unsafe {
                let _ = DeleteObject(old.into());
            }
        }
        Some((a.hwnd, a.preview, a.preview_text, text))
    }) else {
        return;
    };
    let w = wide(text.as_deref().unwrap_or(""));
    unsafe {
        let _ = SetWindowTextW(text_box, PCWSTR(w.as_ptr()));
        let _ = InvalidateRect(Some(preview), None, true);
    }
    layout(hwnd);
}

fn toggle_preview() {
    let Some(hwnd) = with(|a| {
        a.settings.preview = !a.settings.preview;
        a.settings.save();
        a.hwnd
    }) else {
        return;
    };
    layout(hwnd);
    request_preview();
}

unsafe fn paint_preview(hwnd: HWND, hdc: HDC) {
    let Some(Some((dpi, font, bold, bmp, lines))) = with(|a| {
        let Some(p) = a.shown_preview.as_ref() else {
            let hint = if a.rows.is_empty() { "" } else { "Select a result to preview it here." };
            return Some((a.dpi, a.font, a.bold_font, None, vec![(hint.to_owned(), false)]));
        };
        let path = quicksearch_proto::wtf8::to_string_lossy(&p.path).into_owned();
        let (name, folder) = fmt::split_path(&path);
        let mut lines = vec![(name.to_owned(), true), (folder.to_owned(), false)];
        if !p.type_name.is_empty() {
            lines.push((p.type_name.clone(), false));
        }
        if let Some(s) = p.size {
            lines.push((format!("{}  ({} bytes)", fmt::size(s), fmt::group(s)), false));
        }
        if p.modified != 0 {
            lines.push((format!("Modified  {}", fmt::filetime(p.modified)), false));
        }
        if p.created != 0 {
            lines.push((format!("Created  {}", fmt::filetime(p.created)), false));
        }
        if p.online_only {
            lines.push(("Online-only file: not downloaded for the preview".to_owned(), false));
        }
        Some((a.dpi, a.font, a.bold_font, p.bitmap, lines))
    }) else {
        return;
    };
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let has_text = with(|a| a.shown_preview.as_ref().is_some_and(|p| p.text.is_some())).unwrap_or(false);
        let l = preview_layout(rc.right, rc.bottom, dpi, has_text);
        if let Some(b) = bmp {
            draw_bitmap(hdc, b, l.thumb);
        }
        SetBkMode(hdc, TRANSPARENT);
        let line_h = px(dpi, 20);
        let mut y = l.details.top;
        let mut old_font: Option<HGDIOBJ> = None;
        for (i, (text, strong)) in lines.iter().enumerate() {
            // An empty Vec's pointer is dangling, and DrawTextW with an ellipsis flag reads
            // through it anyway (crashed in USER32).
            if text.is_empty() {
                y += line_h;
                continue;
            }
            let prev = SelectObject(hdc, HGDIOBJ(if *strong { bold.0 } else { font.0 }));
            if old_font.is_none() {
                old_font = Some(prev);
            }
            SetTextColor(hdc, COLORREF(GetSysColor(if i == 0 { COLOR_WINDOWTEXT } else { COLOR_GRAYTEXT })));
            let mut r = RECT { left: l.details.left, top: y, right: l.details.right, bottom: y + line_h };
            let mut w: Vec<u16> = text.encode_utf16().collect();
            let ellipsis = if i == 1 { DT_PATH_ELLIPSIS } else { DT_END_ELLIPSIS };
            DrawTextW(hdc, &mut w, &mut r, DT_SINGLELINE | DT_NOPREFIX | ellipsis);
            y += line_h;
        }
        if let Some(prev) = old_font {
            SelectObject(hdc, prev);
        }
    }
}

/// Draws a thumbnail centered in `area`, preserving alpha for 32-bit bitmaps.
unsafe fn draw_bitmap(hdc: HDC, bmp: HBITMAP, area: RECT) {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(bmp.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void)) == 0 {
            return;
        }
        let (aw, ah) = (area.right - area.left, area.bottom - area.top);
        if aw <= 0 || ah <= 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return;
        }
        let scale = (aw as f64 / bm.bmWidth as f64).min(ah as f64 / bm.bmHeight as f64).min(1.0);
        let (w, h) = ((bm.bmWidth as f64 * scale) as i32, (bm.bmHeight as f64 * scale) as i32);
        let (x, y) = (area.left + (aw - w) / 2, area.top + (ah - h) / 2);
        let mem = CreateCompatibleDC(Some(hdc));
        let old = SelectObject(mem, bmp.into());
        if bm.bmBitsPixel == 32 {
            let blend =
                BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = AlphaBlend(hdc, x, y, w, h, mem, 0, 0, bm.bmWidth, bm.bmHeight, blend);
        } else {
            let prev_mode = SetStretchBltMode(hdc, HALFTONE);
            let _ = StretchBlt(hdc, x, y, w, h, Some(mem), 0, 0, bm.bmWidth, bm.bmHeight, SRCCOPY);
            if prev_mode != 0 {
                let _ = SetStretchBltMode(hdc, windows::Win32::Graphics::Gdi::STRETCH_BLT_MODE(prev_mode));
            }
        }
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
    }
}

// ---- Keys -------------------------------------------------------------------------------

/// Keys that work anywhere in the window (browser-style address bar + quick actions).
fn global_key(hwnd: HWND, vk: u16) -> bool {
    let ctrl = key_down(VK_CONTROL);
    let alt = key_down(VK_MENU);
    let shift = key_down(VK_SHIFT);
    let Some((edit, list)) = with(|a| (a.edit, a.list)) else {
        return false;
    };
    // Focus search box & select all: Alt+D, Ctrl+L, Ctrl+F, Ctrl+K, F4
    if (alt && !ctrl && vk == b'D' as u16)
        || (ctrl && !alt && !shift && matches!(vk as u8, b'L' | b'F' | b'K'))
        || (!ctrl && !alt && vk == VK_F4.0)
    {
        unsafe {
            let _ = SetFocus(Some(edit));
        }
        send(edit, EM_SETSEL, 0, -1);
        return true;
    }
    // Hide window: Ctrl+W (browser close-tab muscle memory)
    if ctrl && !alt && !shift && vk == b'W' as u16 {
        hide(hwnd);
        return true;
    }
    // Toggle preview: Ctrl+P or Alt+P
    if (ctrl ^ alt) && !shift && vk == b'P' as u16 {
        toggle_preview();
        return true;
    }
    // Copy folder path(s): Ctrl+Shift+C
    if ctrl && shift && !alt && vk == b'C' as u16 {
        copy_folder_paths(&paths_of(&selected_rows(true)));
        return true;
    }
    // Copy file name(s): Ctrl+Shift+N
    if ctrl && shift && !alt && vk == b'N' as u16 {
        copy_names(&selected_rows(true));
        return true;
    }
    // Open terminal in selected folder: Ctrl+Shift+T
    if ctrl && shift && !alt && vk == b'T' as u16 {
        open_terminal_for_paths(&paths_of(&selected_rows(true)));
        return true;
    }
    // Quick-open result #1..#9: Ctrl+1..9 or Alt+1..9
    if (ctrl ^ alt) && !shift && (b'1' as u16..=b'9' as u16).contains(&vk) {
        open_row((vk - b'1' as u16) as usize);
        return true;
    }
    // Tab / Shift+Tab: smoothly cycle between search box and results list
    if !ctrl && !alt && vk == VK_TAB.0 {
        let focused = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        if focused == edit {
            focus_list(0);
        } else {
            unsafe {
                let _ = SetFocus(Some(edit));
            }
            send(edit, EM_SETSEL, 0, -1);
        }
        return true;
    }
    // Refresh search: F5
    if !ctrl && !alt && vk == VK_F5.0 {
        start_search(hwnd);
        return true;
    }
    // Shortcuts & filters help: F1
    if !ctrl && !alt && vk == VK_F1.0 {
        show_help(hwnd);
        return true;
    }
    // `/` in results list jumps back to the search box (like web search pages)
    if !ctrl && !alt && !shift && vk == 0xBF {
        let focused = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        if focused == list {
            unsafe {
                let _ = SetFocus(Some(edit));
            }
            send(edit, EM_SETSEL, 0, -1);
            return true;
        }
    }
    false
}

/// Moves focus from the search box into the list, selecting row `row`.
fn focus_list(row: usize) {
    let Some((list, n)) = with(|a| (a.list, a.rows.len())) else {
        return;
    };
    if n == 0 {
        return;
    }
    let row = row.min(n - 1);
    unsafe {
        let _ = SetFocus(Some(list));
    }
    let clear = LVITEMW {
        stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
        state: LIST_VIEW_ITEM_STATE_FLAGS(0),
        ..Default::default()
    };
    send(list, LVM_SETITEMSTATE, usize::MAX, &clear as *const _ as isize);
    let set = LVITEMW {
        stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
        state: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
        ..Default::default()
    };
    send(list, LVM_SETITEMSTATE, row, &set as *const _ as isize);
    send(list, LVM_ENSUREVISIBLE, row, 0);
}

unsafe extern "system" fn edit_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    unsafe {
        match msg {
            WM_KEYDOWN => {
                let vk = wp.0 as u16;
                let ctrl = key_down(VK_CONTROL);
                if vk == VK_DOWN.0 || vk == VK_NEXT.0 {
                    focus_list(0);
                    return LRESULT(0);
                }
                if vk == VK_RETURN.0 {
                    if key_down(VK_MENU) {
                        properties_of_selected();
                    } else {
                        open_selected(ctrl);
                    }
                    return LRESULT(0);
                }
                if vk == VK_ESCAPE.0 {
                    if let Some(hwnd) = with(|a| a.hwnd) {
                        handle_escape(hwnd);
                    }
                    return LRESULT(0);
                }
                if vk == VK_BACK.0 && ctrl {
                    delete_word_before_caret(h);
                    return LRESULT(0);
                }
            }
            // Swallow the characters those keys would type (no beep, no box character).
            WM_CHAR if matches!(wp.0, 0x0D | 0x1B | 0x7F) => return LRESULT(0),
            WM_SYSKEYDOWN if wp.0 as u16 == VK_RETURN.0 => {
                properties_of_selected();
                return LRESULT(0);
            }
            _ => {}
        }
        DefSubclassProc(h, msg, wp, lp)
    }
}

/// Ctrl+Backspace: delete the word before the caret, like a browser's address bar.
fn delete_word_before_caret(edit: HWND) {
    let text: Vec<u16> = search_text(edit).encode_utf16().collect();
    let mut start: u32 = 0;
    let mut end: u32 = 0;
    send(edit, EM_GETSEL, &mut start as *mut u32 as usize, &mut end as *mut u32 as isize);
    if start != end {
        send(edit, EM_REPLACESEL, 1, w!("").as_ptr() as isize);
        return;
    }
    let mut i = start as usize;
    while i > 0 && text[i - 1] == b' ' as u16 {
        i -= 1;
    }
    while i > 0 && text[i - 1] != b' ' as u16 {
        i -= 1;
    }
    send(edit, EM_SETSEL, i, start as isize);
    send(edit, EM_REPLACESEL, 1, w!("").as_ptr() as isize);
}

unsafe extern "system" fn list_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    unsafe {
        match msg {
            WM_KEYDOWN => {
                let vk = wp.0 as u16;
                let ctrl = key_down(VK_CONTROL);
                if vk == VK_RETURN.0 {
                    open_selected(ctrl);
                    return LRESULT(0);
                }
                if vk == VK_ESCAPE.0 {
                    if let Some(hwnd) = with(|a| a.hwnd) {
                        handle_escape(hwnd);
                    }
                    return LRESULT(0);
                }
                if ctrl && vk == b'C' as u16 {
                    copy_paths(&selected_rows(true));
                    return LRESULT(0);
                }
                if ctrl && vk == b'A' as u16 {
                    let all = LVITEMW { stateMask: LVIS_SELECTED, state: LVIS_SELECTED, ..Default::default() };
                    send(h, LVM_SETITEMSTATE, usize::MAX, &all as *const _ as isize);
                    return LRESULT(0);
                }
                if vk == VK_APPS.0 || (vk == VK_F10.0 && key_down(VK_SHIFT)) {
                    show_context_menu(None);
                    return LRESULT(0);
                }
                let focused = send(h, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize);
                if (vk == VK_UP.0 && focused <= 0) || (vk == VK_HOME.0 && ctrl) {
                    if let Some(edit) = with(|a| a.edit) {
                        let _ = SetFocus(Some(edit));
                    }
                    return LRESULT(0);
                }
            }
            WM_SYSKEYDOWN if wp.0 as u16 == VK_RETURN.0 => {
                properties_of_selected();
                return LRESULT(0);
            }
            WM_SYSKEYDOWN if wp.0 as u16 == VK_F10.0 && key_down(VK_SHIFT) => {
                show_context_menu(None);
                return LRESULT(0);
            }
            // Typing in the list goes to the search box.
            WM_CHAR if wp.0 >= 0x20 && wp.0 != 0x7F && !key_down(VK_CONTROL) => {
                if let Some(edit) = with(|a| a.edit) {
                    let _ = SetFocus(Some(edit));
                    let len = GetWindowTextLengthW(edit);
                    send(edit, EM_SETSEL, len as usize, len as isize);
                    send(edit, WM_CHAR, wp.0, lp.0);
                }
                return LRESULT(0);
            }
            WM_CHAR if wp.0 == 0x08 => {
                if let Some(edit) = with(|a| a.edit) {
                    let _ = SetFocus(Some(edit));
                    let len = GetWindowTextLengthW(edit);
                    send(edit, EM_SETSEL, len as usize, len as isize);
                    send(edit, WM_CHAR, wp.0, lp.0);
                }
                return LRESULT(0);
            }
            WM_CHAR if matches!(wp.0, 0x0D | 0x1B) => return LRESULT(0),
            _ => {}
        }
        DefSubclassProc(h, msg, wp, lp)
    }
}

// ---- Window procedures ------------------------------------------------------------------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR)
            && let Some(r) = shell::forward_menu_message(msg, wp.0, lp.0)
        {
            return LRESULT(r);
        }
        match msg {
            WM_SIZE => {
                layout(hwnd);
                return LRESULT(0);
            }
            WM_GETMINMAXINFO => {
                let dpi = with(|a| a.dpi).unwrap_or(96);
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize = POINT { x: px(dpi, 480), y: px(dpi, 300) };
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let new_dpi = hiword(wp.0).max(96);
                let old_fonts = with(|a| {
                    a.dpi = new_dpi;
                    let f = make_fonts(new_dpi);
                    let old = [a.font, a.big_font, a.bold_font, a.mono_font];
                    (a.font, a.big_font, a.bold_font, a.mono_font) = f;
                    old
                });
                // Select the new fonts into child controls BEFORE deleting the old ones.
                apply_fonts();
                if let Some(old_fonts) = old_fonts {
                    for o in old_fonts {
                        let _ = DeleteObject(o.into());
                    }
                }
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = loword(wp.0) as usize;
                let code = hiword(wp.0);
                if id == ID_EDIT && code == EN_CHANGE {
                    SetTimer(Some(hwnd), TIMER_SEARCH, TYPE_DELAY_MS, None);
                    return LRESULT(0);
                }
                match id {
                    CMD_SHOW => show(hwnd),
                    CMD_AUTOSTART => {
                        let _ = settings::set_autostart(!settings::autostart_enabled());
                    }
                    CMD_SETTINGS => {
                        // Make sure the file exists with the current values, then open it.
                        with(|a| a.settings.save());
                        if let Some(p) = settings::path() {
                            let w = wide(&p.display().to_string());
                            let _ = windows::Win32::UI::Shell::ShellExecuteW(
                                Some(hwnd),
                                w!("open"),
                                w!("notepad.exe"),
                                PCWSTR(w.as_ptr()),
                                PCWSTR::null(),
                                SW_SHOWNORMAL,
                            );
                        }
                    }
                    CMD_HELP => show_help(hwnd),
                    CMD_UPDATE => {
                        if let Some(v) = with(|a| a.available_update).flatten() {
                            prompt_and_install_update(hwnd, v);
                        } else {
                            start_update_check(hwnd, true);
                        }
                    }
                    CMD_EXIT => {
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_TIMER => {
                match wp.0 {
                    TIMER_SEARCH => {
                        let _ = KillTimer(Some(hwnd), wp.0);
                        start_search(hwnd);
                    }
                    TIMER_PREVIEW => {
                        let _ = KillTimer(Some(hwnd), wp.0);
                        request_preview();
                    }
                    TIMER_UPDATE_INIT => {
                        let _ = KillTimer(Some(hwnd), wp.0);
                        start_update_check(hwnd, false);
                    }
                    TIMER_UPDATE_DAILY => {
                        start_update_check(hwnd, false);
                    }
                    TIMER_TOAST => {
                        let _ = KillTimer(Some(hwnd), wp.0);
                        update_status();
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_NOTIFY => {
                let hdr = &*(lp.0 as *const NMHDR);
                if hdr.idFrom == ID_LIST {
                    match hdr.code {
                        LVN_GETDISPINFOW => {
                            get_disp_info(&mut *(lp.0 as *mut NMLVDISPINFOW));
                            return LRESULT(0);
                        }
                        LVN_ODCACHEHINT => {
                            let h = &*(lp.0 as *const NMLVCACHEHINT);
                            maybe_load_more(h.iTo.max(0) as usize);
                            return LRESULT(0);
                        }
                        LVN_ITEMCHANGED => {
                            queue_preview();
                            return LRESULT(0);
                        }
                        LVN_COLUMNCLICK => {
                            let n = &*(lp.0 as *const NMLISTVIEW);
                            column_click(n.iSubItem as usize);
                            return LRESULT(0);
                        }
                        LVN_BEGINDRAG | LVN_BEGINRDRAG => {
                            begin_drag();
                            return LRESULT(0);
                        }
                        NM_DBLCLK => {
                            open_selected(key_down(VK_CONTROL));
                            return LRESULT(0);
                        }
                        NM_RCLICK => {
                            let mut pt = POINT::default();
                            let _ = GetCursorPos(&mut pt);
                            show_context_menu(Some(pt));
                            return LRESULT(0);
                        }
                        NM_CUSTOMDRAW => return custom_draw(&mut *(lp.0 as *mut NMLVCUSTOMDRAW)),
                        _ => {}
                    }
                }
            }
            WM_APP_RESULTS => {
                take_results();
                return LRESULT(0);
            }
            WM_APP_PREVIEW => {
                take_preview();
                return LRESULT(0);
            }
            WM_APP_UPDATE => {
                take_update_event(hwnd);
                return LRESULT(0);
            }
            WM_APP_SHOW => {
                show(hwnd);
                return LRESULT(0);
            }
            WM_APP_QUIT => {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            WM_APP_TRAY => {
                match loword(lp.0 as usize) {
                    WM_LBUTTONUP => {
                        if IsWindowVisible(hwnd).as_bool() && GetForegroundWindow() == hwnd {
                            hide(hwnd);
                        } else {
                            show(hwnd);
                        }
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => tray_menu(hwnd),
                    x if x == NIN_BALLOONUSERCLICK => {
                        if let Some(v) = with(|a| a.available_update).flatten() {
                            prompt_and_install_update(hwnd, v);
                        }
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_HOTKEY => {
                if IsWindowVisible(hwnd).as_bool() && GetForegroundWindow() == hwnd {
                    hide(hwnd);
                } else {
                    show(hwnd);
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                // The close button hides to the tray; Exit is in the tray menu.
                hide(hwnd);
                return LRESULT(0);
            }
            WM_QUERYENDSESSION => {
                remember_rect(hwnd);
                return LRESULT(1);
            }
            WM_DESTROY => {
                remember_rect(hwnd);
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
                let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
                with(|a| {
                    if !a.tray_icon.0.is_null() {
                        let _ = DestroyIcon(a.tray_icon);
                        a.tray_icon = HICON::default();
                    }
                    if let Some(bmp) = a.shown_preview.take().and_then(|p| p.bitmap) {
                        let _ = DeleteObject(bmp.into());
                    }
                });
                PostQuitMessage(0);
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                // Delete fonts after child controls have been destroyed.
                with(|a| {
                    for f in [&mut a.font, &mut a.big_font, &mut a.bold_font, &mut a.mono_font] {
                        if !f.0.is_null() {
                            let _ = DeleteObject((*f).into());
                            *f = HFONT::default();
                        }
                    }
                });
            }
            _ => {
                if with(|a| a.taskbar_created).is_some_and(|m| m != 0 && m == msg) {
                    add_tray_icon(hwnd); // Explorer restarted
                    return LRESULT(0);
                }
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

unsafe extern "system" fn preview_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                FillRect(hdc, &ps.rcPaint, GetSysColorBrush(COLOR_WINDOW));
                paint_preview(hwnd, hdc);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_SIZE => {
                let (w, h) = (loword(lp.0 as usize) as i32, hiword(lp.0 as usize) as i32);
                if let Some((dpi, has_text)) = with(|a| (a.dpi, a.shown_preview.as_ref().is_some_and(|p| p.text.is_some()))) {
                    layout_preview(w, h, dpi, has_text);
                }
                let _ = InvalidateRect(Some(hwnd), None, true);
                return LRESULT(0);
            }
            // The read-only text box: white like a normal one, not dialog gray.
            WM_CTLCOLORSTATIC => {
                let hdc = HDC(wp.0 as *mut c_void);
                SetBkColor(hdc, COLORREF(GetSysColor(COLOR_WINDOW)));
                SetTextColor(hdc, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
                return LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_never_overflow() {
        for avail in [0, 50, 300, 564, 900, 2000] {
            let w = column_widths(avail, 135, 195);
            assert!(w.iter().sum::<i32>() <= avail, "{avail}: {w:?}");
            assert!(w.iter().all(|&x| x >= 0));
        }
        assert_eq!(column_widths(1000, 90, 130)[2..], [90, 130]);
    }
}
