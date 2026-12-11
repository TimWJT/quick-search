//! The preview pane's data: a thumbnail (or big icon), the type, size and dates, and the start
//! of text files. Built on its own thread, because thumbnails of big images or videos can take
//! a while; the window shows the newest one that arrives.

use std::ffi::c_void;
use std::io::Read;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::HBITMAP;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
    SIIGBF_BIGGERSIZEOK, SIIGBF_INCACHEONLY, SIIGBF_RESIZETOFIT,
};
use windows::core::PCWSTR;

use crate::fmt::wide_wtf8;

/// Text files bigger than this show only their start.
const TEXT_BYTES: usize = 64 << 10;

/// Extensions shown as text. Other small files are shown as text too if they look like it.
const TEXT_EXT: &[&str] = &[
    "txt",
    "md",
    "log",
    "csv",
    "tsv",
    "json",
    "jsonl",
    "xml",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "rs",
    "c",
    "h",
    "cpp",
    "hpp",
    "cs",
    "java",
    "kt",
    "py",
    "js",
    "ts",
    "tsx",
    "jsx",
    "mjs",
    "css",
    "scss",
    "html",
    "htm",
    "sql",
    "sh",
    "ps1",
    "psm1",
    "bat",
    "cmd",
    "lua",
    "luau",
    "go",
    "rb",
    "php",
    "swift",
    "gd",
    "gitignore",
    "editorconfig",
    "reg",
    "srt",
    "vtt",
    "tex",
    "bib",
];

#[derive(Debug, Default)]
pub struct Preview {
    pub generation: u64,
    pub path: Vec<u8>,
    /// Owned by whoever takes the preview; delete with `DeleteObject`.
    pub bitmap: Option<HBITMAP>,
    pub type_name: String,
    pub size: Option<u64>,
    pub modified: u64,
    pub created: u64,
    pub text: Option<String>,
    /// A cloud placeholder (OneDrive files-on-demand and the like) whose data isn't on this
    /// PC. Its contents aren't read, so selecting it never downloads it.
    pub online_only: bool,
}

/// `FILE_ATTRIBUTE_OFFLINE`, `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`: reading such a file makes
/// Windows fetch it from the cloud.
const ONLINE_ONLY: u32 = 0x1000 | 0x40_0000;
/// `FILE_ATTRIBUTE_RECALL_ON_OPEN` has the same bit as `FILE_ATTRIBUTE_EA` (extended attributes,
/// set on many Git-for-Windows/MSYS files), so it only counts on a cloud placeholder, which is
/// always a reparse point.
const RECALL_ON_OPEN: u32 = 0x4_0000;
const REPARSE_POINT: u32 = 0x400;

pub fn is_online_only(attributes: u32) -> bool {
    attributes & ONLINE_ONLY != 0 || (attributes & RECALL_ON_OPEN != 0 && attributes & REPARSE_POINT != 0)
}

// HBITMAP is a GDI handle, valid in any thread of the process.
unsafe impl Send for Preview {}

#[derive(Debug)]
pub struct PreviewWorker {
    tx: Sender<(u64, Vec<u8>, i32)>,
    pub done: Arc<Mutex<Option<Preview>>>,
}

impl PreviewWorker {
    pub fn start(wake: impl Fn() + Send + 'static) -> PreviewWorker {
        let (tx, rx) = channel();
        let done = Arc::new(Mutex::new(None));
        let d = done.clone();
        std::thread::Builder::new().name("preview".into()).spawn(move || run(rx, &d, &wake)).expect("spawn preview thread");
        PreviewWorker { tx, done }
    }

    /// Asks for a preview of `path` with a thumbnail up to `px` pixels square.
    pub fn request(&self, generation: u64, path: Vec<u8>, px: i32) {
        let _ = self.tx.send((generation, path, px));
    }
}

fn run(rx: Receiver<(u64, Vec<u8>, i32)>, done: &Mutex<Option<Preview>>, wake: &dyn Fn()) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    while let Ok(mut job) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            job = newer;
        }
        let (generation, path, px) = job;
        let p = build(generation, path, px);
        let old = done.lock().unwrap().replace(p);
        if let Some(bmp) = old.and_then(|o| o.bitmap) {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(bmp.into());
            }
        }
        wake();
    }
}

fn build(generation: u64, path: Vec<u8>, px: i32) -> Preview {
    let w = wide_wtf8(&path);
    let mut p = Preview { generation, ..Default::default() };
    unsafe {
        // Attributes, size and dates without opening the file, so a cloud placeholder is
        // never fetched (opening one with RECALL_ON_OPEN would be enough to download it).
        let mut d = WIN32_FILE_ATTRIBUTE_DATA::default();
        let found = GetFileAttributesExW(PCWSTR(w.as_ptr()), GetFileExInfoStandard, &mut d as *mut _ as *mut c_void).is_ok();
        let is_dir = d.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        if found {
            p.online_only = is_online_only(d.dwFileAttributes);
            p.size = (!is_dir).then_some((d.nFileSizeHigh as u64) << 32 | d.nFileSizeLow as u64);
            let ft = |t: windows::Win32::Foundation::FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
            p.modified = ft(d.ftLastWriteTime);
            p.created = ft(d.ftCreationTime);
        }
        if let Ok(f) = SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(PCWSTR(w.as_ptr()), None) {
            // For an online-only file, only a thumbnail Windows already has (no download).
            let flags = if p.online_only { SIIGBF_INCACHEONLY | SIIGBF_RESIZETOFIT } else { SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK };
            p.bitmap = f.GetImage(SIZE { cx: px, cy: px }, flags).ok();
        }
        let mut info = SHFILEINFOW::default();
        // Online-only: name the type from the extension alone, without touching the file.
        let (attrs, how) = if p.online_only {
            (FILE_FLAGS_AND_ATTRIBUTES(d.dwFileAttributes & !ONLINE_ONLY), SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES)
        } else {
            (FILE_FLAGS_AND_ATTRIBUTES(0), SHGFI_TYPENAME)
        };
        if SHGetFileInfoW(PCWSTR(w.as_ptr()), attrs, Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32, how) != 0 {
            let n = info.szTypeName.iter().position(|&c| c == 0).unwrap_or(info.szTypeName.len());
            p.type_name = String::from_utf16_lossy(&info.szTypeName[..n]);
        }
        if found && !is_dir && !p.online_only {
            p.text = text_excerpt(&w[..w.len().saturating_sub(1)], p.size.unwrap_or(0));
        }
    }
    p.path = path;
    p
}

/// The start of a text file, or `None` if it doesn't look like text.
fn text_excerpt(wide_no_nul: &[u16], len: u64) -> Option<String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    let os = OsString::from_wide(wide_no_nul);
    let lossy = os.to_string_lossy();
    let ext = lossy.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let known = TEXT_EXT.contains(&ext.as_str());
    if !known && len > 1 << 20 {
        return None;
    }
    let mut buf = Vec::with_capacity(TEXT_BYTES.min(len as usize));
    std::fs::File::open(os).ok()?.take(TEXT_BYTES as u64).read_to_end(&mut buf).ok()?;
    decode_text(&buf, known)
}

/// UTF-16 (with a BOM) or UTF-8. Not text if it has NUL bytes, unless `known` says it is.
pub fn decode_text(buf: &[u8], known: bool) -> Option<String> {
    if let Some(rest) = buf.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return Some(normalize(&String::from_utf16_lossy(&units)));
    }
    let body = buf.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(buf);
    if !known && body.iter().take(4096).any(|&b| b == 0) {
        return None;
    }
    // A cut in the middle of a character at the end is fine: lossy decoding drops it.
    Some(normalize(&String::from_utf8_lossy(body)))
}

/// Edit controls need `\r\n`; tabs become 4 spaces so code lines up.
fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 16);
    for (i, line) in s.split('\n').enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        out.push_str(&line.trim_end_matches('\r').replace('\t', "    ").replace('\0', ""));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_text_and_refuses_binary() {
        assert_eq!(decode_text(b"a\nb\r\nc\td", false).unwrap(), "a\r\nb\r\nc    d");
        assert_eq!(decode_text(&[0xEF, 0xBB, 0xBF, b'h', b'i'], false).unwrap(), "hi");
        assert_eq!(decode_text(&[0xFF, 0xFE, b'h', 0, b'i', 0], false).unwrap(), "hi");
        assert!(decode_text(b"MZ\0\0\x90", false).is_none());
        assert_eq!(decode_text(b"a\0b", true).unwrap(), "ab");
    }

    #[test]
    fn cloud_placeholders_are_online_only() {
        assert!(is_online_only(0x40_0020)); // RECALL_ON_DATA_ACCESS | ARCHIVE (OneDrive cloud-only)
        assert!(is_online_only(0x4_0400)); // RECALL_ON_OPEN | REPARSE_POINT
        assert!(!is_online_only(0x4_0020)); // EA | ARCHIVE: a local file with extended attributes
        assert!(is_online_only(0x1000)); // OFFLINE
        assert!(!is_online_only(0x20)); // ARCHIVE: a normal file
        assert!(!is_online_only(0x8_0020)); // PINNED | ARCHIVE: "always keep on this device"
    }
}
