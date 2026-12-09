//! The window: Matte-Black Hybrid UI (matching `mouse-settings`), owner-drawn two-line virtual
//! results list with match highlighting, segmented filter pills, preview pane with quick actions,
//! inline update banner, tray icon, and global hotkey.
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
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BITMAP, BLENDFUNCTION, BeginPaint, BitBlt, ClientToScreen, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateFontIndirectW, CreatePen, CreateSolidBrush, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_PATH_ELLIPSIS, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FW_BOLD,
    FW_SEMIBOLD, GetMonitorInfoW, GetObjectW, HALFTONE, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, LOGFONTW, LineTo,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow, MoveToEx, PAINTSTRUCT, PS_SOLID, SRCCOPY, SelectObject,
    SetBkColor, SetBkMode, SetStretchBltMode, SetTextColor, StretchBlt, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, UnregisterHotKey,
    VK_APPS, VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F1, VK_F4, VK_F5, VK_F10, VK_HOME, VK_MENU, VK_NEXT, VK_RETURN, VK_SHIFT, VK_TAB,
    VK_UP,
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
use crate::theme;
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

/// Wait this long after the last keystroke before searching (a query takes a few ms).
const TYPE_DELAY_MS: u32 = 15;
/// Wait this long after the selection moves before building a preview (arrow-key scrolling).
const PREVIEW_DELAY_MS: u32 = 60;

#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdateState {
    Idle,
    Checking,
    Downloading(Version),
}

enum UpdateEvent {
    Checked { manual: bool, result: Result<Option<Version>, String> },
    Downloaded { result: Result<PathBuf, String> },
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Files,
    Folders,
    Code,
    Images,
}

impl Filter {
    const ALL: [Filter; 5] = [Filter::All, Filter::Files, Filter::Folders, Filter::Code, Filter::Images];

    fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Files => "Files",
            Filter::Folders => "Folders",
            Filter::Code => "Code",
            Filter::Images => "Images",
        }
    }

    fn query_clause(self) -> &'static str {
        match self {
            Filter::All => "",
            Filter::Files => "file:",
            Filter::Folders => "folder:",
            Filter::Code => "ext:rs;ts;tsx;js;jsx;py;c;cpp;h;hpp;cs;go;java;json;toml;yaml;yml;md;html;css;ps1;sh;iss",
            Filter::Images => "ext:png;jpg;jpeg;gif;webp;bmp;ico;svg",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Clear,
    Preview,
    Help,
    Filter(usize),
    Sort,
    ColName,
    ColSize,
    ColModified,
    BannerInstall,
    BannerLater,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewHit {
    Open,
    Reveal,
    CopyPath,
    Terminal,
}

#[derive(Default, Clone, Copy)]
struct ChromeRects {
    banner: RECT,
    banner_install: RECT,
    banner_later: RECT,
    header: RECT,
    search_well: RECT,
    clear_btn: RECT,
    preview_btn: RECT,
    help_btn: RECT,
    filter_track: RECT,
    filter_btns: [RECT; 5],
    sort_btn: RECT,
    col_header: RECT,
    col_name: RECT,
    col_size: RECT,
    col_modified: RECT,
    help_drawer: RECT,
    footer: RECT,
}

#[derive(Default, Clone, Copy)]
struct PreviewButtons {
    open: RECT,
    reveal: RECT,
    copy_path: RECT,
    terminal: RECT,
}

struct App {
    hwnd: HWND,
    edit: HWND,
    list: HWND,
    preview: HWND,
    preview_text: HWND,
    dpi: u32,
    font: HFONT,
    semi_font: HFONT,
    big_font: HFONT,
    bold_font: HFONT,
    small_font: HFONT,
    small_bold_font: HFONT,
    mono_font: HFONT,
    brush_canvas: HBRUSH,
    brush_chrome: HBRUSH,
    brush_panel: HBRUSH,
    brush_card: HBRUSH,
    sys_images: HIMAGELIST,
    tray_icon: HICON,
    worker: Worker,
    previewer: PreviewWorker,
    settings: Settings,
    settings_mtime: Option<std::time::SystemTime>,
    /// Hotkey actually registered, for the tray tooltip ("" if none worked).
    hotkey: String,
    taskbar_created: u32,

    filter: Filter,
    show_help: bool,
    banner_dismissed: bool,
    edit_focused: bool,
    toast: Option<String>,
    chrome: ChromeRects,
    hover_hit: Option<Hit>,
    hovered_row: Option<usize>,
    preview_btns: PreviewButtons,
    preview_hover: Option<PreviewHit>,

    generation: u64,
    loaded_generation: u64,
    req: QueryRequest,
    match_terms: Vec<String>,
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

    update_state: UpdateState,
    available_update: Option<Version>,
    update_event: Arc<Mutex<Option<UpdateEvent>>>,
    /// Typed text not searched yet (the short typing delay is still running).
    search_due: bool,
    /// Enter was pressed before this search's results came in: open the top result (or show
    /// it in its folder) as soon as they do, instead of a row from the previous search.
    open_pending: Option<bool>,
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

fn pt_from_lp(lp: LPARAM) -> POINT {
    POINT { x: (lp.0 as i32 & 0xFFFF) as i16 as i32, y: ((lp.0 as i32 >> 16) & 0xFFFF) as i16 as i32 }
}

fn pt_in_rect(rc: &RECT, pt: POINT) -> bool {
    pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom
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
            dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let inst: HINSTANCE = GetModuleHandleW(None).map(|m| HINSTANCE(m.0)).unwrap_or_default();
        let icon = app_icon(32);
        let bg_chrome = CreateSolidBrush(theme::BG_CHROME);
        let bg_panel = CreateSolidBrush(theme::BG_PANEL);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hIcon: icon,
            hIconSm: app_icon(16),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: bg_chrome,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let pc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(preview_proc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: bg_panel,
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
            1020,
            640,
            None,
            None,
            Some(inst),
            None,
        ) else {
            return;
        };
        theme::apply_dark_titlebar(hwnd);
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

struct Fonts {
    regular: HFONT,
    semi: HFONT,
    big: HFONT,
    bold: HFONT,
    small: HFONT,
    small_bold: HFONT,
    mono: HFONT,
}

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
        let edit = child(WINDOW_EX_STYLE(0), w!("EDIT"), WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_TABSTOP, ID_EDIT, hwnd);
        let cue = wide("Search files, folders, ext:pdf, dm:today…");
        send(edit, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);

        let list = child(
            WINDOW_EX_STYLE(0),
            WC_LISTVIEWW,
            WINDOW_STYLE(LVS_REPORT | LVS_OWNERDATA | LVS_OWNERDRAWFIXED | LVS_SHOWSELALWAYS | LVS_NOCOLUMNHEADER | LVS_SHAREIMAGELISTS)
                | WS_TABSTOP,
            ID_LIST,
            hwnd,
        );
        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        send(list, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex as isize);
        let _ = SetWindowTheme(list, w!("DarkMode_Explorer"), PCWSTR::null());
        send(list, LVM_SETBKCOLOR, 0, theme::BG_CARD.0 as isize);
        send(list, LVM_SETTEXTBKCOLOR, 0, theme::BG_CARD.0 as isize);
        send(list, LVM_SETTEXTCOLOR, 0, theme::TEXT_PRIMARY.0 as isize);

        let mut info = SHFILEINFOW::default();
        let images = SHGetFileInfoW(
            w!("C:\\"),
            FILE_ATTRIBUTE_DIRECTORY,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        );
        let sys_images = HIMAGELIST(images as isize);
        send(list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, images as isize);

        // One full-width column; `WM_DRAWITEM` paints two-line Name/Path + Size + Modified.
        let col_name = wide("Name");
        let col = LVCOLUMNW {
            mask: LVCF_TEXT | LVCF_WIDTH,
            cx: 600,
            pszText: windows::core::PWSTR(col_name.as_ptr() as *mut u16),
            ..Default::default()
        };
        send(list, LVM_INSERTCOLUMNW, 0, &col as *const _ as isize);

        let preview = child(WINDOW_EX_STYLE(0), PREVIEW_CLASS, WS_CLIPCHILDREN, 0, hwnd);
        let preview_text = child(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL) as u32) | WS_VSCROLL | WS_HSCROLL,
            ID_PREVIEW_TEXT,
            preview,
        );
        let _ = SetWindowTheme(preview_text, w!("DarkMode_Explorer"), PCWSTR::null());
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
        let settings_mtime = Settings::mtime();
        let dpi = GetDpiForWindow(hwnd).max(96);
        let fonts = make_fonts(dpi);
        let app = App {
            hwnd,
            edit,
            list,
            preview,
            preview_text,
            dpi,
            font: fonts.regular,
            semi_font: fonts.semi,
            big_font: fonts.big,
            bold_font: fonts.bold,
            small_font: fonts.small,
            small_bold_font: fonts.small_bold,
            mono_font: fonts.mono,
            brush_canvas: CreateSolidBrush(theme::BG_CANVAS),
            brush_chrome: CreateSolidBrush(theme::BG_CHROME),
            brush_panel: CreateSolidBrush(theme::BG_PANEL),
            brush_card: CreateSolidBrush(theme::BG_CARD),
            sys_images,
            tray_icon: app_icon(16),
            worker: Worker::start(wake(WM_APP_RESULTS)),
            previewer: PreviewWorker::start(wake(WM_APP_PREVIEW)),
            settings,
            settings_mtime,
            hotkey: String::new(),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            filter: Filter::All,
            show_help: false,
            banner_dismissed: false,
            edit_focused: false,
            toast: None,
            chrome: ChromeRects::default(),
            hover_hit: None,
            hovered_row: None,
            preview_btns: PreviewButtons::default(),
            preview_hover: None,
            generation: 0,
            loaded_generation: 0,
            req: QueryRequest::default(),
            match_terms: Vec::new(),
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
            update_state: UpdateState::Idle,
            available_update: None,
            update_event: Arc::new(Mutex::new(None)),
            search_due: false,
            open_pending: None,
        };
        APP.with(|c| *c.borrow_mut() = Some(app));
        apply_fonts();
    }
}

fn make_fonts(dpi: u32) -> Fonts {
    let mut ncm = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
    unsafe {
        let _ = SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, ncm.cbSize, Some(&mut ncm as *mut _ as *mut c_void), 0, dpi);
        let mut base = ncm.lfMessageFont;
        base.lfHeight = -px(dpi, 14);
        let regular = CreateFontIndirectW(&base);

        let mut semi: LOGFONTW = base;
        semi.lfWeight = FW_SEMIBOLD.0 as i32;
        let semi_font = CreateFontIndirectW(&semi);

        let mut big: LOGFONTW = base;
        big.lfHeight = -px(dpi, 15);
        let big_font = CreateFontIndirectW(&big);

        let mut bold: LOGFONTW = base;
        bold.lfWeight = FW_BOLD.0 as i32;
        let bold_font = CreateFontIndirectW(&bold);

        let mut small: LOGFONTW = base;
        small.lfHeight = -px(dpi, 12);
        let small_font = CreateFontIndirectW(&small);

        let mut small_bold: LOGFONTW = small;
        small_bold.lfWeight = FW_SEMIBOLD.0 as i32;
        let small_bold_font = CreateFontIndirectW(&small_bold);

        let mut mono: LOGFONTW = base;
        mono.lfHeight = -px(dpi, 12);
        let face = wide("Consolas");
        mono.lfFaceName = [0; 32];
        mono.lfFaceName[..face.len()].copy_from_slice(&face);
        let mono_font = CreateFontIndirectW(&mono);

        Fonts { regular, semi: semi_font, big: big_font, bold: bold_font, small: small_font, small_bold: small_bold_font, mono: mono_font }
    }
}

fn apply_fonts() {
    let Some((edit, list, text, font, big, mono)) = with(|a| (a.edit, a.list, a.preview_text, a.font, a.big_font, a.mono_font)) else {
        return;
    };
    send(edit, WM_SETFONT, big.0 as usize, 1);
    send(list, WM_SETFONT, font.0 as usize, 1);
    send(text, WM_SETFONT, mono.0 as usize, 1);
}

fn px(dpi: u32, v: i32) -> i32 {
    v * dpi as i32 / 96
}

/// Computes layout for the Matte-Black Hybrid UI and moves child controls.
fn layout(hwnd: HWND) {
    let Some((edit, list, preview, show_preview, dpi, has_text, has_banner, show_help)) = with(|a| {
        (
            a.edit,
            a.list,
            a.preview,
            a.settings.preview,
            a.dpi,
            a.shown_preview.as_ref().is_some_and(|p| p.text.is_some()),
            a.available_update.is_some() && !a.banner_dismissed,
            a.show_help,
        )
    }) else {
        return;
    };
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let w = rc.right;
        let h = rc.bottom;
        let pad = px(dpi, 12);

        let mut cr = ChromeRects::default();
        let mut y = 0;

        // Optional inline update banner
        if has_banner {
            let bh = px(dpi, 34);
            cr.banner = RECT { left: 0, top: y, right: w, bottom: y + bh };
            let btn_h = px(dpi, 24);
            let btn_y = y + (bh - btn_h) / 2;
            let later_w = px(dpi, 54);
            let inst_w = px(dpi, 102);
            cr.banner_later = RECT { left: w - pad - later_w, top: btn_y, right: w - pad, bottom: btn_y + btn_h };
            cr.banner_install = RECT {
                left: cr.banner_later.left - px(dpi, 8) - inst_w,
                top: btn_y,
                right: cr.banner_later.left - px(dpi, 8),
                bottom: btn_y + btn_h,
            };
            y += bh;
        }

        // Header: search row + segmented filter pill row
        let search_h = px(dpi, 38);
        let row2_h = px(dpi, 32);
        let gap = px(dpi, 9);
        let header_h = pad + search_h + gap + row2_h + pad;
        cr.header = RECT { left: 0, top: y, right: w, bottom: y + header_h };

        let help_w = px(dpi, 34);
        let prev_btn_w = px(dpi, 76);
        let r1_top = y + pad;
        cr.help_btn = RECT { left: w - pad - help_w, top: r1_top, right: w - pad, bottom: r1_top + search_h };
        cr.preview_btn = RECT {
            left: cr.help_btn.left - px(dpi, 8) - prev_btn_w,
            top: r1_top,
            right: cr.help_btn.left - px(dpi, 8),
            bottom: r1_top + search_h,
        };
        cr.search_well = RECT { left: pad, top: r1_top, right: cr.preview_btn.left - px(dpi, 8), bottom: r1_top + search_h };

        let clear_sz = px(dpi, 22);
        let clear_x = cr.search_well.right - px(dpi, 8) - clear_sz;
        let clear_y = cr.search_well.top + (search_h - clear_sz) / 2;
        cr.clear_btn = RECT { left: clear_x, top: clear_y, right: clear_x + clear_sz, bottom: clear_y + clear_sz };

        // Position borderless EDIT inside the recessed search well
        let edit_left = cr.search_well.left + px(dpi, 34);
        let edit_right = (cr.clear_btn.left - px(dpi, 6)).max(edit_left + 10);
        let edit_h = px(dpi, 20);
        let edit_top = cr.search_well.top + (search_h - edit_h) / 2;
        let _ = MoveWindow(edit, edit_left, edit_top, edit_right - edit_left, edit_h, true);

        // Row 2: Segmented filter pill track + Sort button
        let r2_top = r1_top + search_h + gap;
        let track_pad = px(dpi, 3);
        let pill_h = row2_h - 2 * track_pad;
        let widths = [px(dpi, 44), px(dpi, 54), px(dpi, 68), px(dpi, 56), px(dpi, 66)];
        let mut fx = pad + track_pad;
        for (i, &pw) in widths.iter().enumerate() {
            cr.filter_btns[i] = RECT { left: fx, top: r2_top + track_pad, right: fx + pw, bottom: r2_top + track_pad + pill_h };
            fx += pw + px(dpi, 2);
        }
        cr.filter_track = RECT { left: pad, top: r2_top, right: fx - px(dpi, 2) + track_pad, bottom: r2_top + row2_h };

        let sort_w = px(dpi, 126);
        cr.sort_btn =
            RECT { left: (w - pad - sort_w).max(cr.filter_track.right + px(dpi, 8)), top: r2_top, right: w - pad, bottom: r2_top + row2_h };

        y += header_h;

        // Footer + optional inline F1 Shortcuts drawer at bottom
        let footer_h = px(dpi, 28);
        cr.footer = RECT { left: 0, top: (h - footer_h).max(y), right: w, bottom: h };
        let drawer_h = if show_help { px(dpi, 82) } else { 0 };
        if show_help {
            cr.help_drawer = RECT { left: 0, top: (cr.footer.top - drawer_h).max(y), right: w, bottom: cr.footer.top };
        }
        let body_bottom = if show_help { cr.help_drawer.top } else { cr.footer.top };
        let body_h = (body_bottom - y).max(0);

        let preview_w = if show_preview && w > px(dpi, 720) { (w * 34 / 100).clamp(px(dpi, 260), px(dpi, 420)) } else { 0 };
        let list_w = (w - preview_w).max(0);

        // Custom matte column header strip above ListView
        let col_h = px(dpi, 26);
        cr.col_header = RECT { left: 0, top: y, right: list_w, bottom: (y + col_h).min(body_bottom) };
        let mod_w = px(dpi, 108);
        let size_w = px(dpi, 76);
        let right_edge = (list_w - px(dpi, 18)).max(0);
        cr.col_modified = RECT { left: (right_edge - mod_w).max(0), top: y, right: right_edge, bottom: cr.col_header.bottom };
        cr.col_size =
            RECT { left: (cr.col_modified.left - size_w).max(0), top: y, right: cr.col_modified.left, bottom: cr.col_header.bottom };
        cr.col_name = RECT { left: px(dpi, 14), top: y, right: cr.col_size.left, bottom: cr.col_header.bottom };

        let list_top = cr.col_header.bottom;
        let list_h = (body_bottom - list_top).max(0);
        let _ = MoveWindow(list, 0, list_top, list_w, list_h, true);

        // Keep single column width synced with list client width (minus scrollbar)
        let mut lrc = RECT::default();
        let _ = GetClientRect(list, &mut lrc);
        send(list, LVM_SETCOLUMNWIDTH, 0, lrc.right.max(100) as isize);

        if preview_w > 0 {
            let _ = MoveWindow(preview, list_w, y, preview_w, body_h, true);
            let _ = ShowWindow(preview, SW_SHOWNA);
        } else {
            let _ = ShowWindow(preview, SW_HIDE);
        }

        with(|a| a.chrome = cr);
        layout_preview(preview_w, body_h, dpi, has_text);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Where the thumbnail, details, action buttons, metadata card, and text box go in the preview pane.
struct PreviewLayout {
    thumb: RECT,
    title: RECT,
    folder: RECT,
    btns: PreviewButtons,
    meta_card: RECT,
    text_well: RECT,
    text_edit: RECT,
}

fn preview_layout(w: i32, h: i32, dpi: u32, has_thumb: bool, has_text: bool) -> PreviewLayout {
    let pad = px(dpi, 14);
    let inner_w = (w - 2 * pad).max(0);
    let mut y = pad;

    let thumb = if has_thumb {
        let th = if has_text { px(dpi, 64) } else { (h * 34 / 100).clamp(px(dpi, 90), px(dpi, 200)) };
        let r = RECT { left: pad, top: y, right: w - pad, bottom: y + th };
        y += th + px(dpi, 12);
        r
    } else {
        RECT::default()
    };

    let title = RECT { left: pad, top: y, right: w - pad, bottom: y + px(dpi, 20) };
    y = title.bottom + px(dpi, 2);
    let folder = RECT { left: pad, top: y, right: w - pad, bottom: y + px(dpi, 18) };
    y = folder.bottom + px(dpi, 12);

    // 2x2 quick-action buttons
    let gap = px(dpi, 6);
    let bw = ((inner_w - gap) / 2).max(40);
    let bh = px(dpi, 28);
    let open = RECT { left: pad, top: y, right: pad + bw, bottom: y + bh };
    let reveal = RECT { left: open.right + gap, top: y, right: w - pad, bottom: y + bh };
    y += bh + gap;
    let copy_path = RECT { left: pad, top: y, right: pad + bw, bottom: y + bh };
    let terminal = RECT { left: copy_path.right + gap, top: y, right: w - pad, bottom: y + bh };
    y += bh + px(dpi, 12);

    // Metadata card
    let meta_h = px(dpi, 94);
    let meta_card = RECT { left: pad, top: y, right: w - pad, bottom: (y + meta_h).min(h - pad).max(y) };
    y = meta_card.bottom + px(dpi, 12);

    // Recessed text preview well
    let text_well = RECT { left: pad, top: y, right: w - pad, bottom: (h - pad).max(y) };
    let tpad = px(dpi, 8);
    let text_edit = RECT {
        left: text_well.left + tpad,
        top: text_well.top + tpad,
        right: (text_well.right - tpad).max(text_well.left + tpad),
        bottom: (text_well.bottom - tpad).max(text_well.top + tpad),
    };

    PreviewLayout { thumb, title, folder, btns: PreviewButtons { open, reveal, copy_path, terminal }, meta_card, text_well, text_edit }
}

fn layout_preview(w: i32, h: i32, dpi: u32, has_text: bool) {
    let Some((text, has_thumb)) = with(|a| (a.preview_text, a.shown_preview.as_ref().is_some_and(|p| p.bitmap.is_some()))) else {
        return;
    };
    let l = preview_layout(w, h, dpi, has_thumb, has_text);
    with(|a| a.preview_btns = l.btns);
    unsafe {
        let ew = (l.text_edit.right - l.text_edit.left).max(0);
        let eh = (l.text_edit.bottom - l.text_edit.top).max(0);
        let _ = MoveWindow(text, l.text_edit.left, l.text_edit.top, ew, eh, true);
        let _ = ShowWindow(text, if has_text && w > 0 && eh > 16 { SW_SHOWNA } else { SW_HIDE });
    }
}

/// The saved position (clamped onto a visible monitor), or centered on the screen with the
/// mouse at 1020×640 (scaled).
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
                    let w = rw.min(wa.right - wa.left).max(px(dpi, 540));
                    let h = rh.min(wa.bottom - wa.top).max(px(dpi, 360));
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
                let (w, h) = (px(dpi, 1020).min(wa.right - wa.left), px(dpi, 640).min(wa.bottom - wa.top));
                (wa.left + (wa.right - wa.left - w) / 2, wa.top + (wa.bottom - wa.top - h) / 3, w, h)
            }
        };
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn show(hwnd: HWND) {
    sync_settings_from_disk(hwnd);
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
    sync_settings_from_disk(hwnd);
    unsafe {
        if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return;
        }
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if GetWindowPlacement(hwnd, &mut wp).is_ok() {
            let r = wp.rcNormalPosition;
            with(|a| {
                a.settings.rect = Some((r.left, r.top, r.right - r.left, r.bottom - r.top));
                a.settings_mtime = a.settings.save();
            });
        }
    }
}

/// If `window.ini` was edited externally (e.g. via "Edit settings…"), reload it, re-register
/// the global hotkey if needed, and update the preview layout so later saves don't clobber edits.
fn sync_settings_from_disk(hwnd: HWND) {
    let mtime = Settings::mtime();
    let changed = with(|a| {
        if mtime.is_none() || mtime == a.settings_mtime {
            return None;
        }
        let fresh = Settings::load();
        let hotkey_changed = !fresh.hotkey.eq_ignore_ascii_case(&a.settings.hotkey);
        let preview_changed = fresh.preview != a.settings.preview;
        a.settings.hotkey = fresh.hotkey;
        a.settings.preview = fresh.preview;
        a.settings_mtime = mtime;
        Some((hotkey_changed, preview_changed))
    })
    .flatten();
    let Some((hotkey_changed, preview_changed)) = changed else {
        return;
    };
    if hotkey_changed {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
        }
        register_hotkey(hwnd);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &tray_data(hwnd));
        }
    }
    if preview_changed {
        layout(hwnd);
        request_preview();
    }
}

// ---- Painting main window chrome (header, filters, col header, help drawer, footer) -----

unsafe fn draw_label(hdc: HDC, text: &str, rc: RECT, font: HFONT, color: COLORREF, flags: DRAW_TEXT_FORMAT) {
    unsafe {
        if text.is_empty() || rc.right <= rc.left || rc.bottom <= rc.top {
            return;
        }
        let prev = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        let mut w: Vec<u16> = text.encode_utf16().collect();
        let mut r = rc;
        DrawTextW(hdc, &mut w, &mut r, flags | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(hdc, prev);
    }
}

unsafe fn draw_search_icon(hdc: HDC, cx: i32, cy: i32, dpi: u32, color: COLORREF) {
    unsafe {
        let r = px(dpi, 5);
        let pen = CreatePen(PS_SOLID, px(dpi, 2).max(1), color);
        let brush = CreateSolidBrush(theme::BG_CANVAS);
        let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
        let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
        let _ = Ellipse(hdc, cx - r, cy - r, cx + r, cy + r);
        let handle = px(dpi, 4);
        let _ = MoveToEx(hdc, cx + r - 1, cy + r - 1, None);
        let _ = LineTo(hdc, cx + r + handle, cy + r + handle);
        SelectObject(hdc, old_p);
        SelectObject(hdc, old_b);
        let _ = DeleteObject(pen.into());
        let _ = DeleteObject(brush.into());
    }
}

unsafe fn paint_chrome(hwnd: HWND, hdc: HDC) {
    let snap = with(|a| {
        let has_text = !search_text(a.edit).is_empty();
        let status = build_status_text(a);
        (
            a.dpi,
            a.chrome,
            a.filter,
            a.sort,
            a.settings.preview,
            a.show_help,
            a.edit_focused,
            a.hover_hit,
            a.available_update.filter(|_| !a.banner_dismissed),
            a.hotkey.clone(),
            has_text,
            status,
            a.font,
            a.semi_font,
            a.small_font,
            a.small_bold_font,
            a.mono_font,
        )
    });
    let Some((
        dpi,
        cr,
        filter,
        sort,
        preview_on,
        show_help,
        edit_focused,
        hover,
        banner_ver,
        hotkey,
        has_text,
        status_text,
        font,
        semi_font,
        small_font,
        small_bold_font,
        mono_font,
    )) = snap
    else {
        return;
    };

    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let (cw, ch) = (client.right, client.bottom);
        if cw <= 0 || ch <= 0 {
            return;
        }
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, cw, ch);
        let old_bmp = SelectObject(mem, bmp.into());

        // Base chrome fill
        theme::fill_rect_color(mem, &client, theme::BG_CHROME);

        // 1. Inline update banner
        if let Some(v) = banner_ver {
            theme::fill_rect_color(mem, &cr.banner, theme::BANNER_BG);
            let div = RECT { left: 0, top: cr.banner.bottom - 1, right: cw, bottom: cr.banner.bottom };
            theme::fill_rect_color(mem, &div, theme::BANNER_DIV);
            let msg_rc =
                RECT { left: px(dpi, 14), top: cr.banner.top, right: cr.banner_install.left - px(dpi, 8), bottom: cr.banner.bottom };
            draw_label(
                mem,
                &format!("Quick Search v{v} is ready to install."),
                msg_rc,
                small_bold_font,
                theme::TEXT_PRIMARY,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            let inst_bg = if hover == Some(Hit::BannerInstall) { theme::ACCENT_HOVER } else { theme::ACCENT };
            theme::fill_round_rect(mem, &cr.banner_install, px(dpi, 7), inst_bg, None);
            draw_label(mem, "Install update", cr.banner_install, small_bold_font, theme::ACCENT_FG, DT_CENTER | DT_VCENTER);
            let later_bg = if hover == Some(Hit::BannerLater) { theme::BG_ACTIVE } else { theme::BG_ELEV };
            theme::fill_round_rect(mem, &cr.banner_later, px(dpi, 7), later_bg, None);
            draw_label(mem, "Later", cr.banner_later, small_font, theme::TEXT_PRIMARY, DT_CENTER | DT_VCENTER);
        }

        // 2. Search well (recessed #131417)
        let border = if edit_focused { theme::ACCENT } else { theme::INPUT_BORDER };
        theme::fill_round_rect(mem, &cr.search_well, px(dpi, 9), theme::BG_CANVAS, Some(border));
        draw_search_icon(mem, cr.search_well.left + px(dpi, 17), (cr.search_well.top + cr.search_well.bottom) / 2 - 1, dpi, theme::ACCENT);

        if has_text {
            let cbg = if hover == Some(Hit::Clear) { theme::BG_ACTIVE } else { theme::BG_ELEV };
            theme::fill_round_rect(mem, &cr.clear_btn, px(dpi, 6), cbg, None);
            draw_label(mem, "✕", cr.clear_btn, small_font, theme::TEXT_PRIMARY, DT_CENTER | DT_VCENTER);
        }

        // Preview & Help buttons
        let (pbg, pfg) = if preview_on {
            (if hover == Some(Hit::Preview) { theme::ACCENT_HOVER } else { theme::ACCENT }, theme::ACCENT_FG)
        } else {
            (if hover == Some(Hit::Preview) { theme::BG_ACTIVE } else { theme::BG_ELEV }, theme::TEXT_PRIMARY)
        };
        theme::fill_round_rect(mem, &cr.preview_btn, px(dpi, 8), pbg, None);
        draw_label(mem, "Preview", cr.preview_btn, small_bold_font, pfg, DT_CENTER | DT_VCENTER);

        let (hbg, hfg) = if show_help {
            (if hover == Some(Hit::Help) { theme::ACCENT_HOVER } else { theme::ACCENT }, theme::ACCENT_FG)
        } else {
            (if hover == Some(Hit::Help) { theme::BG_ACTIVE } else { theme::BG_ELEV }, theme::TEXT_PRIMARY)
        };
        theme::fill_round_rect(mem, &cr.help_btn, px(dpi, 8), hbg, None);
        draw_label(mem, "?", cr.help_btn, semi_font, hfg, DT_CENTER | DT_VCENTER);

        // 3. Segmented pill filter track (#131417 recessed)
        theme::fill_round_rect(mem, &cr.filter_track, px(dpi, 9), theme::BG_CANVAS, None);
        for (i, f) in Filter::ALL.iter().enumerate() {
            let r = cr.filter_btns[i];
            let active = *f == filter;
            if active {
                theme::fill_round_rect(mem, &r, px(dpi, 7), theme::ACCENT, None);
                draw_label(mem, f.label(), r, small_bold_font, theme::ACCENT_FG, DT_CENTER | DT_VCENTER);
            } else {
                if hover == Some(Hit::Filter(i)) {
                    theme::fill_round_rect(mem, &r, px(dpi, 7), theme::BG_ELEV, None);
                }
                draw_label(
                    mem,
                    f.label(),
                    r,
                    small_font,
                    if hover == Some(Hit::Filter(i)) { theme::TEXT_PRIMARY } else { theme::TEXT_SECONDARY },
                    DT_CENTER | DT_VCENTER,
                );
            }
        }

        // Sort button
        let sbg = if hover == Some(Hit::Sort) { theme::BG_ACTIVE } else { theme::BG_ELEV };
        theme::fill_round_rect(mem, &cr.sort_btn, px(dpi, 8), sbg, None);
        let sort_label = match sort {
            Sort::Relevance => "Sort: Relevance",
            Sort::NameAsc => "Sort: Name ▲",
            Sort::NameDesc => "Sort: Name ▼",
            Sort::SizeDesc => "Sort: Size ▼",
            Sort::SizeAsc => "Sort: Size ▲",
            Sort::ModifiedDesc => "Sort: Modified ▼",
            Sort::ModifiedAsc => "Sort: Modified ▲",
            _ => "Sort: Path",
        };
        draw_label(mem, sort_label, cr.sort_btn, small_font, theme::TEXT_PRIMARY, DT_CENTER | DT_VCENTER);

        // Header bottom divider
        let hdiv = RECT { left: 0, top: cr.header.bottom - 1, right: cw, bottom: cr.header.bottom };
        theme::fill_rect_color(mem, &hdiv, theme::DIVIDER);

        // 4. Custom matte column header strip
        theme::fill_rect_color(mem, &cr.col_header, theme::BG_CHROME);
        let cdiv = RECT { left: 0, top: cr.col_header.bottom - 1, right: cr.col_header.right, bottom: cr.col_header.bottom };
        theme::fill_rect_color(mem, &cdiv, theme::DIVIDER);
        let name_h = match sort {
            Sort::NameAsc => "NAME & PATH ▲",
            Sort::NameDesc => "NAME & PATH ▼",
            _ => "NAME & PATH",
        };
        let size_h = match sort {
            Sort::SizeDesc => "SIZE ▼",
            Sort::SizeAsc => "SIZE ▲",
            _ => "SIZE",
        };
        let mod_h = match sort {
            Sort::ModifiedDesc => "MODIFIED ▼",
            Sort::ModifiedAsc => "MODIFIED ▲",
            _ => "MODIFIED",
        };
        draw_label(
            mem,
            name_h,
            cr.col_name,
            small_bold_font,
            if hover == Some(Hit::ColName) { theme::TEXT_PRIMARY } else { theme::TEXT_MUTED },
            DT_LEFT | DT_VCENTER,
        );
        draw_label(
            mem,
            size_h,
            cr.col_size,
            small_bold_font,
            if hover == Some(Hit::ColSize) { theme::TEXT_PRIMARY } else { theme::TEXT_MUTED },
            DT_RIGHT | DT_VCENTER,
        );
        draw_label(
            mem,
            mod_h,
            cr.col_modified,
            small_bold_font,
            if hover == Some(Hit::ColModified) { theme::TEXT_PRIMARY } else { theme::TEXT_MUTED },
            DT_RIGHT | DT_VCENTER,
        );

        // 5. Inline F1 Shortcuts Drawer
        if show_help && cr.help_drawer.bottom > cr.help_drawer.top {
            theme::fill_rect_color(mem, &cr.help_drawer, theme::BG_PANEL);
            let ddiv = RECT { left: 0, top: cr.help_drawer.top, right: cw, bottom: cr.help_drawer.top + 1 };
            theme::fill_rect_color(mem, &ddiv, theme::DIVIDER);
            let hk = if hotkey.is_empty() { "(none)" } else { hotkey.as_str() };
            let items: [(&str, &str); 6] = [
                ("Show / hide", hk),
                ("Focus search", "Alt+D / Ctrl+L"),
                ("Quick open #1–#9", "Ctrl+1..9"),
                ("Copy folder / name", "Ctrl+Shift+C / N"),
                ("Extensions", "ext:pdf;docx"),
                ("Size / date", "size:>50mb · dm:today"),
            ];
            let cols = 3;
            let col_w = ((cw - px(dpi, 28)) / cols).max(120);
            let row_h = px(dpi, 26);
            for (idx, (label, key)) in items.iter().enumerate() {
                let c = (idx % cols as usize) as i32;
                let r = (idx / cols as usize) as i32;
                let x = px(dpi, 14) + c * col_w;
                let y = cr.help_drawer.top + px(dpi, 14) + r * row_h;
                let k_w = px(dpi, 126).min(col_w / 2);
                let lrc = RECT { left: x, top: y, right: x + col_w - k_w - px(dpi, 16), bottom: y + px(dpi, 20) };
                let krc = RECT { left: lrc.right + px(dpi, 4), top: y, right: x + col_w - px(dpi, 12), bottom: y + px(dpi, 20) };
                draw_label(mem, label, lrc, small_font, theme::TEXT_SECONDARY, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS);
                theme::fill_round_rect(mem, &krc, px(dpi, 4), theme::BG_ELEV, None);
                draw_label(mem, key, krc, mono_font, theme::TEXT_PRIMARY, DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS);
            }
        }

        // 6. Matte Footer Bar
        theme::fill_rect_color(mem, &cr.footer, theme::BG_CHROME);
        let fdiv = RECT { left: 0, top: cr.footer.top, right: cw, bottom: cr.footer.top + 1 };
        theme::fill_rect_color(mem, &fdiv, theme::DIVIDER);
        let hints_w = if cw > px(dpi, 720) { px(dpi, 360) } else { 0 };
        let left_rc =
            RECT { left: px(dpi, 14), top: cr.footer.top, right: (cw - hints_w - px(dpi, 14)).max(px(dpi, 14)), bottom: cr.footer.bottom };
        draw_label(mem, &status_text, left_rc, small_font, theme::TEXT_SECONDARY, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS);
        if hints_w > 0 {
            let right_rc = RECT { left: cw - hints_w - px(dpi, 14), top: cr.footer.top, right: cw - px(dpi, 14), bottom: cr.footer.bottom };
            draw_label(
                mem,
                "↵ Open  ·  Ctrl+↵ Reveal  ·  Ctrl+Shift+T Terminal  ·  Ctrl+C Path",
                right_rc,
                small_font,
                theme::TEXT_MUTED,
                DT_RIGHT | DT_VCENTER,
            );
        }

        let _ = BitBlt(hdc, 0, 0, cw, ch, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
    let _ = font;
}

fn hit_test_chrome(pt: POINT) -> Option<Hit> {
    with(|a| {
        let cr = a.chrome;
        if a.available_update.is_some() && !a.banner_dismissed {
            if pt_in_rect(&cr.banner_install, pt) {
                return Some(Hit::BannerInstall);
            }
            if pt_in_rect(&cr.banner_later, pt) {
                return Some(Hit::BannerLater);
            }
        }
        if !search_text(a.edit).is_empty() && pt_in_rect(&cr.clear_btn, pt) {
            return Some(Hit::Clear);
        }
        if pt_in_rect(&cr.preview_btn, pt) {
            return Some(Hit::Preview);
        }
        if pt_in_rect(&cr.help_btn, pt) {
            return Some(Hit::Help);
        }
        for (i, r) in cr.filter_btns.iter().enumerate() {
            if pt_in_rect(r, pt) {
                return Some(Hit::Filter(i));
            }
        }
        if pt_in_rect(&cr.sort_btn, pt) {
            return Some(Hit::Sort);
        }
        if pt_in_rect(&cr.col_name, pt) {
            return Some(Hit::ColName);
        }
        if pt_in_rect(&cr.col_size, pt) {
            return Some(Hit::ColSize);
        }
        if pt_in_rect(&cr.col_modified, pt) {
            return Some(Hit::ColModified);
        }
        None
    })
    .flatten()
}

fn handle_chrome_click(hwnd: HWND, hit: Hit) {
    match hit {
        Hit::Clear => {
            if let Some(edit) = with(|a| a.edit) {
                unsafe {
                    let _ = SetWindowTextW(edit, PCWSTR::null());
                    let _ = SetFocus(Some(edit));
                }
            }
        }
        Hit::Preview => toggle_preview(),
        Hit::Help => toggle_help(hwnd),
        Hit::Filter(i) => {
            if let Some(&f) = Filter::ALL.get(i) {
                with(|a| a.filter = f);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                start_search(hwnd);
            }
        }
        Hit::Sort => {
            with(|a| {
                a.sort = match a.sort {
                    Sort::Relevance => Sort::NameAsc,
                    Sort::NameAsc | Sort::NameDesc => Sort::SizeDesc,
                    Sort::SizeDesc | Sort::SizeAsc => Sort::ModifiedDesc,
                    _ => Sort::Relevance,
                };
            });
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            start_search(hwnd);
        }
        Hit::ColName => column_click(0),
        Hit::ColSize => column_click(2),
        Hit::ColModified => column_click(3),
        Hit::BannerInstall => {
            if let Some(v) = with(|a| a.available_update).flatten() {
                prompt_and_install_update(hwnd, v);
            }
        }
        Hit::BannerLater => {
            with(|a| a.banner_dismissed = true);
            layout(hwnd);
        }
    }
}

// ---- Owner-drawn two-line virtual list rows ---------------------------------------------

unsafe fn draw_list_row(dis: &DRAWITEMSTRUCT) {
    let row = dis.itemID as usize;
    let rc = dis.rcItem;
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return;
    }

    let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let data = with(|a| {
        let r = a.rows.get(row)?;
        let path = quicksearch_proto::wtf8::to_string_lossy(&r.path).into_owned();
        let is_dir = r.is_dir;
        let (name, folder) = fmt::split_path(&path);
        let name = name.to_owned();
        let folder = folder.to_owned();
        let size = r.size.filter(|_| !is_dir).map(fmt::size).unwrap_or_default();
        let modified = r.modified.map(fmt::filetime).unwrap_or_default();
        let icon = icon_index(a, &name, is_dir);
        let pinned = row < a.pinned && !a.recent;
        let hovered = a.hovered_row == Some(row);
        Some((
            a.dpi,
            a.sys_images,
            a.font,
            a.semi_font,
            a.bold_font,
            a.small_font,
            a.small_bold_font,
            a.match_terms.clone(),
            name,
            folder,
            size,
            modified,
            icon,
            pinned,
            hovered,
        ))
    })
    .flatten();

    let Some((
        dpi,
        sys_images,
        font,
        semi_font,
        bold_font,
        small_font,
        small_bold_font,
        terms,
        name,
        folder,
        size,
        modified,
        icon,
        pinned,
        hovered,
    )) = data
    else {
        unsafe { theme::fill_rect_color(dis.hDC, &rc, theme::BG_CARD) };
        return;
    };

    unsafe {
        let mem = CreateCompatibleDC(Some(dis.hDC));
        let bmp = CreateCompatibleBitmap(dis.hDC, w, h);
        let old_bmp = SelectObject(mem, bmp.into());

        let local = RECT { left: 0, top: 0, right: w, bottom: h };
        theme::fill_rect_color(mem, &local, theme::BG_CARD);

        // Rounded row surface on selection or hover
        let inset_x = px(dpi, 6);
        let inset_y = px(dpi, 2);
        let pill = RECT { left: inset_x, top: inset_y, right: w - inset_x, bottom: h - inset_y };
        if selected {
            theme::fill_round_rect(mem, &pill, px(dpi, 8), theme::BG_ACTIVE, None);
            let bar = RECT { left: pill.left, top: pill.top + px(dpi, 4), right: pill.left + px(dpi, 3), bottom: pill.bottom - px(dpi, 4) };
            theme::fill_rect_color(mem, &bar, theme::ACCENT);
        } else if hovered {
            theme::fill_round_rect(mem, &pill, px(dpi, 8), theme::BG_ELEV, None);
        }

        // System icon (16x16 centered vertically)
        let icon_x = pill.left + px(dpi, 10);
        let icon_y = (h - 16) / 2;
        if sys_images.0 != 0 {
            let _ = ImageList_Draw(sys_images, icon, mem, icon_x, icon_y, ILD_TRANSPARENT);
        }

        // Right-aligned metadata columns (Size + Modified)
        let mod_w = px(dpi, 108);
        let size_w = px(dpi, 76);
        let right_pad = pill.right - px(dpi, 10);
        let mod_rc = RECT { left: (right_pad - mod_w).max(0), top: 0, right: right_pad, bottom: h };
        let size_rc = RECT { left: (mod_rc.left - size_w).max(0), top: 0, right: mod_rc.left - px(dpi, 6), bottom: h };

        if !modified.is_empty() {
            draw_label(mem, &modified, mod_rc, small_font, theme::TEXT_MUTED, DT_RIGHT | DT_VCENTER);
        }
        if !size.is_empty() {
            draw_label(mem, &size, size_rc, small_font, theme::TEXT_SECONDARY, DT_RIGHT | DT_VCENTER);
        }

        // Two-line Name + Folder path
        let text_left = icon_x + px(dpi, 26);
        let text_right = (size_rc.left - px(dpi, 8)).max(text_left);
        let pin_w = if pinned { px(dpi, 48) } else { 0 };
        let name_max_r = (text_right - if pinned { pin_w + px(dpi, 6) } else { 0 }).max(text_left);
        let line1 = RECT { left: text_left, top: px(dpi, 6), right: name_max_r, bottom: px(dpi, 25) };
        let line2 = RECT { left: text_left, top: px(dpi, 25), right: text_right, bottom: h - px(dpi, 5) };

        let name_font = if pinned { semi_font } else { font };
        let end_x = theme::draw_highlighted_text(mem, &name, &terms, line1, name_font, bold_font, theme::TEXT_PRIMARY);

        if pinned && end_x + px(dpi, 6) + pin_w <= text_right {
            let badge = RECT {
                left: end_x + px(dpi, 6),
                top: line1.top + px(dpi, 2),
                right: end_x + px(dpi, 6) + pin_w,
                bottom: line1.bottom - px(dpi, 2),
            };
            theme::fill_round_rect(mem, &badge, px(dpi, 4), theme::PIN_BG, None);
            draw_label(mem, "Pinned", badge, small_bold_font, theme::ACCENT_FG, DT_CENTER | DT_VCENTER);
        }

        draw_label(mem, &folder, line2, small_font, theme::TEXT_MUTED, DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS);

        let _ = BitBlt(dis.hDC, rc.left, rc.top, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
    maybe_load_more(row);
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
    with(|a| a.hotkey.clear());
}

fn tray_menu(hwnd: HWND) {
    sync_settings_from_disk(hwnd);
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let (hotkey, avail, state) =
            with(|a| (a.hotkey.clone(), a.available_update, a.update_state)).unwrap_or_else(|| (String::new(), None, UpdateState::Idle));
        let show_label = wide(&if hotkey.is_empty() { "Show Quick Search".to_owned() } else { format!("Show Quick Search\t{hotkey}") });
        let auto = wide("Start with Windows");
        let settings_label = wide("Edit settings…");
        let help_label = wide("Shortcuts & filters…\tF1");
        let update_label = wide(&match (avail, state) {
            (_, UpdateState::Checking) => "Checking for updates…".to_owned(),
            (_, UpdateState::Downloading(v)) => format!("Downloading update v{v}…"),
            (Some(v), UpdateState::Idle) => format!("Install update v{v}…"),
            (None, UpdateState::Idle) => format!("Check for updates (v{})", updater::current()),
        });
        let exit = wide("Exit");
        let _ = AppendMenuW(menu, MF_STRING, CMD_SHOW, PCWSTR(show_label.as_ptr()));
        let checked = if settings::autostart_enabled() { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | checked, CMD_AUTOSTART, PCWSTR(auto.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, PCWSTR(settings_label.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, CMD_HELP, PCWSTR(help_label.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let update_flags = if state != UpdateState::Idle { MF_STRING | MF_GRAYED } else { MF_STRING };
        let _ = AppendMenuW(menu, update_flags, CMD_UPDATE, PCWSTR(update_label.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, PCWSTR(exit.as_ptr()));
        let _ = SetMenuDefaultItem(menu, CMD_SHOW as u32, 0);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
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

fn toggle_help(hwnd: HWND) {
    with(|a| a.show_help = !a.show_help);
    layout(hwnd);
}

fn start_update_check(hwnd: HWND, manual: bool) {
    let Some(slot) = with(|a| {
        if a.update_state != UpdateState::Idle {
            return None;
        }
        a.update_state = UpdateState::Checking;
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
    let Some(slot) = with(|a| {
        if a.update_state != UpdateState::Idle {
            return None;
        }
        a.update_state = UpdateState::Downloading(version);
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
        with(|a| a.update_state = UpdateState::Idle);
        return;
    }
    update_status();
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
        a.update_state = UpdateState::Idle;
        a.update_event.lock().unwrap().take()
    })
    .flatten() else {
        return;
    };
    update_status();
    match ev {
        UpdateEvent::Checked { manual, result } => match result {
            Ok(Some(v)) if v > updater::current() => {
                let first_notice = with(|a| {
                    let was = a.available_update;
                    a.available_update = Some(v);
                    if was != Some(v) {
                        a.banner_dismissed = false;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
                layout(hwnd);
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

/// Starts a search for what's in the box + active filter pill (or the recent list if both are empty).
fn start_search(hwnd: HWND) {
    let Some(edit) = with(|a| a.edit) else { return };
    let raw_text = search_text(edit);
    with(|a| {
        a.generation += 1;
        a.loading_more = false;
        a.search_due = false;
        a.match_terms = theme::extract_match_terms(&raw_text);
        let clause = a.filter.query_clause();
        let trimmed = raw_text.trim();
        if trimmed.is_empty() && clause.is_empty() {
            a.worker.send(Job::Recent { generation: a.generation });
        } else {
            let combined = match (trimmed.is_empty(), clause.is_empty()) {
                (true, _) => clause.to_owned(),
                (false, true) => raw_text,
                (false, false) => format!("{trimmed} {clause}"),
            };
            a.req = QueryRequest {
                text: combined,
                offset: 0,
                max: worker::PAGE,
                sort: a.sort,
                options: QueryOptions { fuzzy: true, ..Default::default() },
                fields: worker::FIELDS,
            };
            a.worker.send(Job::Query { generation: a.generation, req: a.req.clone() });
        }
    });
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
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
            return None;
        }
        a.error = b.error.clone();
        if b.error.is_some() && !b.recent && !b.append {
            a.open_pending = None;
        }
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
    let pending = if append { None } else { with(|a| if a.loaded_generation == a.generation { a.open_pending.take() } else { None }).flatten() };
    let flags = if append { LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL } else { 0 };
    send(list, LVM_SETITEMCOUNT, n, flags as isize);
    if !append {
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
    if let Some(in_folder) = pending
        && n > 0
    {
        open_selected(in_folder);
    }
}

fn build_status_text(a: &App) -> String {
    if let Some(t) = &a.toast {
        return t.clone();
    }
    if let UpdateState::Downloading(v) = a.update_state {
        return format!("Downloading Quick Search v{v}…");
    }
    if let Some(e) = &a.error {
        return e.clone();
    }
    if a.recent {
        if a.rows.is_empty() {
            "Recently opened files appear here".into()
        } else {
            format!("Recently opened  ·  {}", fmt::group(a.rows.len() as u64))
        }
    } else {
        let mut s = format!(
            "{} {}  ·  {:.1} ms",
            fmt::group(a.total),
            if a.total == 1 { "result" } else { "results" },
            a.elapsed_us as f64 / 1000.0
        );
        if a.pinned > 0 {
            s.push_str(&format!("  ·  {} pinned", a.pinned));
        }
        s
    }
}

fn update_status() {
    if let Some((hwnd, footer)) = with(|a| (a.hwnd, a.chrome.footer)) {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), Some(&footer), false);
        }
    }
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
        a.hwnd
    });
    if let Some(hwnd) = next {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        start_search(hwnd);
    }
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
    // Nothing picked by hand and the shown rows are from an older search: wait for this one.
    if selected_rows(false).is_empty() {
        let (due, stale) = with(|a| (a.search_due, a.loaded_generation != a.generation)).unwrap_or((false, false));
        if due || stale {
            with(|a| a.open_pending = Some(in_folder));
            if due {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SEARCH);
                }
                start_search(hwnd);
            }
            return;
        }
    }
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
    let Some(hwnd) = with(|a| {
        a.toast = Some(text.to_owned());
        a.hwnd
    }) else {
        return;
    };
    update_status();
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
    let Some((edit, filter, show_help)) = with(|a| (a.edit, a.filter, a.show_help)) else { return };
    if !search_text(edit).is_empty() {
        unsafe {
            let _ = SetWindowTextW(edit, PCWSTR::null());
            let _ = SetFocus(Some(edit));
        }
    } else if filter != Filter::All {
        with(|a| a.filter = Filter::All);
        start_search(hwnd);
    } else if show_help {
        toggle_help(hwnd);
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
        let mut rc = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
        send(list, LVM_GETITEMRECT, rows[0], &mut rc as *mut _ as isize);
        let mut p = POINT { x: rc.left + 16, y: rc.bottom };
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
        Picked::Shell => start_search(hwnd),
        Picked::Nothing => {}
    }
}

fn begin_drag() {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    let paths = paths_of(&selected_rows(false));
    let refs: Vec<&[u8]> = paths.iter().map(|p| p.as_slice()).collect();
    shell::drag(hwnd, &refs);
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
    if let Some((preview, text)) = with(|a| (a.preview, a.preview_text))
        && target.is_none()
    {
        unsafe {
            let _ = SetWindowTextW(text, PCWSTR::null());
            let _ = ShowWindow(text, SW_HIDE);
            let _ = InvalidateRect(Some(preview), None, false);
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
        let _ = InvalidateRect(Some(preview), None, false);
    }
    layout(hwnd);
}

fn toggle_preview() {
    let Some(hwnd) = with(|a| a.hwnd) else {
        return;
    };
    sync_settings_from_disk(hwnd);
    with(|a| {
        a.settings.preview = !a.settings.preview;
        a.settings_mtime = a.settings.save();
    });
    layout(hwnd);
    request_preview();
}

fn preview_action_click(hit: PreviewHit) {
    let Some((hwnd, path)) = with(|a| a.shown_preview.as_ref().map(|p| (a.hwnd, p.path.clone()))).flatten() else {
        return;
    };
    match hit {
        PreviewHit::Open => {
            if shell::open(hwnd, &path) {
                with(|a| a.worker.send(Job::Opened(path)));
                hide(hwnd);
            }
        }
        PreviewHit::Reveal => {
            if shell::show_in_folder(&path) {
                with(|a| a.worker.send(Job::Opened(path)));
                hide(hwnd);
            }
        }
        PreviewHit::CopyPath => copy_raw_paths(&[path]),
        PreviewHit::Terminal => open_terminal_for_paths(&[path]),
    }
}

unsafe fn paint_preview(hwnd: HWND, hdc: HDC) {
    let snap = with(|a| {
        let hover = a.preview_hover;
        let Some(p) = a.shown_preview.as_ref() else {
            return Some((a.dpi, a.semi_font, a.small_font, a.small_bold_font, None, hover));
        };
        let path = quicksearch_proto::wtf8::to_string_lossy(&p.path).into_owned();
        let (name, folder) = fmt::split_path(&path);
        let mut meta: Vec<(&'static str, String)> = Vec::new();
        if !p.type_name.is_empty() {
            meta.push(("Type", p.type_name.clone()));
        }
        if let Some(s) = p.size {
            meta.push(("Size", fmt::size(s)));
        }
        if p.modified != 0 {
            meta.push(("Modified", fmt::filetime(p.modified)));
        }
        if p.created != 0 {
            meta.push(("Created", fmt::filetime(p.created)));
        }
        Some((
            a.dpi,
            a.semi_font,
            a.small_font,
            a.small_bold_font,
            Some((name.to_owned(), folder.to_owned(), p.bitmap, p.text.is_some(), meta, p.online_only)),
            hover,
        ))
    })
    .flatten();
    let Some((dpi, semi_font, small_font, small_bold_font, item, hover)) = snap else {
        return;
    };

    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        if w <= 0 || h <= 0 {
            return;
        }
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem, bmp.into());

        theme::fill_rect_color(mem, &rc, theme::BG_PANEL);
        // Left hairline divider
        let ldiv = RECT { left: 0, top: 0, right: 1, bottom: h };
        theme::fill_rect_color(mem, &ldiv, theme::DIVIDER);

        let Some((name, folder, thumb_bmp, has_text, meta, online_only)) = item else {
            draw_label(mem, "Select a file to preview", rc, small_font, theme::TEXT_MUTED, DT_CENTER | DT_VCENTER);
            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            return;
        };

        let l = preview_layout(w, h, dpi, thumb_bmp.is_some(), has_text);

        if let Some(b) = thumb_bmp {
            theme::fill_round_rect(mem, &l.thumb, px(dpi, 8), theme::BG_CANVAS, None);
            let inner = RECT {
                left: l.thumb.left + px(dpi, 8),
                top: l.thumb.top + px(dpi, 8),
                right: l.thumb.right - px(dpi, 8),
                bottom: l.thumb.bottom - px(dpi, 8),
            };
            draw_bitmap(mem, b, inner);
        }

        draw_label(mem, &name, l.title, semi_font, theme::TEXT_PRIMARY, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS);
        draw_label(mem, &folder, l.folder, small_font, theme::TEXT_MUTED, DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS);

        // Quick-action buttons (solid opaque matte colors)
        let obg = if hover == Some(PreviewHit::Open) { theme::ACCENT_HOVER } else { theme::ACCENT };
        theme::fill_round_rect(mem, &l.btns.open, px(dpi, 7), obg, None);
        draw_label(mem, "Open", l.btns.open, small_bold_font, theme::ACCENT_FG, DT_CENTER | DT_VCENTER);

        for (hit, label, rect) in [
            (PreviewHit::Reveal, "Reveal", l.btns.reveal),
            (PreviewHit::CopyPath, "Copy path", l.btns.copy_path),
            (PreviewHit::Terminal, "Terminal", l.btns.terminal),
        ] {
            let bg = if hover == Some(hit) { theme::BG_ACTIVE } else { theme::BG_ELEV };
            theme::fill_round_rect(mem, &rect, px(dpi, 7), bg, None);
            draw_label(mem, label, rect, small_font, theme::TEXT_PRIMARY, DT_CENTER | DT_VCENTER);
        }

        // Metadata card (#1e2025)
        if l.meta_card.bottom > l.meta_card.top {
            theme::fill_round_rect(mem, &l.meta_card, px(dpi, 8), theme::BG_CARD, None);
            let row_h = px(dpi, 20);
            let pad_x = px(dpi, 10);
            let mut my = l.meta_card.top + px(dpi, 7);
            for (k, v) in meta.iter().take(4) {
                let krc = RECT { left: l.meta_card.left + pad_x, top: my, right: l.meta_card.left + px(dpi, 74), bottom: my + row_h };
                let vrc = RECT { left: krc.right, top: my, right: l.meta_card.right - pad_x, bottom: my + row_h };
                draw_label(mem, k, krc, small_font, theme::TEXT_MUTED, DT_LEFT | DT_VCENTER);
                draw_label(mem, v, vrc, small_font, theme::TEXT_SECONDARY, DT_RIGHT | DT_VCENTER | DT_END_ELLIPSIS);
                my += row_h;
            }
        }

        // Recessed #131417 text preview well
        if has_text && l.text_well.bottom > l.text_well.top + px(dpi, 20) {
            theme::fill_round_rect(mem, &l.text_well, px(dpi, 8), theme::BG_CANVAS, None);
        } else if online_only && l.text_well.bottom > l.text_well.top + px(dpi, 20) {
            draw_label(mem, "Online-only file (not downloaded)", l.text_well, small_font, theme::TEXT_MUTED, DT_LEFT | DT_END_ELLIPSIS);
        }

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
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
    // Hide window: Ctrl+W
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
    // Tab / Shift+Tab: cycle between search box and results list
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
    // Toggle inline shortcuts & filters drawer: F1
    if !ctrl && !alt && vk == VK_F1.0 {
        toggle_help(hwnd);
        return true;
    }
    // `/` in results list jumps back to the search box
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
            WM_SETFOCUS => {
                if let Some((hwnd, well)) = with(|a| {
                    a.edit_focused = true;
                    (a.hwnd, a.chrome.search_well)
                }) {
                    let _ = InvalidateRect(Some(hwnd), Some(&well), false);
                }
            }
            WM_KILLFOCUS => {
                if let Some((hwnd, well)) = with(|a| {
                    a.edit_focused = false;
                    (a.hwnd, a.chrome.search_well)
                }) {
                    let _ = InvalidateRect(Some(hwnd), Some(&well), false);
                }
            }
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
            WM_MOUSEMOVE => {
                let mut hti = LVHITTESTINFO { pt: pt_from_lp(lp), ..Default::default() };
                let hit = send(h, LVM_HITTEST, 0, &mut hti as *mut _ as isize);
                let next = if hit >= 0 { Some(hit as usize) } else { None };
                let prev = with(|a| {
                    let p = a.hovered_row;
                    a.hovered_row = next;
                    p
                })
                .flatten();
                if prev != next {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: h,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    for row in [prev, next].into_iter().flatten() {
                        send(h, LVM_REDRAWITEMS, row, row as isize);
                    }
                }
            }
            WM_MOUSELEAVE => {
                if let Some(prev) = with(|a| a.hovered_row.take()).flatten() {
                    send(h, LVM_REDRAWITEMS, prev, prev as isize);
                }
            }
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
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_chrome(hwnd, hdc);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_MEASUREITEM => {
                let mis = &mut *(lp.0 as *mut MEASUREITEMSTRUCT);
                if mis.CtlType == ODT_LISTVIEW && mis.CtlID == ID_LIST as u32 {
                    let dpi = with(|a| a.dpi).unwrap_or(96);
                    mis.itemHeight = px(dpi, 48) as u32;
                    return LRESULT(1);
                }
            }
            WM_DRAWITEM => {
                let dis = &*(lp.0 as *const DRAWITEMSTRUCT);
                if dis.CtlType == ODT_LISTVIEW && dis.CtlID == ID_LIST as u32 {
                    draw_list_row(dis);
                    return LRESULT(1);
                }
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wp.0 as *mut c_void);
                SetTextColor(hdc, theme::TEXT_PRIMARY);
                SetBkColor(hdc, theme::BG_CANVAS);
                if let Some(b) = with(|a| a.brush_canvas) {
                    return LRESULT(b.0 as isize);
                }
            }
            WM_MOUSEMOVE => {
                let next = hit_test_chrome(pt_from_lp(lp));
                let changed = with(|a| {
                    let c = a.hover_hit != next;
                    a.hover_hit = next;
                    c
                })
                .unwrap_or(false);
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
                if with(|a| a.hover_hit.take().is_some()).unwrap_or(false) {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                if loword(lp.0 as usize) == HTCLIENT {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                    if hit_test_chrome(pt).is_some() {
                        if let Ok(hand) = LoadCursorW(None, IDC_HAND) {
                            SetCursor(Some(hand));
                            return LRESULT(1);
                        }
                    }
                }
            }
            WM_LBUTTONUP => {
                if let Some(hit) = hit_test_chrome(pt_from_lp(lp)) {
                    handle_chrome_click(hwnd, hit);
                    return LRESULT(0);
                }
            }
            WM_SIZE => {
                layout(hwnd);
                return LRESULT(0);
            }
            WM_GETMINMAXINFO => {
                let dpi = with(|a| a.dpi).unwrap_or(96);
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize = POINT { x: px(dpi, 540), y: px(dpi, 360) };
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let new_dpi = hiword(wp.0).max(96);
                let old_fonts = with(|a| {
                    a.dpi = new_dpi;
                    let f = make_fonts(new_dpi);
                    let old = [a.font, a.semi_font, a.big_font, a.bold_font, a.small_font, a.small_bold_font, a.mono_font];
                    a.font = f.regular;
                    a.semi_font = f.semi;
                    a.big_font = f.big;
                    a.bold_font = f.bold;
                    a.small_font = f.small;
                    a.small_bold_font = f.small_bold;
                    a.mono_font = f.mono;
                    old
                });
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
                    with(|a| {
                        a.search_due = true;
                        a.open_pending = None;
                    });
                    SetTimer(Some(hwnd), TIMER_SEARCH, TYPE_DELAY_MS, None);
                    if let Some(well) = with(|a| a.chrome.search_well) {
                        let _ = InvalidateRect(Some(hwnd), Some(&well), false);
                    }
                    return LRESULT(0);
                }
                match id {
                    CMD_SHOW => show(hwnd),
                    CMD_AUTOSTART => {
                        let _ = settings::set_autostart(!settings::autostart_enabled());
                    }
                    CMD_SETTINGS => {
                        sync_settings_from_disk(hwnd);
                        with(|a| a.settings_mtime = a.settings.save());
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
                    CMD_HELP => {
                        show(hwnd);
                        if with(|a| !a.show_help).unwrap_or(false) {
                            toggle_help(hwnd);
                        }
                    }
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
                        with(|a| a.toast = None);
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
                        LVN_ODCACHEHINT => {
                            let h = &*(lp.0 as *const NMLVCACHEHINT);
                            maybe_load_more(h.iTo.max(0) as usize);
                            return LRESULT(0);
                        }
                        LVN_ITEMCHANGED => {
                            queue_preview();
                            return LRESULT(0);
                        }
                        LVN_BEGINDRAG | LVN_BEGINRDRAG => {
                            begin_drag();
                            return LRESULT(0);
                        }
                        NM_DBLCLK => {
                            // Only a double-click on a row opens; empty space below the rows does nothing.
                            if (*(lp.0 as *const NMITEMACTIVATE)).iItem >= 0 {
                                open_selected(key_down(VK_CONTROL));
                            }
                            return LRESULT(0);
                        }
                        NM_RCLICK => {
                            let mut pt = POINT::default();
                            let _ = GetCursorPos(&mut pt);
                            show_context_menu(Some(pt));
                            return LRESULT(0);
                        }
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
                with(|a| {
                    for f in [
                        &mut a.font,
                        &mut a.semi_font,
                        &mut a.big_font,
                        &mut a.bold_font,
                        &mut a.small_font,
                        &mut a.small_bold_font,
                        &mut a.mono_font,
                    ] {
                        if !f.0.is_null() {
                            let _ = DeleteObject((*f).into());
                            *f = HFONT::default();
                        }
                    }
                    for b in [&mut a.brush_canvas, &mut a.brush_chrome, &mut a.brush_panel, &mut a.brush_card] {
                        if !b.0.is_null() {
                            let _ = DeleteObject((*b).into());
                            *b = HBRUSH::default();
                        }
                    }
                });
            }
            _ => {
                if with(|a| a.taskbar_created).is_some_and(|m| m != 0 && m == msg) {
                    add_tray_icon(hwnd);
                    return LRESULT(0);
                }
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

fn hit_test_preview(pt: POINT) -> Option<PreviewHit> {
    with(|a| {
        a.shown_preview.as_ref()?;
        let b = a.preview_btns;
        if pt_in_rect(&b.open, pt) {
            Some(PreviewHit::Open)
        } else if pt_in_rect(&b.reveal, pt) {
            Some(PreviewHit::Reveal)
        } else if pt_in_rect(&b.copy_path, pt) {
            Some(PreviewHit::CopyPath)
        } else if pt_in_rect(&b.terminal, pt) {
            Some(PreviewHit::Terminal)
        } else {
            None
        }
    })
    .flatten()
}

unsafe extern "system" fn preview_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_preview(hwnd, hdc);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_SIZE => {
                let (w, h) = (loword(lp.0 as usize) as i32, hiword(lp.0 as usize) as i32);
                if let Some((dpi, has_text)) = with(|a| (a.dpi, a.shown_preview.as_ref().is_some_and(|p| p.text.is_some()))) {
                    layout_preview(w, h, dpi, has_text);
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let next = hit_test_preview(pt_from_lp(lp));
                let changed = with(|a| {
                    let c = a.preview_hover != next;
                    a.preview_hover = next;
                    c
                })
                .unwrap_or(false);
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
                if with(|a| a.preview_hover.take().is_some()).unwrap_or(false) {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                if loword(lp.0 as usize) == HTCLIENT {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                    if hit_test_preview(pt).is_some()
                        && let Ok(hand) = LoadCursorW(None, IDC_HAND)
                    {
                        SetCursor(Some(hand));
                        return LRESULT(1);
                    }
                }
            }
            WM_LBUTTONUP => {
                if let Some(hit) = hit_test_preview(pt_from_lp(lp)) {
                    preview_action_click(hit);
                    return LRESULT(0);
                }
            }
            WM_CTLCOLORSTATIC => {
                let hdc = HDC(wp.0 as *mut c_void);
                SetBkColor(hdc, theme::BG_CANVAS);
                SetTextColor(hdc, theme::TEXT_SECONDARY);
                if let Some(b) = with(|a| a.brush_canvas) {
                    return LRESULT(b.0 as isize);
                }
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}
