//! What the window does with a result: open it, show it in its folder, copy its path, show its
//! properties, show Explorer's own right-click menu for it, or drag it into another app.
//! Everything goes through the shell as the signed-in user; the service is never involved.

use windows::Win32::Foundation::{HANDLE, HWND, POINT};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, CMF_EXTENDEDVERBS, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu, IContextMenu2, IContextMenu3, ILCreateFromPathW,
    ILFree, IShellFolder, SHBindToParent, SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHOP_FILEPATH,
    SHObjectProperties, SHOpenFolderAndSelectItems, ShellExecuteW,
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

// ---- Copy, paste, duplicate, delete ------------------------------------------------------

/// A movable global block holding `bytes`, for the clipboard (`None` if Windows is out of memory).
fn global_bytes(bytes: &[u8]) -> Option<HANDLE> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).ok()?;
        let dst = GlobalLock(mem) as *mut u8;
        if dst.is_null() {
            let _ = windows::Win32::Foundation::GlobalFree(Some(mem));
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let _ = GlobalUnlock(mem);
        Some(HANDLE(mem.0))
    }
}

fn u16_bytes(w: &[u16]) -> Vec<u8> {
    w.iter().flat_map(|c| c.to_le_bytes()).collect()
}

/// Puts files on the clipboard the way Explorer's Copy does, so Ctrl+V in Explorer (or here)
/// pastes them, plus their paths as text for pasting into a text box.
pub fn copy_files(hwnd: HWND, paths: &[&[u8]]) -> bool {
    use windows::Win32::UI::Shell::DROPFILES;
    if paths.is_empty() {
        return false;
    }
    // CF_HDROP: a DROPFILES header, then each path with its 0, then one more 0.
    let header = std::mem::size_of::<DROPFILES>();
    let mut list: Vec<u16> = Vec::new();
    for p in paths {
        list.extend_from_slice(&wide_wtf8(p)); // ends in 0
    }
    list.push(0);
    let df = DROPFILES { pFiles: header as u32, pt: POINT::default(), fNC: false.into(), fWide: true.into() };
    let mut drop = unsafe { std::slice::from_raw_parts(&df as *const DROPFILES as *const u8, header) }.to_vec();
    drop.extend(u16_bytes(&list));
    let text: Vec<String> = paths.iter().map(|p| quicksearch_proto::wtf8::to_string_lossy(p).into_owned()).collect();
    let text = u16_bytes(&wide(&text.join("\r\n")));
    let effect = DROPEFFECT_COPY.0.to_le_bytes().to_vec();
    unsafe {
        let pref = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let mut ok = true;
        for (fmt, bytes) in [(CF_HDROP.0 as u32, drop), (CF_UNICODETEXT.0 as u32, text), (pref, effect)] {
            if fmt == 0 {
                continue;
            }
            match global_bytes(&bytes) {
                Some(h) => {
                    if SetClipboardData(fmt, Some(h)).is_err() {
                        let _ = windows::Win32::Foundation::GlobalFree(Some(windows::Win32::Foundation::HGLOBAL(h.0)));
                        ok = false;
                    }
                }
                None => ok = false,
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

/// Files on the clipboard (copied in Explorer or here), and whether they were cut (Ctrl+X)
/// rather than copied. Empty when the clipboard holds no files.
pub fn clipboard_files(hwnd: HWND) -> (Vec<Vec<u16>>, bool) {
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    let mut out = Vec::new();
    let mut cut = false;
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_err() || OpenClipboard(Some(hwnd)).is_err() {
            return (out, false);
        }
        if let Ok(h) = GetClipboardData(CF_HDROP.0 as u32) {
            let hdrop = HDROP(h.0);
            let n = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..n.min(10_000) {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                DragQueryFileW(hdrop, i, Some(&mut buf));
                buf.truncate(len);
                out.push(buf);
            }
        }
        let pref = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        if pref != 0
            && let Ok(h) = GetClipboardData(pref)
        {
            let mem = windows::Win32::Foundation::HGLOBAL(h.0);
            let p = GlobalLock(mem) as *const u32;
            if !p.is_null() {
                cut = *p & DROPEFFECT_MOVE.0 != 0 && *p & DROPEFFECT_COPY.0 == 0;
                let _ = GlobalUnlock(mem);
            }
        }
        let _ = CloseClipboard();
    }
    (out, cut)
}

/// The clipboard's change counter: read it before taking files off the clipboard.
pub fn clipboard_seq() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

/// Empties the clipboard after cut files were moved, but only if nothing new was put on it
/// since `seq` (a newer copy, even of the same files, is left alone).
pub fn clear_clipboard_if_unchanged(hwnd: HWND, seq: u32) {
    unsafe {
        if OpenClipboard(Some(hwnd)).is_ok() {
            if clipboard_seq() == seq {
                let _ = EmptyClipboard();
            }
            let _ = CloseClipboard();
        }
    }
}

/// What a file operation did.
pub use crate::actions::OpReport;

fn shell_item(path: &[u16]) -> Option<windows::Win32::UI::Shell::IShellItem> {
    let mut z = path.to_vec();
    if z.last() != Some(&0) {
        z.push(0);
    }
    unsafe { SHCreateItemFromParsingName(PCWSTR(z.as_ptr()), None).ok() }
}

/// Whether `path` is there: `None` when that can't be told (access denied and the like).
fn exists(path: &[u16]) -> Option<bool> {
    let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    let os = <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&path[..end]);
    match std::fs::symlink_metadata(os) {
        Ok(_) => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// How a move or recycle went for each of `paths`, from what Windows accepted (`queued`) and
/// whether each was there before; checks whether each is there now.
fn check_removals(paths: &[Vec<u16>], queued: &[bool], before: &[Option<bool>]) -> Vec<crate::actions::Removal> {
    paths
        .iter()
        .zip(queued.iter().zip(before))
        .map(|(p, (&queued, &before))| crate::actions::Removal { queued, before, after: if queued { exists(p) } else { before } })
        .collect()
}

fn new_file_op(hwnd: HWND, flags: windows::Win32::UI::Shell::FILEOPERATION_FLAGS) -> Option<windows::Win32::UI::Shell::IFileOperation> {
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::UI::Shell::{FOF_ALLOWUNDO, FOFX_ADDUNDORECORD, FileOperation, IFileOperation};
    unsafe {
        let op = CoCreateInstance::<_, IFileOperation>(&FileOperation, None, CLSCTX_ALL).ok()?;
        let _ = op.SetOwnerWindow(hwnd);
        op.SetOperationFlags(flags | FOF_ALLOWUNDO | FOFX_ADDUNDORECORD).ok()?;
        Some(op)
    }
}

/// Runs the queued operation (Windows' own progress, conflict and error dialogs, added to
/// Explorer's undo): whether it ran without an error, and whether any item was cancelled or skipped
/// (`None`: Windows couldn't say whether any was).
fn perform(op: &windows::Win32::UI::Shell::IFileOperation) -> (bool, Option<bool>) {
    unsafe {
        let performed = op.PerformOperations().is_ok();
        (performed, op.GetAnyOperationsAborted().ok().map(|b| b.as_bool()))
    }
}

/// A copy (`move_items` false) or a move of `sources` into `folder`, counted by what's gone
/// afterwards for a move. `add` queues one item and says whether Windows accepted it.
fn removal_op(
    hwnd: HWND,
    flags: windows::Win32::UI::Shell::FILEOPERATION_FLAGS,
    sources: &[Vec<u16>],
    add: impl Fn(&windows::Win32::UI::Shell::IFileOperation, &[u16]) -> bool,
) -> OpReport {
    let none = || {
        crate::actions::removal_report(
            &check_removals(sources, &vec![false; sources.len()], &vec![Some(false); sources.len()]),
            true,
            Some(false),
        )
    };
    let Some(op) = new_file_op(hwnd, flags) else { return none() };
    let before: Vec<Option<bool>> = sources.iter().map(|p| exists(p)).collect();
    let queued: Vec<bool> = sources.iter().zip(&before).map(|(p, b)| *b != Some(false) && add(&op, p)).collect();
    if !queued.contains(&true) {
        return none();
    }
    let (performed, aborted) = perform(&op);
    crate::actions::removal_report(&check_removals(sources, &queued, &before), performed, aborted)
}

/// Copies (or, for files that were cut, moves) `sources` into folder `dest`. A name that's
/// taken gets " - Copy" like in Explorer, so nothing is ever replaced.
pub fn paste_into(hwnd: HWND, sources: &[Vec<u16>], dest: &[u16], cut: bool) -> OpReport {
    use windows::Win32::UI::Shell::FOF_RENAMEONCOLLISION;
    let Some(folder) = shell_item(dest) else { return crate::actions::copy_report(sources.len(), 0, false, false) };
    if cut {
        return removal_op(hwnd, FOF_RENAMEONCOLLISION, sources, |op, s| {
            shell_item(s).is_some_and(|item| unsafe { op.MoveItem(&item, &folder, PCWSTR::null(), None) }.is_ok())
        });
    }
    let Some(op) = new_file_op(hwnd, FOF_RENAMEONCOLLISION) else { return crate::actions::copy_report(sources.len(), 0, false, false) };
    let queued = sources
        .iter()
        .filter(|s| shell_item(s).is_some_and(|item| unsafe { op.CopyItem(&item, &folder, PCWSTR::null(), None) }.is_ok()))
        .count();
    if queued == 0 {
        return crate::actions::copy_report(sources.len(), 0, false, false);
    }
    let (performed, aborted) = perform(&op);
    crate::actions::copy_report(sources.len(), queued, performed, aborted != Some(false))
}

/// Makes a copy of each item next to it ("Report - Copy.pdf").
pub fn duplicate(hwnd: HWND, paths: &[&[u8]]) -> OpReport {
    use windows::Win32::UI::Shell::FOF_RENAMEONCOLLISION;
    let Some(op) = new_file_op(hwnd, FOF_RENAMEONCOLLISION) else { return crate::actions::copy_report(paths.len(), 0, false, false) };
    let mut queued = 0;
    for p in paths {
        let w = wide_wtf8(p);
        let path = std::path::PathBuf::from(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(
            &w[..w.len().saturating_sub(1)],
        ));
        let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else { continue };
        let pw: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(parent.as_os_str()).collect();
        if let (Some(item), Some(folder)) = (shell_item(&w), shell_item(&pw)) {
            queued += unsafe { op.CopyItem(&item, &folder, PCWSTR::null(), None) }.is_ok() as usize;
        }
    }
    if queued == 0 {
        return crate::actions::copy_report(paths.len(), 0, false, false);
    }
    let (performed, aborted) = perform(&op);
    crate::actions::copy_report(paths.len(), queued, performed, aborted != Some(false))
}

/// Moves the items to the Recycle Bin (Windows asks first only if you set it to).
pub fn recycle(hwnd: HWND, paths: &[&[u8]]) -> OpReport {
    use windows::Win32::UI::Shell::FOFX_RECYCLEONDELETE;
    let wide: Vec<Vec<u16>> = paths.iter().map(|p| wide_wtf8(p)).collect();
    removal_op(hwnd, FOFX_RECYCLEONDELETE, &wide, |op, w| shell_item(w).is_some_and(|item| unsafe { op.DeleteItem(&item, None) }.is_ok()))
}

#[cfg(test)]
mod removal_tests {
    use super::*;
    use crate::actions::removal_report;

    fn w(p: &std::path::Path) -> Vec<u16> {
        std::os::windows::ffi::OsStrExt::encode_wide(p.as_os_str()).chain([0]).collect()
    }

    /// The path from real files to the report: one source missing before the move, one moved.
    #[test]
    fn a_source_missing_before_is_not_counted_as_moved() {
        let dir = std::env::temp_dir().join(format!("qs-removal-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (missing, present) = (dir.join("missing.txt"), dir.join("present.txt"));
        std::fs::write(&present, "x").unwrap();
        let paths = vec![w(&missing), w(&present)];
        let before: Vec<Option<bool>> = paths.iter().map(|p| exists(p)).collect();
        assert_eq!(before, vec![Some(false), Some(true)]);
        // The missing one can't be queued; the other is "moved" (removed here, as a move would).
        let queued = vec![false, true];
        std::fs::remove_file(&present).unwrap();
        let r = removal_report(&check_removals(&paths, &queued, &before), true, Some(false));
        assert_eq!((r.done, r.known, r.all_done()), (1, true, false));
        assert_eq!(r.message("Moved", " into Docs"), "Moved 1 of 2 items into Docs (1 skipped)");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
