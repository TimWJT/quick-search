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
use windows::Win32::Foundation::{
    COLORREF, ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BITMAP, BLENDFUNCTION, BeginPaint, BitBlt, ClientToScreen, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateFontIndirectW, CreateSolidBrush, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_PATH_ELLIPSIS, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FW_BOLD, FW_SEMIBOLD, GetDC,
    GetMonitorInfoW, GetObjectW, GetTextExtentPoint32W, HALFTONE, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, LOGFONTW,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject, SetBkColor,
    SetBkMode, SetStretchBltMode, SetTextColor, StretchBlt, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    UnregisterHotKey, VK_APPS, VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F4, VK_F5, VK_F10, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT,
    VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK,
    NOTIFYICONDATAW, SHFILEINFOW, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SetWindowSubclass,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::actions::{self, PendingOpen};
use crate::fmt::{self, wide};
use crate::preview::{Preview, PreviewWorker};
use crate::settings::{self, KeepFilter, PreviewMode, Settings};
use crate::shell::{self, Picked};
use crate::sound::{self, Sfx};
use crate::theme;
use crate::updater::{self, Version};
use crate::worker::{self, Batch, Job, Worker};
use crate::{WM_APP_PREVIEW, WM_APP_RESULTS, WM_APP_UPDATE};

#[path = "sheet.rs"]
mod sheet;

const CLASS: PCWSTR = w!("QuickSearchWindow");
const PREVIEW_CLASS: PCWSTR = w!("QuickSearchPreview");
const WM_APP_TRAY: u32 = WM_APP + 3;
const WM_APP_SHOW: u32 = WM_APP + 4;
const WM_APP_QUIT: u32 = WM_APP + 5;
/// The service answered the About page's status request.
const WM_APP_STATUS: u32 = WM_APP + 20;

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

const UPDATE_INIT_DELAY_MS: u32 = 30_000;
const UPDATE_DAILY_MS: u32 = 24 * 60 * 60 * 1000;
const TOAST_MS: u32 = 2_000;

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

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Filter {
    #[default]
    All,
    Images,
    Files,
    Folders,
    Documents,
    Code,
    Video,
    Audio,
    Archives,
    Apps,
}

impl Filter {
    /// The filter a `settings::TYPES` id names.
    fn from_id(id: &str) -> Option<Filter> {
        Some(match id {
            "all" => Filter::All,
            "image" => Filter::Images,
            "file" => Filter::Files,
            "dir" => Filter::Folders,
            "doc" => Filter::Documents,
            "code" => Filter::Code,
            "video" => Filter::Video,
            "audio" => Filter::Audio,
            "archive" => Filter::Archives,
            "app" => Filter::Apps,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Images => "Images",
            Filter::Files => "Files",
            Filter::Folders => "Folders",
            Filter::Documents => "Documents",
            Filter::Code => "Code",
            Filter::Video => "Video",
            Filter::Audio => "Audio",
            Filter::Archives => "Archives",
            Filter::Apps => "Apps",
        }
    }

    fn query_clause(self) -> &'static str {
        match self {
            Filter::All => "",
            Filter::Images => "ext:png;jpg;jpeg;gif;webp;bmp;ico;svg;heic;tif;tiff;avif",
            Filter::Files => "file:",
            Filter::Folders => "folder:",
            Filter::Documents => "ext:pdf;doc;docx;xls;xlsx;ppt;pptx;odt;ods;odp;rtf;txt;md;csv;epub",
            Filter::Code => "ext:rs;ts;tsx;js;jsx;py;c;cpp;h;hpp;cs;go;java;json;toml;yaml;yml;md;html;css;ps1;sh;iss",
            Filter::Video => "ext:mp4;mkv;mov;avi;webm;wmv;m4v;flv",
            Filter::Audio => "ext:mp3;wav;flac;aac;ogg;m4a;wma;opus;aiff;mid",
            Filter::Archives => "ext:zip;rar;7z;tar;gz;tgz;bz2;xz;zst;iso;cab",
            Filter::Apps => "ext:exe;msi;msix;appx;lnk;bat;cmd",
        }
    }
}

/// The Filter button's "Modified" choices: (label, search text).
const DATES: [(&str, &str); 4] =
    [("Today", "dm:today"), ("This week", "dm:thisweek"), ("This month", "dm:thismonth"), ("This year", "dm:thisyear")];
/// The Filter button's "Size" choices.
const SIZES: [(&str, &str); 3] = [("Under 100 KB", "size:<100kb"), ("Over 10 MB", "size:>10mb"), ("Over 1 GB", "size:>1gb")];
const CMD_DATE: usize = 2000;
const CMD_SIZE: usize = 2100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Clear,
    Settings,
    Type(usize),
    FilterBtn,
    /// 0: the Modified chip, 1: the Size chip.
    Chip(usize),
    ClearAll,
    /// 0 Name, 1 Folder, 2 Size, 3 Modified.
    Col(usize),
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
    settings_btn: RECT,
    type_track: RECT,
    /// One per `Filter::ROW`; empty when it doesn't fit.
    type_btns: [RECT; 10],
    filter_btn: RECT,
    chips: [RECT; 2],
    clear_all: RECT,
    /// Right of the type row: short messages ("Copied full path").
    toast: RECT,
    col_header: RECT,
    cols: [RECT; 4],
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
    /// Monitor DPI scaled by the zoom setting; everything is sized from this.
    dpi: u32,
    /// The monitor's own DPI.
    sys_dpi: u32,
    font: HFONT,
    semi_font: HFONT,
    big_font: HFONT,
    bold_font: HFONT,
    small_font: HFONT,
    small_bold_font: HFONT,
    mono_font: HFONT,
    row_font: HFONT,
    row_bold_font: HFONT,
    tag_font: HFONT,
    icon_font: HFONT,
    icon_small_font: HFONT,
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
    /// Index into `DATES` / `SIZES` picked from the Filter button.
    date_filter: Option<usize>,
    size_filter: Option<usize>,
    /// The preview pane is open (Space toggles it unless the setting is Off).
    pv_open: bool,
    /// When the window was last hidden, for "Start fresh" and "Keep the last type filter".
    hidden_at: Option<std::time::Instant>,
    /// The Settings screen.
    sheet: sheet::Sheet,
    /// Undo / redo of the search, the filters and the settings.
    hist: Hist,
    /// Searches you opened something from or cleared with Esc, oldest first.
    past: Vec<String>,
    /// Where ↑ / ↓ in the empty search box are in `past` (`None`: not browsing it).
    past_idx: Option<usize>,
    /// The search box is being filled from `past` (its change isn't typing).
    past_filling: bool,
    /// Result count per `Filter::ROW` entry for the current search (empty: not counted).
    counts: Vec<Option<u64>>,
    banner_dismissed: bool,
    edit_focused: bool,
    toast: Option<String>,
    chrome: ChromeRects,
    hover_hit: Option<Hit>,
    hovered_row: Option<usize>,
    /// The search box or the list, whichever had the focus when the window was last switched away from.
    last_focus: HWND,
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
    /// A divider (Name|Folder, or the preview pane's edge) being dragged.
    col_drag: Option<ColDrag>,
    /// Enter was pressed before this search's results came in: open the top result (or show
    /// it in its folder) as soon as they do, instead of a row from the previous search.
    open_pending: Option<PendingOpen>,
    /// F5 was pressed: read the previewed file again even if it's the same row and path.
    preview_refresh: bool,
    /// Why the settings file couldn't be written (shown in Settings until a save works).
    settings_error: Option<String>,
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
        // The service starts on demand: start it now so it's loaded by the first keystroke.
        let _ = std::thread::Builder::new().name("start-service".into()).spawn(quicksearch_client::service::start);
        let _ = OleInitialize(None); // drag and drop, the shell's menus
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let inst: HINSTANCE = GetModuleHandleW(None).map(|m| HINSTANCE(m.0)).unwrap_or_default();
        let icon = app_icon(32);
        let bg_chrome = CreateSolidBrush(theme::p().bg_chrome);
        let bg_panel = CreateSolidBrush(theme::p().bg_panel);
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
        theme::use_dark_menus(theme::p().dark);
        create_children(hwnd, inst);
        apply_frame(hwnd);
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
            if msg.message == WM_MOUSEWHEEL && key_down(VK_CONTROL) {
                zoom(hwnd, if (hiword(msg.wParam.0) as i16) > 0 { 1 } else { -1 });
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
    row: HFONT,
    row_bold: HFONT,
    tag: HFONT,
    icon: HFONT,
    icon_small: HFONT,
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
        let cue = wide("Search files and folders");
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
        send(list, LVM_SETBKCOLOR, 0, theme::p().bg_card.0 as isize);
        send(list, LVM_SETTEXTBKCOLOR, 0, theme::p().bg_card.0 as isize);
        send(list, LVM_SETTEXTCOLOR, 0, theme::p().text_primary.0 as isize);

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
        sheet::register(inst);
        let sheet = sheet::create(hwnd, inst);
        let sys_dpi = GetDpiForWindow(hwnd).max(96);
        let dpi = sys_dpi * settings.zoom / 100;
        let fonts = make_fonts(dpi);
        let app = App {
            hwnd,
            edit,
            list,
            preview,
            preview_text,
            dpi,
            sys_dpi,
            font: fonts.regular,
            semi_font: fonts.semi,
            big_font: fonts.big,
            bold_font: fonts.bold,
            small_font: fonts.small,
            small_bold_font: fonts.small_bold,
            mono_font: fonts.mono,
            row_font: fonts.row,
            row_bold_font: fonts.row_bold,
            tag_font: fonts.tag,
            icon_font: fonts.icon,
            icon_small_font: fonts.icon_small,
            brush_canvas: CreateSolidBrush(theme::p().bg_canvas),
            brush_chrome: CreateSolidBrush(theme::p().bg_chrome),
            brush_panel: CreateSolidBrush(theme::p().bg_panel),
            brush_card: CreateSolidBrush(theme::p().bg_card),
            sys_images,
            tray_icon: app_icon(16),
            worker: Worker::start(wake(WM_APP_RESULTS)),
            previewer: PreviewWorker::start(wake(WM_APP_PREVIEW)),
            settings,
            settings_mtime,
            hotkey: String::new(),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            filter: Filter::All,
            date_filter: None,
            size_filter: None,
            counts: Vec::new(),
            pv_open: true,
            hidden_at: None,
            sheet,
            hist: Hist::default(),
            past: load_past(),
            past_idx: None,
            past_filling: false,
            banner_dismissed: false,
            edit_focused: false,
            toast: None,
            chrome: ChromeRects::default(),
            hover_hit: None,
            hovered_row: None,
            last_focus: HWND::default(),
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
            preview_refresh: false,
            settings_error: None,
            col_drag: None,
        };
        APP.with(|c| *c.borrow_mut() = Some(app));
        with(|a| a.pv_open = a.settings.preview == PreviewMode::Always);
        apply_theme(hwnd);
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

        let mut row: LOGFONTW = base;
        row.lfHeight = -px(dpi, 13);
        let row_font = CreateFontIndirectW(&row);
        let mut row_bold: LOGFONTW = row;
        row_bold.lfWeight = FW_SEMIBOLD.0 as i32;
        let row_bold_font = CreateFontIndirectW(&row_bold);

        let mut tag: LOGFONTW = base;
        tag.lfHeight = -px(dpi, 10);
        tag.lfWeight = FW_SEMIBOLD.0 as i32;
        let tag_font = CreateFontIndirectW(&tag);

        // Windows' icon font: the window buttons, the gear, the funnel.
        let icon_face = |size: i32| {
            let mut f: LOGFONTW = base;
            f.lfHeight = -px(dpi, size);
            f.lfWeight = 400;
            let face = wide("Segoe Fluent Icons");
            f.lfFaceName = [0; 32];
            f.lfFaceName[..face.len()].copy_from_slice(&face);
            CreateFontIndirectW(&f)
        };
        let icon = icon_face(14);
        let icon_small = icon_face(10);

        Fonts {
            regular,
            semi: semi_font,
            big: big_font,
            bold: bold_font,
            small: small_font,
            small_bold: small_bold_font,
            mono: mono_font,
            row: row_font,
            row_bold: row_bold_font,
            tag: tag_font,
            icon,
            icon_small,
        }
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

/// Width of `s` in `font`, in pixels.
fn text_w(font: HFONT, s: &str) -> i32 {
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let w: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &w, &mut sz);
        SelectObject(dc, old);
        ReleaseDC(None, dc);
        sz.cx
    }
}

/// `1234` → `1,234`, `56789` → `57k`, `1234567` → `1.2M`: short enough for a filter button.
fn short_count(n: u64) -> String {
    match n {
        0..=9_999 => fmt::group(n),
        10_000..=999_999 => format!("{}k", (n + 500) / 1000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// The x ranges of the Name, Folder, Size and Modified columns in a list `w` pixels wide
/// (`(x, x)` for a column that's turned off). `cols` is (Size shown, Modified shown, Name width in %).
fn row_columns(w: i32, dpi: u32, cols: (bool, bool, u32)) -> [(i32, i32); 4] {
    let (show_size, show_modified, name_pct) = cols;
    let pad = px(dpi, 12);
    let gap = px(dpi, 10);
    let right = w - pad;
    let modified = if show_modified { (right - px(dpi, 104), right) } else { (right + gap, right + gap) };
    let size = if show_size { (modified.0 - gap - px(dpi, 74), modified.0 - gap) } else { (modified.0, modified.0) };
    let avail = (size.0 - gap - pad).max(0);
    let name_w = (w * name_pct as i32 / 100).max(px(dpi, 90)).min(avail);
    let name = (pad, pad + name_w);
    let folder = ((name.1 + gap).min(size.0), (size.0 - gap).max(name.1 + gap).min(size.0));
    [name, folder, size, modified]
}

/// Width of the preview pane in a window `w` wide (Settings > drag its left edge). The default
/// 30% keeps the old 260–400 px range; a width picked by dragging is kept as it is.
fn preview_width(w: i32, dpi: u32, pct: u32) -> i32 {
    let pw = w * pct as i32 / 100;
    let pw = if pct == settings::PREVIEW_PCT_DEFAULT { pw.clamp(px(dpi, 260), px(dpi, 400)) } else { pw };
    pw.clamp(px(dpi, 200), (w - px(dpi, 360)).max(px(dpi, 200)))
}

/// What a press on a divider is dragging.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ColDrag {
    /// The line between the Name and Folder column headers.
    Name,
    /// The left edge of the preview pane.
    Preview,
}

/// The Name|Folder divider under `pt` (main window client coordinates).
fn name_divider_at(pt: POINT) -> bool {
    with(|a| {
        let cr = a.chrome;
        let x = (cr.cols[0].right + cr.cols[1].left) / 2;
        cr.cols[1].right > cr.cols[1].left && pt.y >= cr.col_header.top && pt.y < cr.col_header.bottom && (pt.x - x).abs() <= px(a.dpi, 6)
    })
    .unwrap_or(false)
}

/// Is the pointer (preview client `x`) on the preview pane's left edge?
fn preview_edge_at(x: i32) -> bool {
    with(|a| x >= 0 && x <= px(a.dpi, 5)).unwrap_or(false)
}

/// Follows the mouse while dragging a divider; `x` is in main window client coordinates.
fn drag_divider(hwnd: HWND, x: i32) {
    let Some((kind, list, dpi)) = with(|a| (a.col_drag, a.list, a.dpi)) else { return };
    let mut wr = RECT::default();
    let mut lr = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut wr);
        let _ = GetClientRect(list, &mut lr);
    }
    match kind {
        Some(ColDrag::Name) => {
            if lr.right <= 0 {
                return;
            }
            let pct = ((x - px(dpi, 12)) * 100 / lr.right).clamp(settings::NAME_PCT_MIN as i32, settings::NAME_PCT_MAX as i32) as u32;
            if with(|a| std::mem::replace(&mut a.settings.name_pct, pct) != pct).unwrap_or(false) {
                layout(hwnd);
                unsafe {
                    let _ = InvalidateRect(Some(list), None, false);
                }
            }
        }
        Some(ColDrag::Preview) => {
            if wr.right <= 0 {
                return;
            }
            let pw = (wr.right - x).clamp(px(dpi, 200), (wr.right - px(dpi, 360)).max(px(dpi, 200)));
            let pct = (pw * 100 / wr.right).clamp(settings::PREVIEW_PCT_MIN as i32, settings::PREVIEW_PCT_MAX as i32) as u32;
            // A drag never lands on the old 30% default (that one is capped at 400 px).
            let pct = if pct == settings::PREVIEW_PCT_DEFAULT { pct + 1 } else { pct };
            if with(|a| std::mem::replace(&mut a.settings.preview_pct, pct) != pct).unwrap_or(false) {
                layout(hwnd);
            }
        }
        None => {}
    }
}

/// Ends a divider drag and saves the new width.
fn end_divider_drag() {
    if with(|a| {
        let was = a.col_drag.take().is_some();
        if was {
            save_settings(a);
        }
        was
    })
    .unwrap_or(false)
    {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        }
    }
}

/// The type filters shown, in order (Settings > Filter bar).
fn type_row(s: &Settings) -> Vec<Filter> {
    let row: Vec<Filter> = s.types.iter().filter(|(_, on)| *on).filter_map(|(id, _)| Filter::from_id(id)).collect();
    if row.is_empty() { vec![Filter::All] } else { row }
}

/// Labels drawn on the type buttons: (label, count text).
fn type_labels(a: &App) -> Vec<(&'static str, String)> {
    type_row(&a.settings)
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let count = if a.settings.type_counts {
                a.counts.get(i).copied().flatten().map(short_count).unwrap_or_default()
            } else {
                String::new()
            };
            (f.label(), count)
        })
        .collect()
}

/// Computes where everything goes and moves the child controls.
fn layout(hwnd: HWND) {
    let Some((edit, list, preview, show_preview, dpi, has_text, has_banner, labels, fonts, chips, cols_on, preview_pct)) = with(|a| {
        (
            a.edit,
            a.list,
            a.preview,
            preview_shown(a),
            a.dpi,
            a.shown_preview.as_ref().is_some_and(|p| p.text.is_some()),
            a.available_update.is_some() && !a.banner_dismissed,
            type_labels(a),
            (a.small_bold_font, a.tag_font, a.small_font),
            [a.date_filter.map(|i| format!("Modified: {}", DATES[i].0)), a.size_filter.map(|i| format!("Size: {}", SIZES[i].0))],
            (a.settings.show_size, a.settings.show_modified, a.settings.name_pct),
            a.settings.preview_pct,
        )
    }) else {
        return;
    };
    let (label_font, count_font, chip_font) = fonts;
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let w = rc.right;
        let h = rc.bottom;
        let pad = px(dpi, 12);

        let mut cr = ChromeRects::default();
        let mut y = 0;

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

        // Row 1: search box.
        let header_top = y;
        let search_h = px(dpi, 40);
        let r1_top = y + px(dpi, 10);
        let well_right = w - pad;
        cr.search_well = RECT { left: pad, top: r1_top, right: well_right.max(pad + px(dpi, 120)), bottom: r1_top + search_h };
        let sb = px(dpi, 28);
        let sb_y = r1_top + (search_h - sb) / 2;
        cr.settings_btn =
            RECT { left: cr.search_well.right - px(dpi, 6) - sb, top: sb_y, right: cr.search_well.right - px(dpi, 6), bottom: sb_y + sb };
        cr.clear_btn =
            RECT { left: cr.settings_btn.left - px(dpi, 4) - sb, top: sb_y, right: cr.settings_btn.left - px(dpi, 4), bottom: sb_y + sb };

        let edit_left = cr.search_well.left + px(dpi, 12);
        let edit_right = (cr.clear_btn.left - px(dpi, 6)).max(edit_left + 10);
        let edit_h = px(dpi, 22);
        let edit_top = r1_top + (search_h - edit_h) / 2;
        let _ = MoveWindow(edit, edit_left, edit_top, edit_right - edit_left, edit_h, true);

        // Row 2: type filters on the left, the Filter button on the right.
        let r2_top = cr.search_well.bottom + px(dpi, 8);
        let row2_h = px(dpi, 32);
        let fb_w = px(dpi, 9 + 14 + 5)
            + text_w(chip_font, "Filter")
            + px(dpi, 9)
            + if chips.iter().any(Option::is_some) { px(dpi, 21) } else { 0 };
        cr.filter_btn = RECT { left: w - pad - fb_w, top: r2_top + px(dpi, 1), right: w - pad, bottom: r2_top + row2_h - px(dpi, 1) };
        let track_pad = px(dpi, 3);
        let mut x = pad + track_pad;
        let limit = cr.filter_btn.left - px(dpi, 8);
        for (i, (label, count)) in labels.iter().enumerate() {
            let mut bw = px(dpi, 9) + text_w(label_font, label) + px(dpi, 9);
            if !count.is_empty() {
                bw += px(dpi, 6) + text_w(count_font, count);
            }
            if x + bw + track_pad > limit {
                break;
            }
            cr.type_btns[i] = RECT { left: x, top: r2_top + track_pad, right: x + bw, bottom: r2_top + row2_h - track_pad };
            x += bw + px(dpi, 1);
        }
        cr.type_track = RECT { left: pad, top: r2_top, right: (x - px(dpi, 1) + track_pad).max(pad), bottom: r2_top + row2_h };
        cr.toast =
            RECT { left: cr.type_track.right + px(dpi, 12), top: r2_top, right: cr.filter_btn.left - px(dpi, 10), bottom: r2_top + row2_h };
        let mut header_bottom = r2_top + row2_h + px(dpi, 10);

        // Row 3 (only with a Modified or Size filter on): its chips.
        if chips.iter().any(Option::is_some) {
            let r3_top = r2_top + row2_h + px(dpi, 8);
            let ch = px(dpi, 24);
            let mut cx = pad;
            for (i, c) in chips.iter().enumerate() {
                if let Some(text) = c {
                    let cw = px(dpi, 11) + text_w(chip_font, text) + px(dpi, 6 + 16 + 6);
                    cr.chips[i] = RECT { left: cx, top: r3_top, right: cx + cw, bottom: r3_top + ch };
                    cx += cw + px(dpi, 6);
                }
            }
            if chips.iter().all(Option::is_some) {
                let cw = px(dpi, 12) + text_w(chip_font, "Clear all");
                cr.clear_all = RECT { left: cx, top: r3_top, right: cx + cw, bottom: r3_top + ch };
            }
            header_bottom = r3_top + ch + px(dpi, 10);
        }
        cr.header = RECT { left: 0, top: header_top, right: w, bottom: header_bottom };
        y = header_bottom;

        let body_h = (h - y).max(0);
        let preview_w = if show_preview && w > px(dpi, 720) { preview_width(w, dpi, preview_pct) } else { 0 };
        let list_w = (w - preview_w).max(0);

        let col_h = px(dpi, 28);
        cr.col_header = RECT { left: 0, top: y, right: list_w, bottom: (y + col_h).min(h) };
        let list_top = cr.col_header.bottom;
        let _ = MoveWindow(list, 0, list_top, list_w, (h - list_top).max(0), true);

        // The list's client width (without its scroll bar) lines the header up with the rows.
        let mut lrc = RECT::default();
        let _ = GetClientRect(list, &mut lrc);
        send(list, LVM_SETCOLUMNWIDTH, 0, lrc.right.max(100) as isize);
        for (i, (l, r)) in row_columns(lrc.right, dpi, cols_on).into_iter().enumerate() {
            cr.cols[i] = RECT { left: l, top: y, right: r, bottom: cr.col_header.bottom };
        }

        let (sheet_open, sheet) = with(|a| (a.sheet.open, a.sheet.hwnd)).unwrap_or_default();
        if preview_w > 0 && !sheet_open {
            let _ = MoveWindow(preview, list_w, y, preview_w, body_h, true);
            let _ = ShowWindow(preview, SW_SHOWNA);
        } else {
            let _ = ShowWindow(preview, SW_HIDE);
        }
        if sheet_open {
            let _ = MoveWindow(sheet, 0, 0, w, h, true);
        }

        with(|a| a.chrome = cr);
        if sheet_open {
            let _ = InvalidateRect(Some(sheet), None, false);
        }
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
/// mouse at 1100×760 (scaled with Windows' display scale, not the zoom).
fn place_window(hwnd: HWND) {
    let Some((rect, dpi, sys_dpi)) = with(|a| (a.settings.rect, a.dpi, a.sys_dpi)) else {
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
                let (w, h) = (px(sys_dpi, 1100).min(wa.right - wa.left), px(sys_dpi, 760).min(wa.bottom - wa.top));
                (wa.left + (wa.right - wa.left - w) / 2, wa.top + (wa.bottom - wa.top - h) / 3, w, h)
            }
        };
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn show(hwnd: HWND) {
    sync_settings_from_disk(hwnd);
    start_fresh_if_set(hwnd);
    let Some(edit) = with(|a| a.edit) else { return };
    unsafe {
        let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
    }
    send(edit, EM_SETSEL, 0, -1);
}

// ---- Undo / redo -------------------------------------------------------------------------

/// What undo puts back: the search, its date/size filters and the settings. Switching type tabs
/// (All, Folders, ...) is not an undo step: it's one click to switch back, and undoing it was noise.
#[derive(Clone, PartialEq)]
struct Snap {
    settings: Settings,
    text: String,
    date: Option<usize>,
    size: Option<usize>,
}

#[derive(Default)]
struct Hist {
    undo: Vec<Snap>,
    redo: Vec<Snap>,
    cur: Option<Snap>,
    at: Option<std::time::Instant>,
}

/// Changes closer together than this are one undo step (typing, dragging a slider).
const UNDO_MERGE_MS: u128 = 700;

fn snap(a: &App) -> Snap {
    Snap { settings: Settings { rect: None, ..a.settings.clone() }, text: search_text(a.edit), date: a.date_filter, size: a.size_filter }
}

/// Notes the current state after a change, for undo.
fn track() {
    with(|a| {
        let now = snap(a);
        let h = &mut a.hist;
        let Some(cur) = h.cur.take() else {
            h.cur = Some(now);
            return;
        };
        if now == cur {
            h.cur = Some(cur);
            return;
        }
        if h.at.is_none_or(|t| t.elapsed().as_millis() > UNDO_MERGE_MS) || h.undo.is_empty() {
            h.undo.push(cur);
            if h.undo.len() > 200 {
                h.undo.remove(0);
            }
        }
        h.at = Some(std::time::Instant::now());
        h.cur = Some(now);
        h.redo.clear();
    });
}

/// Ctrl+Z / Ctrl+Y: puts back the search, filters and settings from before the last change.
fn undo_redo(hwnd: HWND, redo: bool) {
    let Some(step) = with(|a| {
        let h = &mut a.hist;
        let from = if redo { &mut h.redo } else { &mut h.undo };
        let target = from.pop()?;
        let cur = h.cur.take().unwrap_or_else(|| target.clone());
        if redo {
            h.undo.push(cur.clone())
        } else {
            h.redo.push(cur.clone())
        }
        Some((cur, target))
    })
    .flatten() else {
        flash_status(if redo { "Nothing to redo" } else { "Nothing to undo" });
        return;
    };
    let (before, target) = step;
    let Some((old, edit)) = with(|a| {
        let rect = a.settings.rect;
        let old = std::mem::replace(&mut a.settings, Settings { rect, ..target.settings.clone() });
        if a.settings != old {
            save_settings(a);
        }
        a.date_filter = target.date;
        a.size_filter = target.size;
        a.past_filling = true;
        (old, a.edit)
    }) else {
        return;
    };
    let w = wide(&target.text);
    unsafe {
        let _ = SetWindowTextW(edit, PCWSTR(w.as_ptr()));
        let _ = KillTimer(Some(hwnd), TIMER_SEARCH);
    }
    send(edit, EM_SETSEL, target.text.len(), target.text.len() as isize);
    with(|a| a.past_filling = false);
    settings_changed(hwnd, &old);
    layout(hwnd);
    start_search(hwnd);
    with(|a| {
        a.hist.cur = Some(target.clone());
        a.hist.at = None;
    });
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    sheet::redraw();
    sfx(Sfx::Undo);
    let search = before.text != target.text || before.date != target.date || before.size != target.size;
    flash_status(&format!("{} {} change", if redo { "Redid" } else { "Undid" }, if search { "search" } else { "setting" }));
}

// ---- Past searches ----------------------------------------------------------------------

fn past_path() -> Option<PathBuf> {
    settings::path().map(|p| p.with_file_name("searches.txt"))
}

fn load_past() -> Vec<String> {
    past_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| t.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Keeps the search in the box for ↑ in an empty box (the last 30, newest last).
fn remember_search() {
    let Some(text) = with(|a| search_text(a.edit)) else { return };
    let text = text.trim().to_owned();
    if text.is_empty() {
        return;
    }
    let Some(list) = with(|a| {
        a.past.retain(|p| *p != text);
        a.past.push(text);
        let n = a.past.len();
        if n > 30 {
            a.past.drain(..n - 30);
        }
        a.past_idx = None;
        a.past.clone()
    }) else {
        return;
    };
    if let Some(p) = past_path() {
        let _ = std::fs::write(p, list.join("\n") + "\n");
    }
}

/// ↑ / ↓ in the search box: walks through past searches when the box is empty (or already
/// showing one). Returns false when the key isn't for that.
fn step_past(edit: HWND, up: bool) -> bool {
    let Some(text) = with(|a| {
        let empty = search_text(a.edit).is_empty();
        if a.past.is_empty() || (a.past_idx.is_none() && !(empty && up)) {
            return None;
        }
        let n = a.past.len() as isize;
        let i = a.past_idx.map(|i| i as isize).unwrap_or(n) + if up { -1 } else { 1 };
        let i = i.max(0);
        a.past_filling = true;
        if i >= n {
            a.past_idx = None;
            Some(String::new())
        } else {
            a.past_idx = Some(i as usize);
            Some(a.past[i as usize].clone())
        }
    })
    .flatten() else {
        return false;
    };
    let w = wide(&text);
    unsafe {
        let _ = SetWindowTextW(edit, PCWSTR(w.as_ptr()));
    }
    send(edit, EM_SETSEL, text.len(), text.len() as isize);
    with(|a| a.past_filling = false);
    sfx(Sfx::Tick);
    true
}

/// Plays a sound if Sounds is on (and for hovering, if that is on too).
fn sfx(s: Sfx) {
    if let Some((on, vol)) = with(|a| (a.settings.sound && (s != Sfx::Hover || a.settings.sound_hover), a.settings.volume))
        && on
    {
        sound::play(s, vol);
    }
}

/// "Start fresh": an empty search box and no filters, except the type filter while
/// "Keep the last type filter" still holds.
fn start_fresh_if_set(hwnd: HWND) {
    let Some((edit, changed)) = with(|a| {
        let gone = a.hidden_at.take()?;
        if !a.settings.start_fresh || unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return None;
        }
        let keep = match a.settings.keep_filter {
            KeepFilter::Off => false,
            KeepFilter::Always => true,
            KeepFilter::Minutes(m) => gone.elapsed().as_secs() < m as u64 * 60,
        };
        if !keep {
            a.filter = Filter::All;
        }
        a.date_filter = None;
        a.size_filter = None;
        Some((a.edit, true))
    })
    .flatten() else {
        return;
    };
    if changed {
        unsafe {
            let _ = SetWindowTextW(edit, PCWSTR::null());
        }
        layout(hwnd);
        start_search(hwnd);
    }
}

fn hide(hwnd: HWND) {
    // A shortcut being recorded: stop, so the open/close shortcut (off while recording) is back on.
    sheet::end_edit(hwnd);
    remember_rect(hwnd);
    with(|a| {
        a.hidden_at = Some(std::time::Instant::now());
        a.open_pending = None;
    });
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Writes the settings file. If that fails, the settings stay as they are in the window (and
/// are written again with the next change) and the status line says so.
fn save_settings(a: &mut App) {
    let was = a.settings_error.take();
    match a.settings.save() {
        Ok(t) => a.settings_mtime = Some(t),
        Err(e) => {
            // In the status line, and as a row with "Try again" at the top of Settings (which
            // covers the status line while it's open).
            a.toast = Some(format!("Couldn't save your settings ({e}). They'll be saved with your next change."));
            a.settings_error = Some(e);
            unsafe {
                let _ = InvalidateRect(Some(a.hwnd), Some(&a.chrome.toast), false);
                SetTimer(Some(a.hwnd), TIMER_TOAST, 3 * TOAST_MS, None);
            }
        }
    }
    if was != a.settings_error && a.sheet.open {
        unsafe {
            let _ = InvalidateRect(Some(a.sheet.hwnd), None, false);
        }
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
                save_settings(a);
            });
        }
    }
}

/// If `window.ini` was edited externally (e.g. via "Edit settings…"), reload it, re-register
/// the global hotkey if needed, and update the preview layout so later saves don't clobber edits.
fn sync_settings_from_disk(hwnd: HWND) {
    let mtime = Settings::mtime();
    let old = with(|a| {
        if mtime.is_none() || mtime == a.settings_mtime {
            return None;
        }
        let mut fresh = Settings::load();
        fresh.rect = a.settings.rect;
        a.settings_mtime = mtime;
        Some(std::mem::replace(&mut a.settings, fresh))
    })
    .flatten();
    if let Some(old) = old {
        settings_changed(hwnd, &old);
    }
}

/// Re-reads the frame after a switch between One bar and Title bar.
fn apply_frame(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    }
    layout(hwnd);
}

/// Sizes everything from the monitor DPI times the zoom: fonts, rows, layout.
fn rescale(hwnd: HWND) {
    let old = with(|a| {
        a.dpi = (a.sys_dpi * a.settings.zoom / 100).max(48);
        let f = make_fonts(a.dpi);
        let old = [
            std::mem::replace(&mut a.font, f.regular),
            std::mem::replace(&mut a.semi_font, f.semi),
            std::mem::replace(&mut a.big_font, f.big),
            std::mem::replace(&mut a.bold_font, f.bold),
            std::mem::replace(&mut a.small_font, f.small),
            std::mem::replace(&mut a.small_bold_font, f.small_bold),
            std::mem::replace(&mut a.mono_font, f.mono),
            std::mem::replace(&mut a.row_font, f.row),
            std::mem::replace(&mut a.row_bold_font, f.row_bold),
            std::mem::replace(&mut a.tag_font, f.tag),
            std::mem::replace(&mut a.icon_font, f.icon),
            std::mem::replace(&mut a.icon_small_font, f.icon_small),
        ];
        (old, a.list)
    });
    let Some((old, list)) = old else { return };
    apply_fonts();
    for o in old {
        unsafe {
            let _ = DeleteObject(o.into());
        }
    }
    // An owner-drawn list measures its rows once; a fake resize makes it ask again.
    unsafe {
        let mut rc = RECT::default();
        let _ = GetWindowRect(list, &mut rc);
        let wp = WINDOWPOS {
            hwnd: list,
            cx: rc.right - rc.left,
            cy: rc.bottom - rc.top,
            flags: SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOOWNERZORDER | SWP_NOZORDER,
            ..Default::default()
        };
        send(list, WM_WINDOWPOSCHANGED, 0, &wp as *const _ as isize);
        let _ = InvalidateRect(Some(list), None, true);
    }
    layout(hwnd);
}

/// Ctrl+plus / Ctrl+minus / Ctrl+0 / Ctrl+wheel: `step` 10 % steps bigger or smaller, or back to the
/// default size with 0. Ctrl+Z undoes it like any other setting.
fn zoom(hwnd: HWND, step: i32) {
    let Some(z) = with(|a| {
        let z = if step == 0 {
            settings::ZOOM_DEFAULT
        } else {
            (a.settings.zoom as i32 + step * 10).clamp(settings::ZOOM_MIN as i32, settings::ZOOM_MAX as i32) as u32
        };
        if z == a.settings.zoom {
            return None;
        }
        a.settings.zoom = z;
        save_settings(a);
        Some(z)
    })
    .flatten() else {
        return;
    };
    rescale(hwnd);
    track();
    flash_status(&format!("Size {z}%"));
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

/// A Segoe Fluent Icons glyph centered in `rc`.
unsafe fn draw_glyph(hdc: HDC, glyph: char, rc: RECT, font: HFONT, color: COLORREF) {
    unsafe { draw_label(hdc, &glyph.to_string(), rc, font, color, DT_CENTER | DT_VCENTER) }
}

const GLYPH_SETTINGS: char = '\u{E713}';
const GLYPH_FILTER: char = '\u{E71C}';
const GLYPH_CLEAR: char = '\u{E894}';

unsafe fn paint_chrome(hwnd: HWND, hdc: HDC) {
    let snap = with(|a| {
        let has_text = !search_text(a.edit).is_empty();
        (
            a.dpi,
            a.chrome,
            a.filter,
            a.sort,
            a.edit_focused,
            a.hover_hit,
            a.available_update.filter(|_| !a.banner_dismissed),
            has_text,
            status_text(a),
            (type_labels(a), type_row(&a.settings)),
            [a.date_filter.map(|i| format!("Modified: {}", DATES[i].0)), a.size_filter.map(|i| format!("Size: {}", SIZES[i].0))],
            (a.small_font, a.small_bold_font, a.tag_font, a.icon_font, a.icon_small_font),
        )
    });
    let Some((dpi, cr, filter, sort, edit_focused, hover, banner_ver, has_text, status, (labels, row), chips, fonts)) = snap else {
        return;
    };
    let (small_font, small_bold_font, tag_font, icon_font, icon_small_font) = fonts;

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
        theme::fill_rect_color(mem, &client, theme::p().bg_chrome);
        let hov = |h: Hit| hover == Some(h);

        if let Some(v) = banner_ver {
            theme::fill_rect_color(mem, &cr.banner, theme::p().banner_bg);
            let div = RECT { left: 0, top: cr.banner.bottom - 1, right: cw, bottom: cr.banner.bottom };
            theme::fill_rect_color(mem, &div, theme::p().banner_div);
            let msg_rc =
                RECT { left: px(dpi, 14), top: cr.banner.top, right: cr.banner_install.left - px(dpi, 8), bottom: cr.banner.bottom };
            draw_label(
                mem,
                &format!("Quick Search v{v} is ready to install."),
                msg_rc,
                small_bold_font,
                theme::p().text_primary,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            let inst_bg = if hov(Hit::BannerInstall) { theme::p().accent_hover } else { theme::p().accent };
            theme::fill_round_rect(mem, &cr.banner_install, px(dpi, 7), inst_bg, None);
            draw_label(mem, "Install update", cr.banner_install, small_bold_font, theme::p().accent_fg, DT_CENTER | DT_VCENTER);
            let later_bg = if hov(Hit::BannerLater) { theme::p().bg_active } else { theme::p().bg_elev };
            theme::fill_round_rect(mem, &cr.banner_later, px(dpi, 7), later_bg, None);
            draw_label(mem, "Later", cr.banner_later, small_font, theme::p().text_primary, DT_CENTER | DT_VCENTER);
        }

        // Search box
        let border = if edit_focused { theme::p().accent } else { theme::p().input_border };
        theme::fill_round_rect(mem, &cr.search_well, px(dpi, 9), theme::p().bg_canvas, Some(border));
        if has_text {
            if hov(Hit::Clear) {
                theme::fill_round_rect(mem, &cr.clear_btn, px(dpi, 7), theme::p().bg_elev, None);
            }
            draw_glyph(
                mem,
                GLYPH_CLEAR,
                cr.clear_btn,
                icon_small_font,
                if hov(Hit::Clear) { theme::p().text_primary } else { theme::p().text_muted },
            );
        }
        let sbg = if hov(Hit::Settings) { theme::p().bg_active } else { theme::p().bg_elev };
        theme::fill_round_rect(mem, &cr.settings_btn, px(dpi, 7), sbg, None);
        draw_glyph(
            mem,
            GLYPH_SETTINGS,
            cr.settings_btn,
            icon_font,
            if hov(Hit::Settings) { theme::p().text_primary } else { theme::p().text_secondary },
        );

        // Type filters
        theme::fill_round_rect(mem, &cr.type_track, px(dpi, 9), theme::p().bg_canvas, None);
        for (i, (label, count)) in labels.iter().enumerate() {
            let r = cr.type_btns[i];
            if r.right <= r.left {
                continue;
            }
            let active = row.get(i) == Some(&filter);
            let (fg, cfg) = if active {
                theme::fill_round_rect(mem, &r, px(dpi, 7), theme::p().accent, None);
                (theme::p().accent_fg, theme::p().accent_fg)
            } else if hov(Hit::Type(i)) {
                theme::fill_round_rect(mem, &r, px(dpi, 7), theme::p().bg_elev, None);
                (theme::p().text_primary, theme::p().text_faint)
            } else {
                (theme::p().text_secondary, theme::p().text_faint)
            };
            let lrc = RECT { left: r.left + px(dpi, 9), top: r.top, right: r.right, bottom: r.bottom };
            draw_label(mem, label, lrc, if active { small_bold_font } else { small_font }, fg, DT_LEFT | DT_VCENTER);
            if !count.is_empty() {
                let crc = RECT { left: r.left, top: r.top, right: r.right - px(dpi, 9), bottom: r.bottom };
                draw_label(mem, count, crc, tag_font, cfg, DT_RIGHT | DT_VCENTER);
            }
        }

        // Filter button: funnel, "Filter", and how many extra filters are on.
        let on = chips.iter().filter(|c| c.is_some()).count();
        if hov(Hit::FilterBtn) {
            theme::fill_round_rect(mem, &cr.filter_btn, px(dpi, 7), theme::p().bg_elev, None);
        }
        let ffg = if on > 0 {
            theme::p().accent_text
        } else if hov(Hit::FilterBtn) {
            theme::p().text_primary
        } else {
            theme::p().text_muted
        };
        let fb = cr.filter_btn;
        let icon_rc = RECT { left: fb.left + px(dpi, 9), top: fb.top, right: fb.left + px(dpi, 9 + 14), bottom: fb.bottom };
        draw_glyph(mem, GLYPH_FILTER, icon_rc, icon_font, ffg);
        let label_rc = RECT { left: icon_rc.right + px(dpi, 5), top: fb.top, right: fb.right, bottom: fb.bottom };
        draw_label(mem, "Filter", label_rc, small_font, ffg, DT_LEFT | DT_VCENTER);
        if on > 0 {
            let d = px(dpi, 16);
            let bx = fb.right - px(dpi, 9) - d;
            let by = (fb.top + fb.bottom - d) / 2;
            let badge = RECT { left: bx, top: by, right: bx + d, bottom: by + d };
            theme::fill_round_rect(mem, &badge, d, theme::p().accent, None);
            draw_label(mem, &on.to_string(), badge, tag_font, theme::p().accent_fg, DT_CENTER | DT_VCENTER);
        }

        // Toast / status, right of the type filters
        draw_label(mem, &status, cr.toast, small_font, theme::p().text_muted, DT_RIGHT | DT_VCENTER | DT_END_ELLIPSIS);

        // Chips row
        for (i, c) in chips.iter().enumerate() {
            let Some(text) = c else { continue };
            let r = cr.chips[i];
            theme::fill_round_rect(mem, &r, r.bottom - r.top, theme::p().accent_soft, None);
            let trc = RECT { left: r.left + px(dpi, 11), top: r.top, right: r.right, bottom: r.bottom };
            draw_label(mem, text, trc, small_font, theme::p().accent_text, DT_LEFT | DT_VCENTER);
            let d = px(dpi, 16);
            let xr = RECT {
                left: r.right - px(dpi, 6) - d,
                top: (r.top + r.bottom - d) / 2,
                right: r.right - px(dpi, 6),
                bottom: (r.top + r.bottom + d) / 2,
            };
            let xfg = if hov(Hit::Chip(i)) {
                theme::fill_round_rect(mem, &xr, d, theme::p().accent, None);
                theme::p().accent_fg
            } else {
                theme::p().accent_text
            };
            draw_glyph(mem, GLYPH_CLEAR, xr, icon_small_font, xfg);
        }
        if cr.clear_all.right > cr.clear_all.left {
            if hov(Hit::ClearAll) {
                theme::fill_round_rect(mem, &cr.clear_all, px(dpi, 6), theme::p().bg_elev, None);
            }
            let fg = if hov(Hit::ClearAll) { theme::p().text_primary } else { theme::p().text_muted };
            draw_label(mem, "Clear all", cr.clear_all, small_font, fg, DT_CENTER | DT_VCENTER);
        }

        let hdiv = RECT { left: 0, top: cr.header.bottom - 1, right: cw, bottom: cr.header.bottom };
        theme::fill_rect_color(mem, &hdiv, theme::p().divider);

        // Column header
        theme::fill_rect_color(mem, &cr.col_header, theme::p().bg_card);
        let cdiv = RECT { left: 0, top: cr.col_header.bottom - 1, right: cr.col_header.right, bottom: cr.col_header.bottom };
        theme::fill_rect_color(mem, &cdiv, theme::p().divider);
        let heads: [(&str, Sort, Sort); 4] = [
            ("Name", Sort::NameAsc, Sort::NameDesc),
            ("Folder", Sort::PathAsc, Sort::PathDesc),
            ("Size", Sort::SizeAsc, Sort::SizeDesc),
            ("Modified", Sort::ModifiedAsc, Sort::ModifiedDesc),
        ];
        // The Name|Folder divider: drag it to give the folder path more room.
        if cr.cols[1].right > cr.cols[1].left {
            let x = (cr.cols[0].right + cr.cols[1].left) / 2;
            let dragging = with(|a| a.col_drag == Some(ColDrag::Name)).unwrap_or(false);
            let inset = if dragging { 0 } else { px(dpi, 7) };
            let line = RECT {
                left: x - if dragging { 1 } else { 0 },
                top: cr.col_header.top + inset,
                right: x + 1,
                bottom: cr.col_header.bottom - 1 - inset,
            };
            theme::fill_rect_color(mem, &line, if dragging { theme::p().accent } else { theme::p().divider });
        }
        for (i, (name, up, down)) in heads.iter().enumerate() {
            let text = if sort == *up {
                format!("{name} ▲")
            } else if sort == *down {
                format!("{name} ▼")
            } else {
                (*name).to_owned()
            };
            let fg = if hov(Hit::Col(i)) || sort == *up || sort == *down { theme::p().text_primary } else { theme::p().text_muted };
            if cr.cols[i].right <= cr.cols[i].left {
                continue;
            }
            let align = if i >= 2 { DT_RIGHT } else { DT_LEFT };
            let mut rc = cr.cols[i];
            rc.bottom -= 1;
            draw_label(mem, &text, rc, small_bold_font, fg, align | DT_VCENTER);
        }

        let _ = BitBlt(hdc, 0, 0, cw, ch, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
}

fn hit_test_chrome(pt: POINT) -> Option<Hit> {
    with(|a| {
        let cr = a.chrome;
        let has_banner = a.available_update.is_some() && !a.banner_dismissed;
        let has_text = !search_text(a.edit).is_empty();
        let mut hits: Vec<(Hit, RECT)> = Vec::with_capacity(24);
        if has_banner {
            hits.push((Hit::BannerInstall, cr.banner_install));
            hits.push((Hit::BannerLater, cr.banner_later));
        }
        if has_text {
            hits.push((Hit::Clear, cr.clear_btn));
        }
        hits.push((Hit::Settings, cr.settings_btn));
        hits.extend(cr.type_btns.iter().enumerate().map(|(i, r)| (Hit::Type(i), *r)));
        hits.push((Hit::FilterBtn, cr.filter_btn));
        // A chip's hit area is its ✕.
        for (i, r) in cr.chips.iter().enumerate() {
            let d = px(a.dpi, 16) + px(a.dpi, 6);
            hits.push((Hit::Chip(i), RECT { left: r.right - d - px(a.dpi, 2), ..*r }));
        }
        hits.push((Hit::ClearAll, cr.clear_all));
        hits.extend(cr.cols.iter().enumerate().map(|(i, r)| (Hit::Col(i), *r)));
        hits.into_iter().find(|(_, r)| r.right > r.left && pt_in_rect(r, pt)).map(|(h, _)| h)
    })
    .flatten()
}

fn handle_chrome_click(hwnd: HWND, hit: Hit) {
    sfx(match hit {
        Hit::Type(_) => Sfx::Tab,
        Hit::Clear | Hit::Chip(_) | Hit::ClearAll => Sfx::Del,
        _ => Sfx::Click,
    });
    match hit {
        Hit::Clear => {
            if let Some(edit) = with(|a| a.edit) {
                unsafe {
                    let _ = SetWindowTextW(edit, PCWSTR::null());
                    let _ = SetFocus(Some(edit));
                }
            }
        }
        Hit::Settings => open_settings(hwnd),
        Hit::Type(i) => set_type_filter(hwnd, i),
        Hit::FilterBtn => filter_menu(hwnd),
        Hit::Chip(i) => {
            with(|a| {
                if i == 0 {
                    a.date_filter = None;
                } else {
                    a.size_filter = None;
                }
            });
            filters_changed(hwnd);
        }
        Hit::ClearAll => {
            with(|a| {
                a.date_filter = None;
                a.size_filter = None;
            });
            filters_changed(hwnd);
        }
        Hit::Col(c) => column_click(c),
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

fn set_type_filter(hwnd: HWND, i: usize) {
    let Some(f) = with(|a| type_row(&a.settings).get(i).copied()).flatten() else { return };
    with(|a| a.filter = f);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    start_search(hwnd);
}

/// Alt+← / Alt+→: the type filter `by` places left or right of the current one, wrapping.
fn step_type_filter(hwnd: HWND, by: isize) {
    let Some((n, cur)) = with(|a| {
        let row = type_row(&a.settings);
        (row.len(), row.iter().position(|f| *f == a.filter))
    }) else {
        return;
    };
    if n == 0 {
        return;
    }
    let next = match cur {
        Some(i) => (i as isize + by).rem_euclid(n as isize) as usize,
        None => 0,
    };
    sfx(Sfx::Tab);
    set_type_filter(hwnd, next);
}

/// A Modified or Size filter was added or removed: the chip row may appear or go.
fn filters_changed(hwnd: HWND) {
    layout(hwnd);
    start_search(hwnd);
}

/// The Filter button's menu: Modified and Size choices; picking the ticked one turns it off.
fn filter_menu(hwnd: HWND) {
    let Some((rc, date, size)) = with(|a| (a.chrome.filter_btn, a.date_filter, a.size_filter)) else { return };
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
            let t = wide(text);
            let _ = AppendMenuW(menu, flags, id, PCWSTR(t.as_ptr()));
        };
        add(0, "Modified", MF_STRING | MF_GRAYED);
        for (i, (label, _)) in DATES.iter().enumerate() {
            add(CMD_DATE + i, label, MF_STRING | if date == Some(i) { MF_CHECKED } else { MF_UNCHECKED });
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(0, "Size", MF_STRING | MF_GRAYED);
        for (i, (label, _)) in SIZES.iter().enumerate() {
            add(CMD_SIZE + i, label, MF_STRING | if size == Some(i) { MF_CHECKED } else { MF_UNCHECKED });
        }
        let mut pt = POINT { x: rc.right, y: rc.bottom + 4 };
        let _ = ClientToScreen(hwnd, &mut pt);
        let picked =
            TrackPopupMenuEx(menu, (TPM_RIGHTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY).0, pt.x, pt.y, hwnd, None).0 as usize;
        let _ = DestroyMenu(menu);
        let changed = with(|a| match picked {
            p if (CMD_DATE..CMD_DATE + DATES.len()).contains(&p) => {
                let i = p - CMD_DATE;
                a.date_filter = if a.date_filter == Some(i) { None } else { Some(i) };
                true
            }
            p if (CMD_SIZE..CMD_SIZE + SIZES.len()).contains(&p) => {
                let i = p - CMD_SIZE;
                a.size_filter = if a.size_filter == Some(i) { None } else { Some(i) };
                true
            }
            _ => false,
        })
        .unwrap_or(false);
        if changed {
            filters_changed(hwnd);
        }
    }
}

/// ⚙ / Ctrl+, / the tray's Settings: open (or close) the Settings screen.
fn open_settings(hwnd: HWND) {
    sync_settings_from_disk(hwnd);
    // Enter pressed just before: the results it would open are behind Settings now.
    with(|a| a.open_pending = None);
    let open = with(|a| a.sheet.open).unwrap_or(false);
    sheet::set_open(hwnd, !open);
}

/// Colours from the Theme and Accent settings: the palette, the title bar, menus, the list.
fn apply_theme(hwnd: HWND) {
    let Some((theme_set, accent, list, preview_text)) = with(|a| (a.settings.theme, a.settings.accent.clone(), a.list, a.preview_text))
    else {
        return;
    };
    let dark = match theme_set {
        settings::Theme::Dark => true,
        settings::Theme::Light => false,
        settings::Theme::System => !theme::windows_uses_light(),
    };
    theme::set_palette(theme::Palette::new(dark, sheet::accent_color(&accent)));
    let p = theme::p();
    unsafe {
        theme::apply_dark_titlebar(hwnd);
        theme::use_dark_menus(dark);
        let scroll_theme = if dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
        let _ = SetWindowTheme(list, scroll_theme, PCWSTR::null());
        let _ = SetWindowTheme(preview_text, scroll_theme, PCWSTR::null());
    }
    send(list, LVM_SETBKCOLOR, 0, p.bg_card.0 as isize);
    send(list, LVM_SETTEXTBKCOLOR, 0, p.bg_card.0 as isize);
    send(list, LVM_SETTEXTCOLOR, 0, p.text_primary.0 as isize);
    with(|a| unsafe {
        for (b, c) in [
            (&mut a.brush_canvas, p.bg_canvas),
            (&mut a.brush_chrome, p.bg_chrome),
            (&mut a.brush_panel, p.bg_panel),
            (&mut a.brush_card, p.bg_card),
        ] {
            if !b.0.is_null() {
                let _ = DeleteObject((*b).into());
            }
            *b = CreateSolidBrush(c);
        }
    });
    redraw_all(hwnd);
}

/// Repaints the window and every child.
fn redraw_all(hwnd: HWND) {
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::RedrawWindow(
            Some(hwnd),
            None,
            None,
            windows::Win32::Graphics::Gdi::RDW_INVALIDATE
                | windows::Win32::Graphics::Gdi::RDW_ERASE
                | windows::Win32::Graphics::Gdi::RDW_ALLCHILDREN
                | windows::Win32::Graphics::Gdi::RDW_FRAME,
        );
    }
}

/// Applies what differs between `old` and the current settings (from the Settings screen
/// or a hand-edited `window.ini`).
fn settings_changed(hwnd: HWND, old: &Settings) {
    let Some(new) = with(|a| {
        if a.settings.preview != old.preview {
            a.pv_open = a.settings.preview == PreviewMode::Always;
        }
        a.settings.clone()
    }) else {
        return;
    };
    if new == *old {
        return;
    }
    if !old.hotkey.eq_ignore_ascii_case(&new.hotkey) {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
        }
        register_hotkey(hwnd);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &tray_data(hwnd));
        }
    }
    if old.theme != new.theme || old.accent != new.accent {
        apply_theme(hwnd);
    }
    if old.zoom != new.zoom || old.compact != new.compact {
        rescale(hwnd);
    } else {
        layout(hwnd);
        if let Some(list) = with(|a| a.list) {
            unsafe {
                let _ = InvalidateRect(Some(list), None, false);
            }
        }
    }
    if old.preview != new.preview {
        request_preview();
    }
    track();
    if old.types != new.types {
        with(|a| {
            if !type_row(&a.settings).contains(&a.filter) {
                a.filter = Filter::All;
            }
        });
    }
    if old.types != new.types
        || old.type_counts != new.type_counts
        || old.fuzzy != new.fuzzy
        || old.hidden != new.hidden
        || old.excludes() != new.excludes()
    {
        start_search(hwnd);
    }
}

// ---- Owner-drawn virtual list rows -------------------------------------------------------

unsafe fn draw_list_row(dis: &DRAWITEMSTRUCT) {
    let row = dis.itemID as usize;
    let rc = dis.rcItem;
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return;
    }
    let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let now = fmt::to_filetime(std::time::SystemTime::now());
    let data = with(|a| {
        let r = a.rows.get(row)?;
        let path = quicksearch_proto::wtf8::to_string_lossy(&r.path).into_owned();
        let is_dir = r.is_dir;
        let (name, folder) = fmt::split_path(&path);
        let name = name.to_owned();
        let folder = folder.to_owned();
        let size = r.size.filter(|_| !is_dir).map(fmt::size).unwrap_or_default();
        let modified = r.modified.map(|m| fmt::age(m, now)).unwrap_or_default();
        let icon = icon_index(a, &name, is_dir);
        let recent = row < a.pinned && !a.recent;
        Some((
            a.dpi,
            a.sys_images,
            (a.row_font, a.row_bold_font, a.tag_font),
            a.match_terms.clone(),
            (name, folder, size, modified),
            icon,
            recent,
            a.hovered_row == Some(row),
            a.settings.striped && row % 2 == 1,
            (a.settings.show_size, a.settings.show_modified, a.settings.name_pct),
        ))
    })
    .flatten();
    let Some((dpi, sys_images, fonts, terms, texts, icon, recent, hovered, striped, cols_on)) = data else {
        unsafe { theme::fill_rect_color(dis.hDC, &rc, theme::p().bg_card) };
        return;
    };
    let (row_font, row_bold, tag_font) = fonts;
    let (name, folder, size, modified) = texts;

    unsafe {
        let mem = CreateCompatibleDC(Some(dis.hDC));
        let bmp = CreateCompatibleBitmap(dis.hDC, w, h);
        let old_bmp = SelectObject(mem, bmp.into());
        let local = RECT { left: 0, top: 0, right: w, bottom: h };
        let bg = if selected {
            theme::p().bg_active
        } else if hovered {
            theme::p().bg_elev
        } else if striped {
            theme::p().bg_zebra
        } else {
            theme::p().bg_card
        };
        theme::fill_rect_color(mem, &local, bg);
        if selected {
            let bar = RECT { left: 0, top: 0, right: px(dpi, 2), bottom: h };
            theme::fill_rect_color(mem, &bar, theme::p().accent);
        }

        let cols = row_columns(w, dpi, cols_on);
        // Name: icon, highlighted name, Recent tag
        let (nl, nr) = cols[0];
        let (mut iw, mut ih) = (16, 16);
        if sys_images.0 != 0 {
            let _ = ImageList_GetIconSize(sys_images, Some(&mut iw), Some(&mut ih));
            let _ = ImageList_Draw(sys_images, icon, mem, nl, (h - ih) / 2, ILD_TRANSPARENT);
        }
        let text_left = nl + iw + px(dpi, 7);
        let tag_w = if recent { text_w(tag_font, "Recent") + px(dpi, 12) } else { 0 };
        let name_right = if recent { (nr - tag_w - px(dpi, 7)).max(text_left) } else { nr };
        // Text-high rects, so a match's highlight hugs the text instead of filling the row.
        let th = px(dpi, 18);
        let (tt, tb) = ((h - th) / 2, (h + th) / 2);
        let name_rc = RECT { left: text_left, top: tt, right: name_right, bottom: tb };
        let end_x = theme::draw_highlighted_text(mem, &name, &terms, name_rc, row_font, row_bold, theme::p().text_primary);
        if recent {
            let th = px(dpi, 16);
            let tx = end_x + px(dpi, 7);
            let tag = RECT { left: tx, top: (h - th) / 2, right: tx + tag_w, bottom: (h + th) / 2 };
            theme::fill_round_rect(mem, &tag, px(dpi, 6), if selected { theme::p().bg_canvas } else { theme::p().bg_elev }, None);
            draw_label(mem, "Recent", tag, tag_font, theme::p().text_muted, DT_CENTER | DT_VCENTER);
        }
        // Folder
        let (fl, fr) = cols[1];
        let folder_rc = RECT { left: fl, top: tt, right: fr, bottom: tb };
        draw_label(mem, &folder, folder_rc, row_font, theme::p().text_muted, DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS | DT_END_ELLIPSIS);
        // Size, Modified
        let (sl, sr) = cols[2];
        draw_label(mem, &size, RECT { left: sl, top: 0, right: sr, bottom: h }, row_font, theme::p().text_secondary, DT_RIGHT | DT_VCENTER);
        let (ml, mr) = cols[3];
        draw_label(mem, &modified, RECT { left: ml, top: 0, right: mr, bottom: h }, row_font, theme::p().text_muted, DT_RIGHT | DT_VCENTER);

        let _ = BitBlt(dis.hDC, rc.left, rc.top, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
    maybe_load_more(row);
}

/// Which column of the list is at list-client `x` (0 Name, 1 Folder, 2 Size, 3 Modified).
fn column_at(x: i32) -> Option<usize> {
    let (list, dpi, cols_on) = with(|a| (a.list, a.dpi, (a.settings.show_size, a.settings.show_modified, a.settings.name_pct)))?;
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(list, &mut rc);
    }
    row_columns(rc.right, dpi, cols_on).iter().position(|&(l, r)| x >= l && x < r)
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

/// Registers the hotkey from the settings, or `Alt+Space` / `Ctrl+Alt+F` / `Ctrl+Alt+Space` if that one is taken.
fn register_hotkey(hwnd: HWND) {
    let wanted = with(|a| a.settings.hotkey.clone()).unwrap_or_default();
    for key in [wanted.as_str(), "Alt+Space", "Ctrl+Alt+F", "Ctrl+Alt+Space"] {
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
        let auto = wide("Open when your PC starts");
        let settings_label = wide("Settings");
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
            Ok(Some(_)) => {
                if manual {
                    msg_box(hwnd, &format!("You're on the latest version (v{}).", updater::current()), MB_OK | MB_ICONINFORMATION);
                }
            }
            Ok(None) => {
                if manual {
                    msg_box(hwnd, "No version of Quick Search is published yet.", MB_OK | MB_ICONINFORMATION);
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

/// The search text for the box plus the Modified / Size filters plus `clause` (a type filter).
fn combine(parts: &[&str]) -> String {
    parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Search terms that leave out hidden and system files (unless included) and the
/// "Never show results from" folders: `!"\node_modules\"` hides everything inside one.
/// A `hidden:` or `!hidden:` typed in the box (`typed_hidden`) wins over the setting.
fn hide_clause(s: &Settings, typed_hidden: bool) -> String {
    let mut out = Vec::new();
    if !s.hidden && !typed_hidden {
        out.push("!hidden:".to_owned());
    }
    for n in actions::exclude_needles(&s.excludes()) {
        out.push(format!("!\"{n}\""));
    }
    out.join(" ")
}

/// Starts a search for what's in the box and the filters (or the recent list if all are empty).
fn start_search(hwnd: HWND) {
    let Some(edit) = with(|a| a.edit) else { return };
    track();
    let raw_text = search_text(edit);
    // A half-typed "phrase is searched as if closed, so the filters added below stay filters.
    let typed = actions::close_quote(&raw_text);
    with(|a| {
        a.generation += 1;
        a.loading_more = false;
        a.search_due = false;
        a.open_pending = None;
        a.match_terms = theme::extract_match_terms(&raw_text);
        let date = a.date_filter.map(|i| DATES[i].1).unwrap_or("");
        let size = a.size_filter.map(|i| SIZES[i].1).unwrap_or("");
        let base = combine(&[&typed, date, size]);
        let text = combine(&[&base, a.filter.query_clause()]);
        if text.is_empty() {
            a.counts.clear();
            let hide = worker::RecentFilter { hidden: a.settings.hidden, excludes: actions::exclude_needles(&a.settings.excludes()) };
            a.worker.send(Job::Recent { generation: a.generation, hide });
        } else {
            let hide = hide_clause(&a.settings, actions::mentions_hidden(&raw_text));
            let counts = if a.settings.type_counts && !base.is_empty() {
                Some(quicksearch_proto::CountsRequest {
                    base: combine(&[&base, &hide]),
                    options: QueryOptions { count_only: true, fuzzy: true, ..Default::default() },
                    types: type_row(&a.settings).iter().map(|f| f.query_clause().to_owned()).collect(),
                })
            } else {
                a.counts.clear();
                None
            };
            a.req = QueryRequest {
                text: combine(&[&text, &hide]),
                offset: 0,
                max: worker::PAGE,
                sort: a.sort,
                options: QueryOptions { fuzzy: a.settings.fuzzy, ..Default::default() },
                fields: worker::FIELDS,
            };
            a.worker.send(Job::Query { generation: a.generation, req: a.req.clone(), counts });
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
    if let Some(counts) = b.counts {
        if let Some(hwnd) = with(|a| {
            if b.generation != a.generation {
                return None;
            }
            // Counts are exact matches only: with every count 0 but rows shown, the rows are
            // all close (typo) matches, and "All 0" over them would look broken. Show no counts.
            let only_close = !a.rows.is_empty() && counts.iter().all(|c| *c == Some(0));
            a.counts = if only_close { Vec::new() } else { counts };
            Some(a.hwnd)
        })
        .flatten()
        {
            layout(hwnd);
        }
        return;
    }
    let Some(update) = with(|a| {
        if b.generation != a.generation {
            return None;
        }
        a.error = b.error.clone();
        if b.error.is_some() && !b.recent && !b.append {
            // The rows on screen are from an older search: drop them so nothing acts on them,
            // and the empty list shows the error.
            a.open_pending = None;
            a.loaded_generation = b.generation;
            a.rows.clear();
            a.pinned = 0;
            a.fetched = 0;
            a.total = 0;
            a.recent = false;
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
    let pending = if append {
        None
    } else {
        with(|a| {
            let visible = unsafe { IsWindowVisible(a.hwnd) }.as_bool();
            if a.loaded_generation == a.generation { actions::take_pending(&mut a.open_pending, a.generation, visible, n) } else { None }
        })
        .flatten()
    };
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
    if let Some(in_folder) = pending {
        open_selected(in_folder);
    }
}

/// The short message right of the type filters: a toast, a download, or an error while rows
/// are still shown (an empty list shows its error itself).
fn status_text(a: &App) -> String {
    if let Some(t) = &a.toast {
        return t.clone();
    }
    if let UpdateState::Downloading(v) = a.update_state {
        return format!("Downloading Quick Search v{v}…");
    }
    match &a.error {
        Some(e) if !a.rows.is_empty() => e.clone(),
        _ => String::new(),
    }
}

/// What the empty list says.
fn empty_text(a: &App) -> String {
    if let Some(e) = &a.error {
        return e.clone();
    }
    if a.recent { "Files you open from here show up here".into() } else { "No matches".into() }
}

fn update_status() {
    if let Some((hwnd, toast, list)) = with(|a| (a.hwnd, a.chrome.toast, a.list)) {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), Some(&toast), false);
            let _ = InvalidateRect(Some(list), None, false);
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

/// Whether the rows on screen are this search's (not an older one's still showing while it loads).
fn rows_current() -> bool {
    with(|a| actions::rows_current(a.generation, a.loaded_generation, a.search_due)).unwrap_or(false)
}

/// The paths of `rows`, the one way every action gets them. Empty while the rows on screen are
/// from an older search, so nothing opens, moves or deletes a file from a stale list.
fn paths_of(rows: &[usize]) -> Vec<Vec<u8>> {
    if rows.is_empty() {
        return Vec::new();
    }
    if !rows_current() {
        flash_status("Still searching…");
        return Vec::new();
    }
    with(|a| rows.iter().filter_map(|&i| a.rows.get(i).map(|r| r.path.clone())).collect()).unwrap_or_default()
}

/// Enter: open the selected items (at most 10). Ctrl+Enter: show them in their folder.
fn open_selected(in_folder: bool) {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    // The shown rows (and any row picked among them) are from an older search: open this
    // search's top result once it's in instead.
    if !rows_current() {
        if with(|a| a.search_due).unwrap_or(false) {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SEARCH);
            }
            start_search(hwnd);
        }
        with(|a| a.open_pending = Some(PendingOpen { generation: a.generation, in_folder }));
        return;
    }
    let rows = selected_rows(true);
    let paths = paths_of(&rows);
    let dirs: Vec<bool> = with(|a| rows.iter().map(|&i| a.rows.get(i).is_some_and(|r| r.is_dir)).collect()).unwrap_or_default();
    if !paths.is_empty() {
        remember_search();
        sfx(Sfx::Bind);
    }
    let (mut any, mut file) = (false, false);
    for (i, p) in paths.iter().take(10).enumerate() {
        let ok = if in_folder { shell::show_in_folder(p) } else { shell::open(hwnd, p) };
        if ok {
            any = true;
            file |= !in_folder && !dirs.get(i).copied().unwrap_or(false);
            with(|a| a.worker.send(Job::Opened(p.clone())));
        }
    }
    if any {
        hide_after_open(hwnd, !file);
    }
}

/// After opening something: a file always hides the window; a folder (or "Show in folder")
/// only with "Close after opening a folder" on.
fn hide_after_open(hwnd: HWND, folder: bool) {
    if !folder || with(|a| a.settings.hide_on_folder).unwrap_or(false) {
        hide(hwnd);
    }
}

/// Whether `path` is a folder in the shown results.
fn path_is_dir(path: &[u8]) -> bool {
    with(|a| a.rows.iter().any(|r| r.is_dir && r.path == path)).unwrap_or(false)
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

/// Ctrl+C: the files themselves (paste them in Explorer, or here with Ctrl+V), plus their paths as text.
fn copy_files(rows: &[usize]) {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    let paths = paths_of(rows);
    let refs: Vec<&[u8]> = paths.iter().map(|p| p.as_slice()).collect();
    if !refs.is_empty() && shell::copy_files(hwnd, &refs) {
        flash_status(&if refs.len() == 1 { "Copied".to_owned() } else { format!("Copied {} items", refs.len()) });
    }
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

/// After files changed on disk: search again once the index has caught up.
fn refresh_soon(hwnd: HWND) {
    unsafe {
        SetTimer(Some(hwnd), TIMER_SEARCH, 600, None);
    }
}

/// The folder a path is in, as UTF-16 (no trailing 0).
fn parent_folder(path: &[u8]) -> Option<Vec<u16>> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let w = fmt::wide_wtf8(path);
    let p = PathBuf::from(std::ffi::OsString::from_wide(&w[..w.len().saturating_sub(1)]));
    let parent = p.parent().filter(|x| !x.as_os_str().is_empty())?;
    Some(parent.as_os_str().encode_wide().collect())
}

/// Ctrl+V in the list: copies the files on the clipboard into the folder of the selected
/// result, like pasting in Explorer while looking at that folder. A name that's taken gets
/// " - Copy". Needs a row picked by hand (never the top one by default), and asks before a move.
fn paste_files(hwnd: HWND) {
    let rows = selected_rows(false);
    let seq = shell::clipboard_seq();
    let (files, cut) = shell::clipboard_files(hwnd);
    if files.is_empty() {
        flash_status("Nothing to paste: copy a file first");
        return;
    }
    let Some(dest) = paths_of(&rows).first().and_then(|p| parent_folder(p)) else {
        flash_status("Select a result first: pasting goes into its folder");
        return;
    };
    let folder = String::from_utf16_lossy(&dest);
    let name = folder.rsplit('\\').next().unwrap_or(&folder).to_owned();
    if cut
        && msg_box(hwnd, &format!("Move {} into this folder?\n\n{folder}", plural(files.len(), "item")), MB_YESNO | MB_ICONQUESTION)
            != IDYES
    {
        return;
    }
    let r = shell::paste_into(hwnd, &files, &dest, cut);
    if r.done == 0 && r.known && !r.cancelled {
        flash_status("Couldn't paste there");
        return;
    }
    if r.all_done() {
        if cut {
            // Like Explorer: cut files are pasted once, then the clipboard is cleared, unless
            // something newer was copied meanwhile. After a partial move it's left as it was.
            shell::clear_clipboard_if_unchanged(hwnd, seq);
        }
        sfx(Sfx::Bind);
    }
    flash_status(&r.message(if cut { "Moved" } else { "Pasted" }, &format!(" into {name}")));
    refresh_soon(hwnd);
}

/// Alt+Shift+D: a copy of each selected item next to it ("Report - Copy.pdf").
fn duplicate_selected(hwnd: HWND) {
    let paths = paths_of(&selected_rows(true));
    let refs: Vec<&[u8]> = paths.iter().map(|p| p.as_slice()).collect();
    if refs.is_empty() {
        return;
    }
    let r = shell::duplicate(hwnd, &refs);
    if r.done == 0 && r.known && !r.cancelled {
        flash_status("Couldn't duplicate that");
        return;
    }
    if r.all_done() {
        sfx(Sfx::Bind);
    }
    flash_status(&r.message("Duplicated", ""));
    refresh_soon(hwnd);
}

/// Delete: moves the selected items to the Recycle Bin (Ctrl+Z in Explorer brings them back).
fn delete_selected(hwnd: HWND) {
    let paths = paths_of(&selected_rows(false));
    let refs: Vec<&[u8]> = paths.iter().map(|p| p.as_slice()).collect();
    if refs.is_empty() {
        return;
    }
    let r = shell::recycle(hwnd, &refs);
    if r.done == 0 && r.known && !r.cancelled {
        flash_status("Couldn't move that to the Recycle Bin");
        return;
    }
    if r.all_done() {
        sfx(Sfx::Del);
    }
    flash_status(&r.message("Moved", " to the Recycle Bin"));
    refresh_soon(hwnd);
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
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    let Some(path) = paths_of(&[index]).into_iter().next() else {
        return;
    };
    remember_search();
    sfx(Sfx::Bind);
    let folder = path_is_dir(&path);
    if shell::open(hwnd, &path) {
        with(|a| a.worker.send(Job::Opened(path)));
        hide_after_open(hwnd, folder);
    }
}

/// Esc: clear the search box, then the filters, then hide (if "Esc closes Quick Search" is on).
fn handle_escape(hwnd: HWND) {
    let Some((edit, filtered)) = with(|a| {
        (a.edit, a.settings.esc_clears_filters && (a.filter != Filter::All || a.date_filter.is_some() || a.size_filter.is_some()))
    }) else {
        return;
    };
    if !search_text(edit).is_empty() {
        remember_search();
        sfx(Sfx::Del);
        unsafe {
            let _ = SetWindowTextW(edit, PCWSTR::null());
            let _ = SetFocus(Some(edit));
        }
    } else if filtered {
        with(|a| {
            a.filter = Filter::All;
            a.date_filter = None;
            a.size_filter = None;
        });
        filters_changed(hwnd);
    } else if with(|a| a.settings.esc_hides).unwrap_or(true) {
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
    if paths.is_empty() {
        return;
    }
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
        if !preview_shown(a) {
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
        let r = &a.rows[row];
        let path = r.path.clone();
        // Same row, same file, unchanged since it was read (an edit in place changes its date
        // or size), and no F5: keep what's shown.
        // The index keeps dates to the second; the preview reads them to 100 ns.
        let secs = |ft: u64| ft / 10_000_000;
        let same = a.shown_preview.as_ref().is_some_and(|p| {
            p.path == path && r.modified.is_none_or(|m| secs(m) == secs(p.modified)) && (r.is_dir || r.size.is_none() || r.size == p.size)
        });
        let refresh = std::mem::take(&mut a.preview_refresh);
        if a.preview_row == Some(row) && same && !refresh {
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

/// Is the preview pane showing?
fn preview_shown(a: &App) -> bool {
    a.settings.preview != PreviewMode::Off && a.pv_open
}

/// Space: show or hide the preview pane (not when it's set to Off).
fn toggle_preview() {
    let Some(hwnd) = with(|a| {
        if a.settings.preview == PreviewMode::Off {
            return None;
        }
        a.pv_open = !a.pv_open;
        Some(a.hwnd)
    })
    .flatten() else {
        return;
    };
    layout(hwnd);
    request_preview();
}

fn preview_action_click(hit: PreviewHit) {
    // Only once the preview shown is the one for the row now picked (moving from A to B, A's
    // buttons stay on screen until B's preview comes in).
    let target = preview_target();
    let Some(shown) = with(|a| {
        let p = a.shown_preview.as_ref()?;
        let current = p.generation == a.preview_generation
            && a.preview_row == target
            && actions::rows_current(a.generation, a.loaded_generation, a.search_due)
            && target.and_then(|i| a.rows.get(i)).is_some_and(|r| r.path == p.path);
        Some(current.then(|| (a.hwnd, p.path.clone())))
    })
    .flatten() else {
        return;
    };
    let Some((hwnd, path)) = shown else {
        flash_status("Still loading the preview…");
        return;
    };
    match hit {
        PreviewHit::Open => {
            let folder = path_is_dir(&path);
            if shell::open(hwnd, &path) {
                with(|a| a.worker.send(Job::Opened(path)));
                hide_after_open(hwnd, folder);
            }
        }
        PreviewHit::Reveal => {
            if shell::show_in_folder(&path) {
                with(|a| a.worker.send(Job::Opened(path)));
                hide_after_open(hwnd, true);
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

        theme::fill_rect_color(mem, &rc, theme::p().bg_panel);
        // Left hairline divider
        let ldiv = RECT { left: 0, top: 0, right: 1, bottom: h };
        theme::fill_rect_color(mem, &ldiv, theme::p().divider);

        let Some((name, folder, thumb_bmp, has_text, meta, online_only)) = item else {
            draw_label(mem, "Select a file to preview", rc, small_font, theme::p().text_muted, DT_CENTER | DT_VCENTER);
            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            return;
        };

        let l = preview_layout(w, h, dpi, thumb_bmp.is_some(), has_text);

        if let Some(b) = thumb_bmp {
            theme::fill_round_rect(mem, &l.thumb, px(dpi, 8), theme::p().bg_canvas, None);
            let inner = RECT {
                left: l.thumb.left + px(dpi, 8),
                top: l.thumb.top + px(dpi, 8),
                right: l.thumb.right - px(dpi, 8),
                bottom: l.thumb.bottom - px(dpi, 8),
            };
            draw_bitmap(mem, b, inner);
        }

        draw_label(mem, &name, l.title, semi_font, theme::p().text_primary, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS);
        draw_label(mem, &folder, l.folder, small_font, theme::p().text_muted, DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS | DT_END_ELLIPSIS);

        // Quick-action buttons (solid opaque matte colors)
        let obg = if hover == Some(PreviewHit::Open) { theme::p().accent_hover } else { theme::p().accent };
        theme::fill_round_rect(mem, &l.btns.open, px(dpi, 7), obg, None);
        draw_label(mem, "Open", l.btns.open, small_bold_font, theme::p().accent_fg, DT_CENTER | DT_VCENTER);

        for (hit, label, rect) in [
            (PreviewHit::Reveal, "Reveal", l.btns.reveal),
            (PreviewHit::CopyPath, "Copy path", l.btns.copy_path),
            (PreviewHit::Terminal, "Terminal", l.btns.terminal),
        ] {
            let bg = if hover == Some(hit) { theme::p().bg_active } else { theme::p().bg_elev };
            theme::fill_round_rect(mem, &rect, px(dpi, 7), bg, None);
            draw_label(mem, label, rect, small_font, theme::p().text_primary, DT_CENTER | DT_VCENTER);
        }

        // Metadata card (#1e2025)
        if l.meta_card.bottom > l.meta_card.top {
            theme::fill_round_rect(mem, &l.meta_card, px(dpi, 8), theme::p().bg_card, None);
            let row_h = px(dpi, 20);
            let pad_x = px(dpi, 10);
            let mut my = l.meta_card.top + px(dpi, 7);
            for (k, v) in meta.iter().take(4) {
                let krc = RECT { left: l.meta_card.left + pad_x, top: my, right: l.meta_card.left + px(dpi, 74), bottom: my + row_h };
                let vrc = RECT { left: krc.right, top: my, right: l.meta_card.right - pad_x, bottom: my + row_h };
                draw_label(mem, k, krc, small_font, theme::p().text_muted, DT_LEFT | DT_VCENTER);
                draw_label(mem, v, vrc, small_font, theme::p().text_secondary, DT_RIGHT | DT_VCENTER | DT_END_ELLIPSIS);
                my += row_h;
            }
        }

        // Recessed #131417 text preview well
        if has_text && l.text_well.bottom > l.text_well.top + px(dpi, 20) {
            theme::fill_round_rect(mem, &l.text_well, px(dpi, 8), theme::p().bg_canvas, None);
        } else if online_only && l.text_well.bottom > l.text_well.top + px(dpi, 20) {
            draw_label(mem, "Online-only file (not downloaded)", l.text_well, small_font, theme::p().text_muted, DT_LEFT | DT_END_ELLIPSIS);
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
    let win = key_down(VK_LWIN) || key_down(VK_RWIN);
    let only_ctrl = ctrl && !alt && !shift;
    let mods = [(ctrl, settings::MOD_CONTROL), (alt, settings::MOD_ALT), (shift, settings::MOD_SHIFT), (win, settings::MOD_WIN)]
        .iter()
        .filter(|(down, _)| *down)
        .fold(0, |m, (_, bit)| m | bit);
    let action = with(|a| key_action(&a.settings, mods, vk)).flatten();
    if with(|a| a.sheet.open).unwrap_or(false) {
        // Recording a shortcut: every key goes to Settings.
        if sheet::recording() {
            return false;
        }
        if action == Some("settings") {
            open_settings(hwnd);
            return true;
        }
        // Alt+← goes back to the search, like a browser's Back.
        if alt && !ctrl && vk == VK_LEFT.0 {
            sfx(Sfx::Click);
            sheet::set_open(hwnd, false);
            return true;
        }
        if ctrl && !alt && matches!(vk as u8, b'Z' | b'Y') && !sheet::typing() {
            undo_redo(hwnd, vk == b'Y' as u16 || shift);
            return true;
        }
        if ctrl && !alt && matches!(vk, 0xBB | 0x6B | 0xBD | 0x6D) {
            zoom(hwnd, if matches!(vk, 0xBB | 0x6B) { 1 } else { -1 });
            return true;
        }
        return false;
    }
    // The shortcuts set in Settings > Shortcut. A key that types (no Ctrl, Alt or Win) is left
    // to the search box while it has the focus.
    if let Some(id) = action {
        let focused = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        let typing = mods & (settings::MOD_CONTROL | settings::MOD_ALT | settings::MOD_WIN) == 0 && is_typing_key(vk);
        let mut sel = (0u32, 0u32);
        if id == "copy" && focused == edit {
            send(edit, EM_GETSEL, &mut sel.0 as *mut u32 as usize, &mut sel.1 as *mut u32 as isize);
        }
        // Ctrl+V in the search box always pastes text (or nothing): files only paste from the list.
        let text_paste = id == "paste" && focused == edit;
        // The Delete key can be switched off; in the search box it always deletes text.
        let del_off = id == "delete" && (!with(|a| a.settings.del_key).unwrap_or(true) || focused == edit);
        if !(focused == edit && (typing || sel.0 != sel.1)) && !text_paste && !del_off {
            run_action(hwnd, id);
            return true;
        }
    }
    // Undo / redo: Ctrl+Z, Ctrl+Y (or Ctrl+Shift+Z)
    if ctrl && !alt && matches!(vk as u8, b'Z' | b'Y') {
        undo_redo(hwnd, vk == b'Y' as u16 || shift);
        return true;
    }
    // Go to search box: also Alt+D, Ctrl+F, Ctrl+K and F4, like a browser
    if (alt && !ctrl && vk == b'D' as u16)
        || (ctrl && !alt && !shift && matches!(vk as u8, b'F' | b'K'))
        || (!ctrl && !alt && vk == VK_F4.0)
    {
        unsafe {
            let _ = SetFocus(Some(edit));
        }
        send(edit, EM_SETSEL, 0, -1);
        return true;
    }
    // Bigger / smaller / normal size: Ctrl+plus, Ctrl+minus, Ctrl+0
    if ctrl && !alt {
        match vk {
            0xBB | 0x6B => {
                zoom(hwnd, 1);
                return true;
            }
            0xBD | 0x6D => {
                zoom(hwnd, -1);
                return true;
            }
            0x30 | 0x60 if !shift => {
                zoom(hwnd, 0);
                return true;
            }
            _ => {}
        }
    }
    // Open result 1-9: Ctrl+1..9
    if only_ctrl && (b'1' as u16..=b'9' as u16).contains(&vk) {
        open_row((vk - b'1' as u16) as usize);
        return true;
    }
    // Go to filter 1-9: Alt+1..9
    if alt && !ctrl && !shift && (b'1' as u16..=b'9' as u16).contains(&vk) {
        if let Some(hwnd) = with(|a| a.hwnd) {
            set_type_filter(hwnd, (vk - b'1' as u16) as usize);
        }
        return true;
    }
    // Previous / next type filter (All, Images, Files…): Alt+← / Alt+→ (wraps around)
    if alt && !ctrl && !shift && (vk == VK_LEFT.0 || vk == VK_RIGHT.0) {
        step_type_filter(hwnd, if vk == VK_LEFT.0 { -1 } else { 1 });
        return true;
    }
    // Next / previous result: Ctrl+Tab / Ctrl+Shift+Tab (wraps around)
    if ctrl && !alt && vk == VK_TAB.0 {
        step_selection(if shift { -1 } else { 1 });
        return true;
    }
    // Tab / Shift+Tab: between the search box and the results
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
    // Search again: F5
    if !ctrl && !alt && vk == VK_F5.0 {
        with(|a| a.preview_refresh = true);
        start_search(hwnd);
        return true;
    }
    // `/` in the results jumps back to the search box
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

/// Which changeable shortcut (an id from `settings::ACTIONS`) `mods` + `vk` is.
fn key_action(s: &Settings, mods: u32, vk: u16) -> Option<&'static str> {
    settings::ACTIONS
        .iter()
        .zip(&s.keys)
        .find(|(_, k)| settings::parse_combo(k).is_some_and(|(m, v)| m == mods && (v == vk || numpad_twin(vk) == Some(v))))
        .map(|((id, _, _), _)| *id)
}

/// The number-row key a number-pad key matches (`Ctrl+Num1` works like `Ctrl+1`).
fn numpad_twin(vk: u16) -> Option<u16> {
    (0x60..=0x69).contains(&vk).then(|| vk - 0x60 + 0x30)
}

/// Keys that put text in the search box (without Ctrl, Alt or Win) or move its caret.
fn is_typing_key(vk: u16) -> bool {
    matches!(vk, 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBA..=0xC0 | 0xDB..=0xDF | 0x08 | 0x2E | 0x24 | 0x23 | 0x25 | 0x27)
}

/// Does what a changeable shortcut stands for.
fn run_action(hwnd: HWND, id: &str) {
    match id {
        "open" => open_selected(false),
        "reveal" => open_selected(true),
        "term" => open_terminal_for_paths(&paths_of(&selected_rows(true))),
        "props" => properties_of_selected(),
        "copy" => copy_files(&selected_rows(true)),
        "paste" => paste_files(hwnd),
        "dup" => duplicate_selected(hwnd),
        "delete" => delete_selected(hwnd),
        "copydir" => copy_folder_paths(&paths_of(&selected_rows(true))),
        "copyname" => copy_names(&selected_rows(true)),
        "focus" => {
            if let Some(edit) = with(|a| a.edit) {
                unsafe {
                    let _ = SetFocus(Some(edit));
                }
                send(edit, EM_SETSEL, 0, -1);
            }
        }
        "preview" => toggle_preview(),
        "settings" => open_settings(hwnd),
        _ => {}
    }
}

/// Moves the selection `by` rows, wrapping at either end, and focuses the list.
fn step_selection(by: isize) {
    sfx(Sfx::Tick);
    let Some((list, n)) = with(|a| (a.list, a.rows.len())) else { return };
    if n == 0 {
        return;
    }
    let focused = send(list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize);
    let next = if focused < 0 { if by > 0 { 0 } else { n as isize - 1 } } else { (focused + by).rem_euclid(n as isize) };
    focus_list(next as usize);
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
                let alt = key_down(VK_MENU);
                if (vk == VK_UP.0 || vk == VK_DOWN.0) && !ctrl && !alt && step_past(h, vk == VK_UP.0) {
                    return LRESULT(0);
                }
                // ↑ in the search box doesn't jump the caret to the start.
                if vk == VK_UP.0 && !ctrl && !alt && !key_down(VK_SHIFT) {
                    return LRESULT(0);
                }
                if vk == VK_DOWN.0 || vk == VK_NEXT.0 {
                    sfx(Sfx::Tick);
                    focus_list(0);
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
            WM_PAINT if with(|a| a.rows.is_empty()).unwrap_or(false) => {
                let text = with(|a| empty_text(a)).unwrap_or_default();
                let (font, dpi) = with(|a| (a.small_font, a.dpi)).unwrap_or_default();
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(h, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(h, &mut rc);
                theme::fill_rect_color(hdc, &rc, theme::p().bg_card);
                let msg_rc = RECT {
                    left: rc.left + px(dpi, 20),
                    top: rc.top + px(dpi, 30),
                    right: rc.right - px(dpi, 20),
                    bottom: rc.top + px(dpi, 60),
                };
                draw_label(hdc, &text, msg_rc, font, theme::p().text_muted, DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS);
                let _ = EndPaint(h, &ps);
                return LRESULT(0);
            }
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
                if prev != next && next.is_some() {
                    sfx(Sfx::Hover);
                }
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
                if vk == VK_ESCAPE.0 {
                    if let Some(hwnd) = with(|a| a.hwnd) {
                        handle_escape(hwnd);
                    }
                    return LRESULT(0);
                }
                if matches!(vk, 0x21..=0x28) {
                    sfx(Sfx::Tick);
                }
                if vk == VK_RETURN.0 || vk == 0x20 {
                    return LRESULT(0); // not the list's own select-on-Space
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
            WM_SYSKEYDOWN if wp.0 as u16 == VK_F10.0 && key_down(VK_SHIFT) => {
                show_context_menu(None);
                return LRESULT(0);
            }
            WM_CHAR if wp.0 == 0x20 => return LRESULT(0),
            WM_CHAR if wp.0 > 0x20 && wp.0 != 0x7F && !key_down(VK_CONTROL) => {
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
                    let (dpi, compact) = with(|a| (a.dpi, a.settings.compact)).unwrap_or((96, true));
                    mis.itemHeight = px(dpi, if compact { 28 } else { 36 }) as u32;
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
                SetTextColor(hdc, theme::p().text_primary);
                SetBkColor(hdc, theme::p().bg_canvas);
                if let Some(b) = with(|a| a.brush_canvas) {
                    return LRESULT(b.0 as isize);
                }
            }
            WM_LBUTTONDOWN if name_divider_at(pt_from_lp(lp)) => {
                with(|a| a.col_drag = Some(ColDrag::Name));
                SetCapture(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_MOUSEMOVE if with(|a| a.col_drag.is_some()).unwrap_or(false) => {
                drag_divider(hwnd, pt_from_lp(lp).x);
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                end_divider_drag();
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_MOUSEMOVE => {
                let next = hit_test_chrome(pt_from_lp(lp));
                let changed = with(|a| {
                    let c = a.hover_hit != next;
                    a.hover_hit = next;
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
                    if (name_divider_at(pt) || with(|a| a.col_drag.is_some()).unwrap_or(false))
                        && let Ok(c) = LoadCursorW(None, IDC_SIZEWE)
                    {
                        SetCursor(Some(c));
                        return LRESULT(1);
                    }
                    if hit_test_chrome(pt).is_some() {
                        if let Ok(hand) = LoadCursorW(None, IDC_HAND) {
                            SetCursor(Some(hand));
                            return LRESULT(1);
                        }
                    }
                }
            }
            WM_LBUTTONUP => {
                if with(|a| a.col_drag.is_some()).unwrap_or(false) {
                    end_divider_drag();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    return LRESULT(0);
                }
                if let Some(hit) = hit_test_chrome(pt_from_lp(lp)) {
                    handle_chrome_click(hwnd, hit);
                    return LRESULT(0);
                }
            }
            WM_SIZE => {
                layout(hwnd);
                return LRESULT(0);
            }
            WM_ACTIVATE => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                if loword(wp.0) == WA_INACTIVE {
                    let f = windows::Win32::UI::Input::KeyboardAndMouse::GetFocus();
                    with(|a| {
                        if f == a.edit || f == a.list {
                            a.last_focus = f;
                        }
                    });
                }
                if loword(wp.0) == WA_INACTIVE && with(|a| a.settings.click_away).unwrap_or(false) && IsWindowVisible(hwnd).as_bool() {
                    // Not for our own dialogs (they belong to this process).
                    let mut pid = 0u32;
                    let other = HWND(lp.0 as *mut c_void);
                    if !other.0.is_null() {
                        GetWindowThreadProcessId(other, Some(&mut pid));
                    }
                    if pid != std::process::id() {
                        hide(hwnd);
                    }
                }
            }
            // Coming back to the window: the focus goes back to the search box or the list (so the
            // arrow keys move through the results again), or to Settings while it is open.
            WM_SETFOCUS => {
                if let Some(target) = with(|a| {
                    if a.sheet.open {
                        a.sheet.hwnd
                    } else if a.last_focus == a.list && !a.rows.is_empty() {
                        a.list
                    } else {
                        a.edit
                    }
                }) {
                    let _ = SetFocus(Some(target));
                }
                return LRESULT(0);
            }
            WM_GETMINMAXINFO => {
                let dpi = with(|a| a.dpi).unwrap_or(96);
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize = POINT { x: px(dpi, 540), y: px(dpi, 360) };
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                with(|a| a.sys_dpi = hiword(wp.0).max(96));
                rescale(hwnd);
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = loword(wp.0) as usize;
                let code = hiword(wp.0);
                if id == ID_EDIT && code == EN_CHANGE {
                    with(|a| {
                        if !a.past_filling {
                            a.past_idx = None;
                        }
                        a.search_due = true;
                        a.open_pending = None;
                    });
                    // Search on every keystroke: a search takes a few ms, and the search thread
                    // skips any that a newer one replaced before it started.
                    let _ = KillTimer(Some(hwnd), TIMER_SEARCH);
                    start_search(hwnd);
                    if let Some(well) = with(|a| a.chrome.search_well) {
                        let _ = InvalidateRect(Some(hwnd), Some(&well), false);
                    }
                    return LRESULT(0);
                }
                match id {
                    CMD_SHOW => show(hwnd),
                    CMD_AUTOSTART => {
                        let tray = with(|a| a.settings.start_tray).unwrap_or(false);
                        let _ = settings::set_autostart(!settings::autostart_enabled(), tray);
                    }
                    CMD_SETTINGS => {
                        show(hwnd);
                        if !with(|a| a.sheet.open).unwrap_or(true) {
                            open_settings(hwnd);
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
                    TIMER_UPDATE_INIT | TIMER_UPDATE_DAILY => {
                        if wp.0 == TIMER_UPDATE_INIT {
                            let _ = KillTimer(Some(hwnd), wp.0);
                        }
                        if with(|a| a.settings.auto_updates).unwrap_or(true) {
                            start_update_check(hwnd, false);
                        }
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
                            // Only a double-click on a row does something; empty space below the rows doesn't.
                            let act = &*(lp.0 as *const NMITEMACTIVATE);
                            let (m_open, m_copy) = with(|a| (a.settings.mouse_open, a.settings.mouse_copy)).unwrap_or((true, true));
                            if act.iItem >= 0 {
                                if m_copy && column_at(act.ptAction.x) == Some(1) {
                                    copy_paths(&[act.iItem as usize]);
                                } else if m_open {
                                    open_selected(key_down(VK_CONTROL));
                                }
                            }
                            return LRESULT(0);
                        }
                        NM_RCLICK => {
                            let act = &*(lp.0 as *const NMITEMACTIVATE);
                            let (m_reveal, m_menu) = with(|a| (a.settings.mouse_reveal, a.settings.mouse_menu)).unwrap_or((true, true));
                            let shift = key_down(VK_SHIFT);
                            if act.iItem >= 0 && (if shift { m_menu } else { true }) {
                                // With "show in folder" off, a right-click shows Explorer's menu instead.
                                if shift || !m_reveal {
                                    let mut pt = POINT::default();
                                    let _ = GetCursorPos(&mut pt);
                                    show_context_menu(Some(pt));
                                } else if let Some(p) = paths_of(&[act.iItem as usize]).into_iter().next()
                                    && shell::show_in_folder(&p)
                                {
                                    with(|a| a.worker.send(Job::Opened(p)));
                                }
                            }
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
            WM_APP_STATUS => {
                sheet::take_status();
                return LRESULT(0);
            }
            WM_SETTINGCHANGE => {
                if with(|a| a.settings.theme == settings::Theme::System).unwrap_or(false) {
                    apply_theme(hwnd);
                }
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
                if with(|a| a.settings.keep_tray).unwrap_or(false) {
                    hide(hwnd);
                } else {
                    let _ = DestroyWindow(hwnd);
                }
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
                // Fully closed (Quit, or X with "keep in tray" off): stop the service too, so
                // nothing stays in memory. It saves its index and starts again next time.
                quicksearch_client::service::stop();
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
                        &mut a.row_font,
                        &mut a.row_bold_font,
                        &mut a.tag_font,
                        &mut a.icon_font,
                        &mut a.icon_small_font,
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
            WM_LBUTTONDOWN if preview_edge_at(pt_from_lp(lp).x) => {
                with(|a| a.col_drag = Some(ColDrag::Preview));
                SetCapture(hwnd);
                return LRESULT(0);
            }
            WM_MOUSEMOVE if with(|a| a.col_drag == Some(ColDrag::Preview)).unwrap_or(false) => {
                if let Some(main) = with(|a| a.hwnd) {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(main, &mut pt);
                    drag_divider(main, pt.x);
                }
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => end_divider_drag(),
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
                    if (preview_edge_at(pt.x) || with(|a| a.col_drag.is_some()).unwrap_or(false))
                        && let Ok(c) = LoadCursorW(None, IDC_SIZEWE)
                    {
                        SetCursor(Some(c));
                        return LRESULT(1);
                    }
                    if hit_test_preview(pt).is_some()
                        && let Ok(hand) = LoadCursorW(None, IDC_HAND)
                    {
                        SetCursor(Some(hand));
                        return LRESULT(1);
                    }
                }
            }
            WM_LBUTTONUP => {
                if with(|a| a.col_drag.is_some()).unwrap_or(false) {
                    end_divider_drag();
                    return LRESULT(0);
                }
                if let Some(hit) = hit_test_preview(pt_from_lp(lp)) {
                    preview_action_click(hit);
                    return LRESULT(0);
                }
            }
            WM_CTLCOLORSTATIC => {
                let hdc = HDC(wp.0 as *mut c_void);
                SetBkColor(hdc, theme::p().bg_canvas);
                SetTextColor(hdc, theme::p().text_secondary);
                if let Some(b) = with(|a| a.brush_canvas) {
                    return LRESULT(b.0 as isize);
                }
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}
