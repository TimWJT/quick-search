//! What the window does with a result: open it, show it in its folder, copy its path, show its
//! properties, show Explorer's own right-click menu for it, or drag it into another app.
//! Everything goes through the shell as the signed-in user; the service is never involved.

use windows::Win32::Foundation::{HANDLE, HWND, POINT};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, CMF_EXTENDEDVERBS, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu, IContextMenu2, IContextMenu3, ILCreateFromPathW,
    ILFree, IShellFolder, SHBindToParent, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHOP_FILEPATH, SHObjectProperties,
    SHOpenFolderAndSelectItems, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetCursorPos, InsertMenuW, MF_BYPOSITION, MF_SEPARATOR, MF_STRING, SW_SHOWNORMAL, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx,
};
use windows::core::{Interface, PCWSTR, w};

use crate::fmt::{wide, wide_wtf8};

/// Opens the file or folder with its default program.
pub fn open(hwnd: HWND, path: &[u8]) -> bool {
    let p = wide_wtf8(path);
    let r = unsafe { ShellExecuteW(Some(hwnd), PCWSTR::null(), PCWSTR(p.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    r.0 as usize > 32
}

/// Opens Explorer on the item's folder with the item selected.
pub fn show_in_folder(path: &[u8]) -> bool {
    let p = wide_wtf8(path);
    unsafe {
        let pidl = ILCreateFromPathW(PCWSTR(p.as_ptr()));
        if pidl.is_null() {
            return false;
        }
        let ok = SHOpenFolderAndSelectItems(pidl, None, 0).is_ok();
        ILFree(Some(pidl));
        ok
    }
}

/// The Properties dialog Explorer shows for the item.
pub fn properties(hwnd: HWND, path: &[u8]) {
    let p = wide_wtf8(path);
    unsafe {
        let _ = SHObjectProperties(Some(hwnd), SHOP_FILEPATH, PCWSTR(p.as_ptr()), PCWSTR::null());
    }
}

/// Opens a terminal (Windows Terminal if available, else PowerShell) in `path` (or its parent folder).
pub fn open_terminal(hwnd: HWND, path: &[u8]) -> bool {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    let w = wide_wtf8(path);
    let os = OsString::from_wide(&w[..w.len().saturating_sub(1)]);
    let p = std::path::Path::new(&os);
    let dir = if p.is_dir() { p } else { p.parent().unwrap_or(p) };
    let dir_w: Vec<u16> = {
        use std::os::windows::ffi::OsStrExt;
        dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    };
    unsafe {
        let wt = ShellExecuteW(Some(hwnd), w!("open"), w!("wt.exe"), w!("-d ."), PCWSTR(dir_w.as_ptr()), SW_SHOWNORMAL);
        if wt.0 as isize > 32 {
            return true;
        }
        ShellExecuteW(Some(hwnd), w!("open"), w!("powershell.exe"), w!("-NoExit"), PCWSTR(dir_w.as_ptr()), SW_SHOWNORMAL).0 as isize > 32
    }
}

/// Puts `text` on the clipboard.
pub fn copy_text(hwnd: HWND, text: &str) -> bool {
    let w = wide(text);
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = if let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
            let dst = GlobalLock(mem) as *mut u16;
            if dst.is_null() {
                let _ = windows::Win32::Foundation::GlobalFree(Some(mem));
                false
            } else {
                std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
                let _ = GlobalUnlock(mem);
                if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0))).is_ok() {
                    true
                } else {
                    let _ = windows::Win32::Foundation::GlobalFree(Some(mem));
                    false
                }
            }
        } else {
            false
        };
        let _ = CloseClipboard();
        ok
    }
}

/// Absolute item ids for paths; freed on drop.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Pidls {
    fn new(paths: &[&[u8]]) -> Pidls {
        let mut v = Vec::with_capacity(paths.len());
        for p in paths {
            let w = wide_wtf8(p);
            let pidl = unsafe { ILCreateFromPathW(PCWSTR(w.as_ptr())) };
            if !pidl.is_null() {
                v.push(pidl);
            }
        }
        Pidls(v)
    }
}

impl Drop for Pidls {
    fn drop(&mut self) {
        for &p in &self.0 {
            unsafe { ILFree(Some(p)) };
        }
    }
}

/// Starts a drag of `paths` (as files) into Explorer, a mail, an editor… Blocks until dropped.
pub fn drag(hwnd: HWND, paths: &[&[u8]]) {
    let pidls = Pidls::new(paths);
    if pidls.0.is_empty() {
        return;
    }
    // Built through a shell item array, so any mix of folders works and the data carries real
    // files (CF_HDROP). SHCreateDataObject with no parent folder gave no files, so Explorer and
    // the desktop refused every drop.
    let ids: Vec<*const ITEMIDLIST> = pidls.0.iter().map(|&p| p as *const _).collect();
    unsafe {
        let Ok(items) = SHCreateShellItemArrayFromIDLists(&ids) else {
            return;
        };
        let Ok(data) = items.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) else {
            return;
        };
        let effects: DROPEFFECT = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        // No drop source given: the shell supplies the standard one.
        let _ = SHDoDragDrop(Some(hwnd), &data, None, effects);
    }
}

/// The context menu open right now, so the window can forward menu messages to it (needed
/// for submenus like "Open with" and "Send to").
pub struct ActiveMenu {
    pub cm2: Option<IContextMenu2>,
    pub cm3: Option<IContextMenu3>,
}

thread_local! {
    pub static ACTIVE: std::cell::RefCell<Option<ActiveMenu>> = const { std::cell::RefCell::new(None) };
}

/// Our own items, above Explorer's. Explorer's commands start at [`SHELL_FIRST`].
pub const CMD_OPEN_FOLDER: u32 = 1;
pub const CMD_COPY_PATH: u32 = 2;
pub const CMD_COPY_FOLDER: u32 = 3;
pub const CMD_OPEN_TERMINAL: u32 = 4;
const SHELL_FIRST: u32 = 100;
const SHELL_LAST: u32 = 0x7FFF;

/// What the user picked in [`context_menu`] that the window handles itself.
#[derive(Debug, PartialEq, Eq)]
pub enum Picked {
    Nothing,
    OpenFolder,
    CopyPath,
    CopyFolder,
    OpenTerminal,
    /// Explorer ran one of its own commands (open, delete, rename…).
    Shell,
}

/// Shows Explorer's right-click menu for `paths` (which must share a folder; others are left
/// out) at `at` (screen coordinates; the cursor if `None`), with our items on top.
pub fn context_menu(hwnd: HWND, paths: &[&[u8]], at: Option<POINT>, extended: bool) -> Picked {
    let Some(first) = paths.first() else {
        return Picked::Nothing;
    };
    // Drive roots like `C:\` belong to "This PC", distinct from files inside `C:\`.
    let parent = |p: &[u8]| -> Option<String> {
        let s = String::from_utf8_lossy(p);
        if s.ends_with('\\') {
            return Some(String::new());
        }
        s.rsplit_once('\\').map(|(f, _)| f.to_lowercase())
    };
    let folder_of_first = parent(first);
    let same: Vec<&[u8]> = paths.iter().copied().filter(|p| parent(p) == folder_of_first).collect();
    let pidls = Pidls::new(&same);
    let Some(&first) = pidls.0.first() else {
        return Picked::Nothing;
    };
    unsafe {
        // The first item's folder and its child id.
        let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
        let Ok(folder) = SHBindToParent::<IShellFolder>(first, Some(&mut child)) else {
            return Picked::Nothing;
        };
        let mut children: Vec<*const ITEMIDLIST> = vec![child];
        // The rest share the folder; their child ids point into their own absolute ids.
        for &p in &pidls.0[1..] {
            let mut c: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHBindToParent::<IShellFolder>(p, Some(&mut c)).is_ok() {
                children.push(c);
            }
        }
        let Ok(cm) = folder.GetUIObjectOf::<IContextMenu>(hwnd, &children, None) else {
            return Picked::Nothing;
        };
        let Ok(menu) = CreatePopupMenu() else {
            return Picked::Nothing;
        };
        let flags = CMF_NORMAL | if extended { CMF_EXTENDEDVERBS } else { CMF_NORMAL };
        let _ = cm.QueryContextMenu(menu, 0, SHELL_FIRST, SHELL_LAST, flags);
        let folder_label = wide("Open folder location\tCtrl+Enter");
        let term_label = wide("Open terminal here\tCtrl+Shift+T");
        let copy_label = wide(if children.len() > 1 { "Copy full paths\tCtrl+C" } else { "Copy full path\tCtrl+C" });
        let copy_dir_label = wide("Copy folder path\tCtrl+Shift+C");
        let _ = InsertMenuW(menu, 0, MF_BYPOSITION | MF_STRING, CMD_OPEN_FOLDER as usize, PCWSTR(folder_label.as_ptr()));
        let _ = InsertMenuW(menu, 1, MF_BYPOSITION | MF_STRING, CMD_OPEN_TERMINAL as usize, PCWSTR(term_label.as_ptr()));
        let _ = InsertMenuW(menu, 2, MF_BYPOSITION | MF_STRING, CMD_COPY_PATH as usize, PCWSTR(copy_label.as_ptr()));
        let _ = InsertMenuW(menu, 3, MF_BYPOSITION | MF_STRING, CMD_COPY_FOLDER as usize, PCWSTR(copy_dir_label.as_ptr()));
        let _ = InsertMenuW(menu, 4, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null());

        ACTIVE.with(|a| *a.borrow_mut() = Some(ActiveMenu { cm2: cm.cast().ok(), cm3: cm.cast().ok() }));
        let pt = at.unwrap_or_else(|| {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            p
        });
        let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, hwnd, None).0 as u32;
        ACTIVE.with(|a| *a.borrow_mut() = None);

        let picked = match cmd {
            0 => Picked::Nothing,
            CMD_OPEN_FOLDER => Picked::OpenFolder,
            CMD_COPY_PATH => Picked::CopyPath,
            CMD_COPY_FOLDER => Picked::CopyFolder,
            CMD_OPEN_TERMINAL => Picked::OpenTerminal,
            c if c >= SHELL_FIRST => {
                let info = CMINVOKECOMMANDINFO {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                    hwnd,
                    lpVerb: windows::core::PCSTR((c - SHELL_FIRST) as usize as *const u8),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                };
                let _ = cm.InvokeCommand(&info);
                Picked::Shell
            }
            _ => Picked::Nothing,
        };
        let _ = DestroyMenu(menu);
        picked
    }
}

/// Forwards a menu message to the open context menu. Returns `Some(result)` if it took it.
pub fn forward_menu_message(msg: u32, wparam: usize, lparam: isize) -> Option<isize> {
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::WM_MENUCHAR;
    ACTIVE.with(|a| {
        let a = a.borrow();
        let m = a.as_ref()?;
        unsafe {
            if let Some(cm3) = &m.cm3 {
                let mut res = LRESULT(0);
                if cm3.HandleMenuMsg2(msg, WPARAM(wparam), LPARAM(lparam), Some(&mut res)).is_ok() {
                    return Some(res.0);
                }
            } else if msg != WM_MENUCHAR
                && let Some(cm2) = &m.cm2
                && cm2.HandleMenuMsg(msg, WPARAM(wparam), LPARAM(lparam)).is_ok()
            {
                return Some(0);
            }
        }
        None
    })
}
