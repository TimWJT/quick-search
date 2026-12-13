//! Windows-only pieces: reading NTFS volumes through their USN journal, following live changes,
//! the secured snapshot folder, and a few process helpers.
//!
//! Opening a volume needs admin rights. Nothing here writes to a volume: a drive without a USN
//! journal is reported, not given one.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_HANDLE_EOF, ERROR_JOURNAL_NOT_ACTIVE, ERROR_OPERATION_ABORTED,
    GENERIC_READ, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BEGIN, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetDriveTypeW, GetFileAttributesW, GetLogicalDrives, GetVolumeInformationW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, ReadFile,
    SetFilePointerEx,
};
use windows_sys::Win32::System::IO::{CancelSynchronousIo, DeviceIoControl};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_GET_NTFS_FILE_RECORD, FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL,
};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::index::{Change, EntryMeta, Index, JournalPos};
use crate::mft::{self, DataRun, FixupForm, ParseOutcome, RecordSource};
use crate::usn;

const DRIVE_FIXED: u32 = 3;

/// Compact right away once this many entries are pending or deleted.
pub const COMPACT_AT: u64 = 8192;
/// Compact after [`IDLE_COMPACT`] without changes once this many are pending or deleted.
pub const IDLE_COMPACT_AT: u64 = 1024;
pub const IDLE_COMPACT: Duration = Duration::from_secs(2);

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// Letters of fixed (non-removable, non-network) drives, like `["C:", "D:"]`.
pub fn fixed_drives() -> Vec<String> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:", (b'A' + i) as char))
        .filter(|d| unsafe { GetDriveTypeW(wide(&format!("{d}\\")).as_ptr()) } == DRIVE_FIXED)
        .collect()
}

/// The file system name of a drive like `C:`, e.g. "NTFS".
pub fn filesystem(drive: &str) -> io::Result<String> {
    let mut fs = [0u16; 64];
    let ok = unsafe {
        GetVolumeInformationW(
            wide(&format!("{drive}\\")).as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    let n = fs.iter().position(|&c| c == 0).unwrap_or(fs.len());
    Ok(String::from_utf16_lossy(&fs[..n]))
}

/// An open volume handle, closed on drop.
#[derive(Debug)]
pub struct Volume(HANDLE);

impl Drop for Volume {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

unsafe impl Send for Volume {}

/// A volume's USN journal, from `FSCTL_QUERY_USN_JOURNAL`.
#[derive(Debug, Clone, Copy)]
pub struct JournalInfo {
    pub id: u64,
    pub next_usn: i64,
    /// Records before this have been overwritten.
    pub lowest_valid_usn: i64,
}

impl JournalInfo {
    /// Can the index continue from `pos` without rereading the drive?
    pub fn can_resume_from(&self, pos: JournalPos) -> bool {
        pos.id == self.id && pos.next_usn >= self.lowest_valid_usn && pos.next_usn <= self.next_usn
    }
}

/// Geometry of an NTFS volume, from `FSCTL_GET_NTFS_VOLUME_DATA`.
#[derive(Debug, Clone, Copy)]
pub struct NtfsVolumeData {
    pub bytes_per_sector: usize,
    pub bytes_per_cluster: u64,
    pub record_size: usize,
    pub mft_valid_data_length: u64,
}

impl Volume {
    /// Opens `\\.\C:` for reading. Needs admin.
    pub fn open(drive: &str) -> io::Result<Volume> {
        let h = unsafe {
            CreateFileW(
                wide(&format!(r"\\.\{drive}")).as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        Ok(Volume(h))
    }

    fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> Result<usize, u32> {
        let mut got = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                input.as_ptr() as *const c_void,
                input.len() as u32,
                output.as_mut_ptr() as *mut c_void,
                output.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 { Err(unsafe { GetLastError() }) } else { Ok(got as usize) }
    }

    /// The journal's id and range, or `None` if the volume has no active journal.
    pub fn journal(&self) -> io::Result<Option<JournalInfo>> {
        // USN_JOURNAL_DATA_V0: id u64, first i64, next i64, lowest valid i64, max i64, max size u64, delta u64
        let mut out = [0u8; 56];
        match self.ioctl(FSCTL_QUERY_USN_JOURNAL, &[], &mut out) {
            Ok(_) => {
                Ok(Some(JournalInfo { id: u64_at(&out, 0), next_usn: u64_at(&out, 16) as i64, lowest_valid_usn: u64_at(&out, 24) as i64 }))
            }
            Err(ERROR_JOURNAL_NOT_ACTIVE) => Ok(None),
            Err(e) => Err(io::Error::from_raw_os_error(e as i32)),
        }
    }

    /// Reads journal records from `pos` into `buf`. With `wait`, blocks until there is at
    /// least one (cancel with `CancelSynchronousIo`). Returns the bytes written to `buf`: the
    /// next USN, then records (see [`usn::parse_journal`]).
    pub fn read_journal(&self, pos: JournalPos, wait: bool, buf: &mut [u8]) -> Result<usize, u32> {
        // READ_USN_JOURNAL_DATA_V0: StartUsn, ReasonMask, ReturnOnlyOnClose, Timeout, BytesToWaitFor, UsnJournalID
        let mut input = [0u8; 40];
        input[0..8].copy_from_slice(&pos.next_usn.to_le_bytes());
        input[8..12].copy_from_slice(&usn::WATCH_REASONS.to_le_bytes());
        input[24..32].copy_from_slice(&(wait as u64).to_le_bytes());
        input[32..40].copy_from_slice(&pos.id.to_le_bytes());
        self.ioctl(FSCTL_READ_USN_JOURNAL, &input, buf)
    }

    /// NTFS volume geometry (`FSCTL_GET_NTFS_VOLUME_DATA`).
    pub fn ntfs_volume_data(&self) -> io::Result<NtfsVolumeData> {
        let mut out = [0u8; 96];
        self.ioctl(FSCTL_GET_NTFS_VOLUME_DATA, &[], &mut out).map_err(|e| io::Error::from_raw_os_error(e as i32))?;
        let bytes_per_sector = u32_at(&out, 40) as usize;
        let bytes_per_cluster = u32_at(&out, 44) as u64;
        let record_size = u32_at(&out, 48) as usize;
        let mft_valid_data_length = (u64_at(&out, 56) as i64).max(0) as u64;
        if bytes_per_sector < 512 || bytes_per_cluster == 0 || record_size < 512 {
            return Err(io::Error::other("invalid NTFS volume geometry"));
        }
        Ok(NtfsVolumeData { bytes_per_sector, bytes_per_cluster, record_size, mft_valid_data_length })
    }

    /// Reads one raw MFT file record via `FSCTL_GET_NTFS_FILE_RECORD`.
    /// Returns `Ok(None)` if the record is not in use (Windows returns the highest lower in-use
    /// record when a requested record number is unused).
    pub fn read_raw_file_record(&self, rec_num: u64, record_size: usize) -> io::Result<Option<Vec<u8>>> {
        let input = (rec_num & 0x0000_FFFF_FFFF_FFFF).to_le_bytes();
        let mut out = vec![0u8; 12 + record_size];
        let got = match self.ioctl(FSCTL_GET_NTFS_FILE_RECORD, &input, &mut out) {
            Ok(n) => n,
            Err(ERROR_HANDLE_EOF) => return Ok(None),
            Err(e) => return Err(io::Error::from_raw_os_error(e as i32)),
        };
        if got < 12 {
            return Ok(None);
        }
        let returned_rec = u64_at(&out, 0) & 0x0000_FFFF_FFFF_FFFF;
        if returned_rec != (rec_num & 0x0000_FFFF_FFFF_FFFF) {
            return Ok(None);
        }
        let len = (u32_at(&out, 8) as usize).min(got - 12);
        if len < 48 {
            return Ok(None);
        }
        Ok(Some(out[12..12 + len].to_vec()))
    }

    /// Fetches and parses a single live MFT record (including any `$ATTRIBUTE_LIST` extension
    /// records) via `FSCTL_GET_NTFS_FILE_RECORD`.
    pub fn read_mft_record(&self, rec_num: u64, geom: &NtfsVolumeData) -> io::Result<ParseOutcome> {
        let Some(mut raw) = self.read_raw_file_record(rec_num, geom.record_size)? else {
            return Ok(ParseOutcome::NotInUse);
        };
        Ok(mft::parse_record_outcome(
            rec_num,
            &mut raw,
            RecordSource::Fsctl,
            |ext| self.read_raw_file_record(ext, geom.record_size).ok().flatten(),
            |runs, byte_len| self.read_clusters(runs, byte_len, geom.bytes_per_cluster).ok(),
        ))
    }

    /// Reads sector-aligned bytes at `offset` from the volume.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut new_pos = 0i64;
        let ok = unsafe { SetFilePointerEx(self.0, offset as i64, &mut new_pos, FILE_BEGIN) };
        if ok == 0 {
            return Err(last_error());
        }
        let mut total = 0usize;
        while total < buf.len() {
            let mut got = 0u32;
            let chunk = (buf.len() - total).min(u32::MAX as usize) as u32;
            let ok = unsafe { ReadFile(self.0, buf[total..].as_mut_ptr(), chunk, &mut got, std::ptr::null_mut()) };
            if ok == 0 {
                return Err(last_error());
            }
            if got == 0 {
                break;
            }
            total += got as usize;
        }
        Ok(total)
    }

    /// Reads non-resident cluster runs into a byte buffer truncated to `byte_len`.
    fn read_clusters(&self, runs: &[DataRun], byte_len: usize, bytes_per_cluster: u64) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(byte_len);
        let mut remaining = byte_len;
        for run in runs {
            if remaining == 0 {
                break;
            }
            let run_bytes = (run.clusters.saturating_mul(bytes_per_cluster)) as usize;
            let take = run_bytes.min(remaining);
            match run.lcn {
                None => out.resize(out.len() + take, 0),
                Some(lcn) => {
                    // Round up to a full cluster so the volume read stays sector-aligned.
                    let aligned = take.next_multiple_of(bytes_per_cluster as usize);
                    let mut tmp = vec![0u8; aligned];
                    self.read_at(lcn.saturating_mul(bytes_per_cluster), &mut tmp)?;
                    out.extend_from_slice(&tmp[..take]);
                }
            }
            remaining -= take;
        }
        out.truncate(byte_len);
        Ok(out)
    }

    /// Streams the raw `$MFT` sequentially across its data runs, calling
    /// `push(frn, parent_frn, name_wtf8, attributes, size, mtime, ctime)` for every non-DOS
    /// hard link of every in-use base record. Returns `(entry_count, record0_fixup_form)`.
    pub fn read_mft(&self, mut push: impl FnMut(u64, u64, &[u8], u32, u64, u64, u64)) -> io::Result<(u64, FixupForm)> {
        let geom = self.ntfs_volume_data()?;
        let mut rec0 = self.read_raw_file_record(0, geom.record_size)?.ok_or_else(|| io::Error::other("can't read $MFT record 0"))?;
        let (runs, rec0_form) = mft::parse_mft_data_runs(
            &mut rec0,
            RecordSource::Fsctl,
            |ext| self.read_raw_file_record(ext, geom.record_size).ok().flatten(),
            |r, len| self.read_clusters(r, len, geom.bytes_per_cluster).ok(),
        )
        .map_err(io::Error::other)?;

        let rec_size = geom.record_size;
        let bpc = geom.bytes_per_cluster;
        let max_bytes = geom.mft_valid_data_length;
        // 4 MiB chunk aligned to both cluster and record size.
        let align = (bpc as usize).max(rec_size);
        let chunk_bytes = ((4 << 20) / align).max(1) * align;
        let mut buf = vec![0u8; chunk_bytes];

        let mut bytes_processed = 0u64;
        let mut rec_num = 0u64;
        let mut count = 0u64;
        // On 512 B-cluster volumes where `rec_size > bytes_per_cluster`, a record can straddle
        // two data runs. `carry` holds the partial trailing bytes across run boundaries.
        let mut carry: Vec<u8> = Vec::new();
        let mut emit_slice = |rec_num: u64, slice: &mut [u8], count: &mut u64| {
            if let Some(parsed) = mft::parse_record(
                rec_num,
                slice,
                RecordSource::RawDisk,
                |ext| self.read_raw_file_record(ext, rec_size).ok().flatten(),
                |r, len| self.read_clusters(r, len, bpc).ok(),
            ) {
                for link in &parsed.links {
                    push(parsed.frn, link.parent_frn, &link.name, parsed.attributes, parsed.size, parsed.mtime, parsed.ctime);
                    *count += 1;
                }
            }
        };

        for run in runs {
            if bytes_processed >= max_bytes {
                break;
            }
            let run_bytes = run.clusters.saturating_mul(bpc).min(max_bytes - bytes_processed);
            let Some(lcn) = run.lcn else {
                let total_sparse = carry.len() as u64 + run_bytes;
                let rem = (total_sparse % rec_size as u64) as usize;
                carry.clear();
                carry.resize(rem, 0);
                bytes_processed += run_bytes;
                rec_num += total_sparse / rec_size as u64;
                continue;
            };
            let mut run_off = 0u64;
            while run_off < run_bytes {
                let want = (run_bytes - run_off).min(buf.len() as u64) as usize;
                // Ensure sector alignment for the final partial slice if needed.
                let read_len = want.next_multiple_of(geom.bytes_per_sector).min(buf.len());
                let disk_off = lcn.saturating_mul(bpc) + run_off;
                let got = self.read_at(disk_off, &mut buf[..read_len])?;
                let usable = got.min(want);
                if usable == 0 {
                    break;
                }
                let mut offset = 0usize;
                if !carry.is_empty() {
                    let need = rec_size - carry.len();
                    if usable < need {
                        carry.extend_from_slice(&buf[..usable]);
                        run_off += usable as u64;
                        bytes_processed += usable as u64;
                        continue;
                    }
                    carry.extend_from_slice(&buf[..need]);
                    emit_slice(rec_num, &mut carry, &mut count);
                    carry.clear();
                    rec_num += 1;
                    offset = need;
                }
                let rem = usable - offset;
                let n_recs = rem / rec_size;
                for i in 0..n_recs {
                    let s = offset + i * rec_size;
                    emit_slice(rec_num, &mut buf[s..s + rec_size], &mut count);
                    rec_num += 1;
                }
                let tail_start = offset + n_recs * rec_size;
                if tail_start < usable {
                    carry.extend_from_slice(&buf[tail_start..usable]);
                }
                run_off += usable as u64;
                bytes_processed += usable as u64;
            }
        }
        Ok((count, rec0_form))
    }

    /// Feeds every name on the volume into `push(frn, parent_frn, name, attributes)`.
    /// Returns the number of records read.
    pub fn enumerate(&self, high_usn: i64, mut push: impl FnMut(u64, u64, &[u16], u32)) -> io::Result<u64> {
        let mut buf = vec![0u64; 1 << 17]; // 1 MiB, 8-byte aligned
        let mut name = Vec::<u16>::with_capacity(256);
        let mut start_frn: u64 = 0;
        let mut count = 0u64;
        loop {
            // MFT_ENUM_DATA_V0: StartFileReferenceNumber, LowUsn, HighUsn
            let mut input = [0u8; 24];
            input[..8].copy_from_slice(&start_frn.to_le_bytes());
            input[16..].copy_from_slice(&high_usn.to_le_bytes());
            let out = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };
            let got = match self.ioctl(FSCTL_ENUM_USN_DATA, &input, out) {
                Ok(n) => n,
                Err(ERROR_HANDLE_EOF) => break,
                Err(e) => return Err(io::Error::from_raw_os_error(e as i32)),
            };
            if got <= 8 {
                break;
            }
            start_frn = u64_at(out, 0);
            let mut at = 8;
            while at + 60 <= got {
                let r = &out[at..got];
                let len = u32_at(r, 0) as usize;
                if len < 60 || len > r.len() {
                    break;
                }
                // USN_RECORD_V2
                if u16_at(r, 4) == 2 {
                    let frn = u64_at(r, 8);
                    let parent = u64_at(r, 16);
                    let attrs = u32_at(r, 52);
                    let name_len = u16_at(r, 56) as usize;
                    let name_off = u16_at(r, 58) as usize;
                    if name_off + name_len <= len {
                        name.clear();
                        name.extend(r[name_off..name_off + name_len].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])));
                        push(frn, parent, &name, attrs);
                        count += 1;
                    }
                }
                at += len;
            }
        }
        Ok(count)
    }
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}

// ---- Reading whole drives ------------------------------------------------------------------

/// Why a drive wasn't indexed.
#[derive(Debug)]
pub enum LoadError {
    /// Not NTFS (FAT, exFAT, ReFS…): no USN journal to read. Skipped by design.
    NotNtfs(String),
    /// NTFS, but no active USN journal. Not created here, because that writes to the volume.
    NoJournal,
    /// Opening the volume needs admin.
    AccessDenied,
    /// More drives than the index has room for.
    TooManyVolumes,
    /// Its file system can't be checked from here, like a cloud drive (Google Drive's G:)
    /// that exists only for the signed-in user, not for the service. Skipped.
    Unreadable(io::Error),
    Io(io::Error),
}

impl LoadError {
    /// Skipped by design, as opposed to failed.
    pub fn is_skip(&self) -> bool {
        matches!(self, Self::NotNtfs(_) | Self::NoJournal | Self::Unreadable(_))
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotNtfs(fs) => write!(f, "{fs}, not NTFS: skipped"),
            Self::NoJournal => write!(f, "NTFS without a USN journal: skipped"),
            Self::AccessDenied => write!(f, "access denied: run as administrator"),
            Self::Unreadable(e) => write!(f, "can't check its file system ({e}): skipped"),
            Self::TooManyVolumes => write!(f, "more than {} NTFS drives: skipped", crate::index::MAX_VOLUMES),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

/// How far before the captured USN to replay after a raw `$MFT` scan, so lazily-flushed
/// changes made just before the scan aren't missed.
const PRESCAN_REPLAY_BYTES: i64 = 4 << 20;

/// What loading one drive took.
#[derive(Debug, Clone, Copy)]
pub struct LoadStats {
    pub entries: u64,
    pub read: Duration,
    pub build: Duration,
    /// Which fixup form `FSCTL_GET_NTFS_FILE_RECORD` returned for `$MFT` record 0.
    pub rec0_fixup: FixupForm,
}

/// One drive's records, read from raw `$MFT` but not yet in an index.
#[derive(Debug)]
pub struct DriveRecords {
    frns: Vec<u64>,
    parents: Vec<u64>,
    attrs: Vec<u32>,
    sizes: Vec<u64>,
    mtimes: Vec<u64>,
    ctimes: Vec<u64>,
    names: Vec<u8>,
    ends: Vec<u32>,
    /// Journal position to replay from (`max(lowest_valid_usn, capture - 4 MiB)`).
    replay_from: Option<JournalPos>,
    /// Exact journal position captured before the scan (fallback if replay fails).
    capture: Option<JournalPos>,
    handle: Option<Volume>,
    rec0_fixup: FixupForm,
    read: Duration,
}

fn open_ntfs(drive: &str) -> Result<(Volume, JournalInfo), LoadError> {
    let fs = filesystem(drive).map_err(LoadError::Unreadable)?;
    if !fs.eq_ignore_ascii_case("NTFS") {
        return Err(LoadError::NotNtfs(fs));
    }
    let vol = Volume::open(drive)
        .map_err(|e| if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) { LoadError::AccessDenied } else { LoadError::Io(e) })?;
    let journal = vol.journal().map_err(LoadError::Io)?.ok_or(LoadError::NoJournal)?;
    Ok((vol, journal))
}

/// Reads every entry (with size, dates, and hard links) from a drive's raw `$MFT`.
/// Doesn't touch an index, so drives can be read in parallel.
pub fn read_drive(drive: &str) -> Result<DriveRecords, LoadError> {
    let (vol, journal) = open_ntfs(drive)?;
    let t = Instant::now();
    let replay_usn = journal.next_usn.saturating_sub(PRESCAN_REPLAY_BYTES).max(journal.lowest_valid_usn);
    let mut r = DriveRecords {
        frns: Vec::new(),
        parents: Vec::new(),
        attrs: Vec::new(),
        sizes: Vec::new(),
        mtimes: Vec::new(),
        ctimes: Vec::new(),
        names: Vec::new(),
        ends: Vec::new(),
        replay_from: Some(JournalPos { id: journal.id, next_usn: replay_usn }),
        capture: Some(JournalPos { id: journal.id, next_usn: journal.next_usn }),
        handle: None,
        rec0_fixup: FixupForm::Applied,
        read: Duration::ZERO,
    };
    let keep_ctime = date_created();
    let mut name_overflow = false;
    let (_, rec0_fixup) = vol
        .read_mft(|frn, parent, name, attrs, size, mtime, ctime| {
            let Ok(end) = u32::try_from(r.names.len().saturating_add(name.len())) else {
                name_overflow = true;
                return;
            };
            r.frns.push(frn);
            r.parents.push(parent);
            r.attrs.push(attrs);
            r.sizes.push(size);
            r.mtimes.push(mtime);
            if keep_ctime {
                r.ctimes.push(ctime);
            }
            r.names.extend_from_slice(name);
            r.ends.push(end);
        })
        .map_err(LoadError::Io)?;
    if name_overflow {
        return Err(LoadError::Io(io::Error::other("drive names exceed 4 GiB limit")));
    }
    r.rec0_fixup = rec0_fixup;
    r.handle = Some(vol);
    r.read = t.elapsed();
    Ok(r)
}

impl DriveRecords {
    /// Pushes everything into a loader, finishes it (without compacting) and returns load stats.
    pub fn load_into(self, mut l: crate::VolumeLoader<'_>) -> LoadStats {
        let t = Instant::now();
        l.enable_metadata(date_created());
        l.reserve(self.frns.len(), self.names.len());
        let mut start = 0usize;
        for k in 0..self.frns.len() {
            let end = self.ends[k] as usize;
            l.push_wtf8_with_meta(
                self.frns[k],
                self.parents[k],
                &self.names[start..end],
                self.attrs[k],
                EntryMeta { size: self.sizes[k], mtime: self.mtimes[k], ctime: self.ctimes.get(k).copied().unwrap_or(0) },
            );
            start = end;
        }
        let entries = l.finish_deferred();
        LoadStats { entries, read: self.read, build: t.elapsed(), rec0_fixup: self.rec0_fixup }
    }
}

/// Reads drives in parallel and loads them into `index`, replays the pre-scan USN window so
/// lazily-flushed changes aren't lost, then compacts once. Returns one result per drive.
pub fn load_drives(index: &mut Index, drives: &[String]) -> Vec<Result<LoadStats, LoadError>> {
    let read: Vec<Result<DriveRecords, LoadError>> = std::thread::scope(|s| {
        let hs: Vec<_> = drives.iter().map(|d| s.spawn(move || read_drive(d))).collect();
        hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(LoadError::Io(io::Error::other("reader thread panicked"))))).collect()
    });
    let mut out = Vec::with_capacity(drives.len());
    for (d, r) in drives.iter().zip(read) {
        out.push(r.and_then(|mut recs| {
            if index.volumes.len() >= crate::index::MAX_VOLUMES {
                return Err(LoadError::TooManyVolumes);
            }
            let replay_from = recs.replay_from;
            let capture = recs.capture;
            let handle = recs.handle.take();
            let l = index.load_volume(d);
            let vol = l.volume();
            let mut stats = recs.load_into(l);
            index.set_journal(vol, replay_from);
            if let Some(h) = handle
                && catch_up(index, vol, &h).is_err()
            {
                index.set_journal(vol, capture);
            }
            stats.entries = index.volumes[vol].entries;
            Ok(stats)
        }));
    }
    let t = Instant::now();
    index.compact();
    // Spread the compaction over the drives' build times.
    let n = out.iter().filter(|r| r.is_ok()).count().max(1) as u32;
    for s in out.iter_mut().flatten() {
        s.build += t.elapsed() / n;
    }
    out
}

/// Reads one drive (like `C:`) into `index`.
pub fn load_drive(index: &mut Index, drive: &str) -> Result<LoadStats, LoadError> {
    load_drives(index, &[drive.to_owned()]).pop().unwrap()
}

/// Reads and enriches all USN journal records from `start` up to now without holding any index lock.
fn collect_journal_catch_up(handle: &Volume, mut pos: JournalPos) -> Result<(Vec<Change>, JournalPos), u32> {
    let geom = handle.ntfs_volume_data().ok();
    let mut buf = vec![0u64; 1 << 13]; // 64 KiB, aligned
    let mut changes = Vec::new();
    let mut all = Vec::new();
    loop {
        let out = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };
        let got = handle.read_journal(pos, false, out)?;
        changes.clear();
        let Some(next) = usn::parse_journal(&out[..got], &mut changes) else {
            return Ok((all, pos));
        };
        let (enriched, _) = match &geom {
            Some(g) if !changes.is_empty() => usn::enrich_changes(&changes, |rec| handle.read_mft_record(rec, g)),
            _ => (std::mem::take(&mut changes), 0),
        };
        all.extend(enriched);
        let prev = pos.next_usn;
        pos = JournalPos { id: pos.id, next_usn: next };
        if next == prev || got <= 8 {
            return Ok((all, pos));
        }
    }
}

/// Rereads one volume already in the index (its journal was reset or wrapped). The old
/// entries are dropped and their memory freed.
pub fn reread_volume(index: &RwLock<Index>, vol: usize) -> Result<LoadStats, LoadError> {
    let label = index.read().unwrap().volumes[vol].label.clone();
    let mut recs = read_drive(&label)?; // the slow part, without the lock
    let replay_from = recs.replay_from;
    let capture = recs.capture;
    let handle = recs.handle.take();
    // Run the pre-scan USN replay + MFT enrichment off-lock so queries stay unblocked.
    let replayed = match (handle.as_ref(), replay_from) {
        (Some(h), Some(pos)) => collect_journal_catch_up(h, pos).ok(),
        _ => None,
    };
    let mut ix = index.write().unwrap();
    let l = ix.reload_volume(vol);
    let mut stats = recs.load_into(l);
    let t = Instant::now();
    match replayed {
        Some((changes, pos)) => {
            if !changes.is_empty() {
                ix.apply(vol, &changes);
            }
            ix.set_journal(vol, Some(pos));
        }
        None => {
            ix.set_journal(vol, capture);
        }
    }
    ix.compact();
    stats.entries = ix.volumes[vol].entries;
    stats.build += t.elapsed();
    Ok(stats)
}

/// Applies every journal record from the volume's saved position up to now, without waiting.
/// Returns the number of changes read, or `Err` if the journal can't be read from there
/// (then reread the drive).
pub fn catch_up(index: &mut Index, vol: usize, handle: &Volume) -> Result<u64, u32> {
    let geom = handle.ntfs_volume_data().ok();
    let mut buf = vec![0u64; 1 << 13]; // 64 KiB, aligned
    let mut changes = Vec::new();
    let mut total = 0;
    loop {
        let Some(pos) = index.volumes[vol].journal else {
            return Err(ERROR_JOURNAL_NOT_ACTIVE);
        };
        let out = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };
        let got = handle.read_journal(pos, false, out)?;
        changes.clear();
        let Some(next) = usn::parse_journal(&out[..got], &mut changes) else {
            return Ok(total);
        };
        let (enriched, _) = match &geom {
            Some(g) if !changes.is_empty() => usn::enrich_changes(&changes, |rec| handle.read_mft_record(rec, g)),
            _ => (std::mem::take(&mut changes), 0),
        };
        index.apply(vol, &enriched);
        total += enriched.len() as u64;
        index.set_journal(vol, Some(JournalPos { id: pos.id, next_usn: next }));
        if next == pos.next_usn || got <= 8 {
            return Ok(total);
        }
    }
}

/// How each drive came back at startup.
#[derive(Debug)]
pub enum DriveStart {
    /// From the snapshot, plus this many journal changes since it was saved.
    Resumed {
        changes: u64,
    },
    /// Read from the drive (no snapshot, or the journal couldn't continue from it).
    Read(LoadStats),
    Skipped(LoadError),
    Failed(LoadError),
}

/// Starts from the snapshot at `path` when it matches `drives` and every journal can continue
/// from it; drives that can't are reread. Without a usable snapshot every drive is read.
/// Returns the index, why the snapshot wasn't used (if it wasn't), whether `ctime` was dropped
/// from a loaded snapshot, and one result per drive.
pub fn start(path: Option<&Path>, drives: &[String]) -> (Index, Option<String>, bool, Vec<(String, DriveStart)>) {
    let snap = match path {
        None => Err("not asked for".to_owned()),
        Some(p) if !p.exists() => Err("none saved yet".to_owned()),
        Some(p) => match owned_by_admins(p) {
            Ok(true) => Index::load_snapshot(p).map_err(|e| e.to_string()),
            Ok(false) => Err("not owned by SYSTEM or Administrators, so not trusted".to_owned()),
            Err(e) => Err(e.to_string()),
        },
    };
    // Only expect NTFS drives that are actually indexable (openable with an active USN journal),
    // capped at MAX_VOLUMES, so a skipped NTFS drive doesn't invalidate the snapshot every boot.
    let ntfs: Vec<String> = drives.iter().filter(|d| open_ntfs(d).is_ok()).take(crate::index::MAX_VOLUMES).cloned().collect();
    let snap = snap.and_then(|ix| {
        if !ix.has_metadata() {
            return Err("snapshot has no sizes or dates (pre-M4)".to_owned());
        }
        // Turned on since the save: only a reread fills date created. (Turned off: the caller
        // drops the column, no reread needed.)
        if date_created() && !ix.has_ctime() {
            return Err("snapshot has no dates created (the setting was turned on)".to_owned());
        }
        let mut have: Vec<String> = ix.volumes.iter().map(|v| v.label.to_ascii_uppercase()).collect();
        let mut want: Vec<String> = ntfs.iter().map(|d| d.to_ascii_uppercase()).collect();
        have.sort();
        want.sort();
        if have == want { Ok(ix) } else { Err(format!("drives changed (saved {have:?}, now {want:?})")) }
    });

    let mut ix = match snap {
        Ok(ix) => ix,
        Err(why) => {
            let mut ix = Index::new();
            let res = load_drives(&mut ix, drives);
            let out = drives.iter().cloned().zip(res.into_iter().map(|r| match r {
                Ok(s) => DriveStart::Read(s),
                Err(e) if e.is_skip() => DriveStart::Skipped(e),
                Err(e) => DriveStart::Failed(e),
            }));
            return (ix, Some(why), false, out.collect());
        }
    };

    // Date created was turned off since the snapshot: drop it now, before catch-up/compaction.
    let dropped_ctime = if !date_created() && ix.has_ctime() {
        ix.drop_ctime();
        true
    } else {
        false
    };

    let mut out = Vec::new();
    let lock = RwLock::new(std::mem::take(&mut ix));
    for d in drives {
        let Some(vol) = lock.read().unwrap().volume_index(d) else {
            // Not NTFS (the snapshot only holds NTFS drives): report why.
            let why = match open_ntfs(d) {
                Err(e) => e,
                Ok(_) => LoadError::Io(io::Error::other("missing from the snapshot")),
            };
            out.push((d.clone(), if why.is_skip() { DriveStart::Skipped(why) } else { DriveStart::Failed(why) }));
            continue;
        };
        let resumed = (|| {
            let (handle, info) = open_ntfs(d).ok()?;
            let mut ix = lock.write().unwrap();
            let pos = ix.volumes[vol].journal?;
            // If the journal backlog exceeds 64 MiB (~500k+ records), a fresh 3 s raw $MFT
            // scan is faster than hundreds of thousands of per-record FSCTLs.
            const MAX_CATCHUP_BYTES: i64 = 64 << 20;
            if !info.can_resume_from(pos) || info.next_usn.saturating_sub(pos.next_usn) > MAX_CATCHUP_BYTES {
                return None;
            }
            catch_up(&mut ix, vol, &handle).ok()
        })();
        let r = match resumed {
            Some(changes) => DriveStart::Resumed { changes },
            None => match reread_volume(&lock, vol) {
                Ok(s) => DriveStart::Read(s),
                Err(e) if e.is_skip() => DriveStart::Skipped(e),
                Err(e) => DriveStart::Failed(e),
            },
        };
        out.push((d.clone(), r));
    }
    let mut ix = lock.into_inner().unwrap();
    if ix.churn() >= IDLE_COMPACT_AT {
        ix.compact();
    }
    (ix, None, dropped_ctime, out)
}

// ---- Following live changes ----------------------------------------------------------------

#[derive(Debug, Default)]
struct Shared {
    stop: AtomicBool,
    /// Journal changes applied so far.
    applied: AtomicU64,
    /// Milliseconds since `epoch` of the last applied change.
    last_change_ms: AtomicU64,
    /// Volumes reread because their journal couldn't continue.
    rereads: AtomicU64,
    /// A watcher or the compactor panicked. The index lock may be poisoned and a batch
    /// half-applied, so the index can't be trusted: the owner should restart (see
    /// [`Watcher::failed`]).
    failed: AtomicBool,
}

/// The text of a caught panic.
pub fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

/// Runs `f`; on a panic logs it and sets `shared.failed` instead of unwinding further.
fn guarded(name: &str, shared: &Shared, log: &dyn Fn(String), f: impl FnOnce()) {
    if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        log(format!("{name} panicked: {}", panic_text(&*p)));
        shared.failed.store(true, Ordering::SeqCst);
    }
}

/// Follows every volume's USN journal on its own thread and applies changes to the index as
/// they happen. Also compacts when changes pile up or after a quiet spell. Stops on drop.
#[derive(Debug)]
pub struct Watcher {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Watcher {
    /// Starts one thread per volume in the index that has a journal position, plus one for
    /// compaction. `log` receives one line per notable event (reread, error).
    pub fn start(index: Arc<RwLock<Index>>, log: impl Fn(String) + Send + Sync + 'static) -> Watcher {
        let shared = Arc::new(Shared::default());
        let log = Arc::new(log);
        let epoch = Instant::now();
        let vols: Vec<(usize, String)> = index.read().unwrap().volumes.iter().enumerate().map(|(k, v)| (k, v.label.clone())).collect();
        let mut threads = Vec::new();
        for (vol, label) in vols {
            let (index, shared, log) = (index.clone(), shared.clone(), log.clone());
            threads.push(
                std::thread::Builder::new()
                    .name(format!("usn {label}"))
                    .spawn(move || {
                        guarded(&format!("the {label} watcher"), &shared, &*log, || {
                            watch_volume(&index, vol, &label, &shared, epoch, &*log)
                        })
                    })
                    .expect("spawn watcher"),
            );
        }
        let (ix, sh, lg) = (index.clone(), shared.clone(), log.clone());
        threads.push(
            std::thread::Builder::new()
                .name("compact".into())
                .spawn(move || {
                    guarded("the compactor", &sh, &*lg, || {
                        while !sh.stop.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(250));
                            let quiet = (epoch.elapsed().as_millis() as u64).saturating_sub(sh.last_change_ms.load(Ordering::Relaxed));
                            if quiet >= IDLE_COMPACT.as_millis() as u64 && ix.read().unwrap().churn() >= IDLE_COMPACT_AT {
                                let mut g = ix.write().unwrap();
                                g.compact();
                                lg(format!(
                                    "compacted (idle): index {:.1} MB, process {:.1} MB",
                                    g.memory_bytes() as f64 / 1e6,
                                    private_bytes() as f64 / 1e6
                                ));
                            }
                        }
                    })
                })
                .expect("spawn compactor"),
        );
        Watcher { shared, threads }
    }

    /// Journal changes applied since the watcher started.
    pub fn applied(&self) -> u64 {
        self.shared.applied.load(Ordering::Relaxed)
    }

    /// True once a watcher thread or the compactor panicked. The index may be poisoned or
    /// half-updated and live changes have stopped; restart the process.
    pub fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::SeqCst)
    }

    pub fn rereads(&self) -> u64 {
        self.shared.rereads.load(Ordering::Relaxed)
    }

    /// Stops every thread, waits for them, and returns how far they changed the index: journal
    /// changes applied plus drives read again, both counted after the last thread has finished.
    pub fn stop(mut self) -> u64 {
        self.stop_inner();
        self.applied() + self.rereads()
    }

    fn stop_inner(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        // A watcher blocked in FSCTL_READ_USN_JOURNAL only wakes when cancelled. Cancel until
        // it's out: a cancel that lands between two reads does nothing.
        while self.threads.iter().any(|t| !t.is_finished()) {
            for t in &self.threads {
                if !t.is_finished() {
                    unsafe { CancelSynchronousIo(t.as_raw_handle() as HANDLE) };
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn watch_volume(index: &RwLock<Index>, vol: usize, label: &str, shared: &Shared, epoch: Instant, log: &dyn Fn(String)) {
    let mut buf = vec![0u64; 1 << 13]; // 64 KiB, aligned
    let mut changes: Vec<Change> = Vec::new();
    let mut handle: Option<(Volume, Option<NtfsVolumeData>)> = None;
    let mut failures = 0u32;
    while !shared.stop.load(Ordering::Relaxed) {
        if handle.is_none() {
            match Volume::open(label) {
                Ok(h) => {
                    let geom = h.ntfs_volume_data().ok();
                    handle = Some((h, geom));
                }
                Err(e) => {
                    log(format!("{label}: can't open the volume to follow changes: {e}"));
                    backoff(shared, &mut failures);
                    continue;
                }
            }
        }
        let (h, geom) = handle.as_ref().unwrap();
        let pos = index.read().unwrap().volumes[vol].journal;
        let res = match pos {
            Some(pos) => {
                let out = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };
                h.read_journal(pos, true, out).map(|got| (pos, got))
            }
            None => Err(ERROR_JOURNAL_NOT_ACTIVE),
        };
        match res {
            Ok((pos, got)) => {
                failures = 0;
                changes.clear();
                let out = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, got) };
                let Some(next) = usn::parse_journal(out, &mut changes) else {
                    continue;
                };
                // Refresh sizes, dates and hard links off-lock before taking the write lock.
                let (enriched, unparsable) = match geom {
                    Some(g) if !changes.is_empty() => usn::enrich_changes(&changes, |rec| h.read_mft_record(rec, g)),
                    _ => (std::mem::take(&mut changes), 0),
                };
                if unparsable > 0 {
                    log(format!("{label}: {unparsable} MFT record(s) couldn't be parsed during live refresh; fell back to USN"));
                }
                let mut ix = index.write().unwrap();
                if ix.volumes[vol].journal != Some(pos) {
                    continue; // reread meanwhile
                }
                if ix.apply(vol, &enriched) {
                    shared.last_change_ms.store(epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
                }
                ix.set_journal(vol, Some(JournalPos { id: pos.id, next_usn: next }));
                shared.applied.fetch_add(enriched.len() as u64, Ordering::Relaxed);
                if ix.churn() >= COMPACT_AT {
                    ix.compact();
                    log(format!(
                        "compacted: index {:.1} MB, process {:.1} MB",
                        ix.memory_bytes() as f64 / 1e6,
                        private_bytes() as f64 / 1e6
                    ));
                }
            }
            Err(ERROR_OPERATION_ABORTED) => {} // cancelled by stop(); the loop checks
            Err(e) => {
                if shared.stop.load(Ordering::Relaxed) {
                    break;
                }
                // The journal was deleted, recreated or wrapped past us: read the drive again.
                log(format!("{label}: journal can't continue (error {e}), reading the drive again"));
                handle = None;
                match reread_volume(index, vol) {
                    Ok(s) => {
                        shared.rereads.fetch_add(1, Ordering::Relaxed);
                        shared.last_change_ms.store(epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
                        log(format!("{label}: reread {} entries in {} ms", s.entries, (s.read + s.build).as_millis()));
                        failures = 0;
                    }
                    Err(e) => {
                        log(format!("{label}: reread failed: {e}"));
                        backoff(shared, &mut failures);
                    }
                }
            }
        }
    }
}

/// Waits 1 s, 2 s, 4 s… up to a minute, or until stopped.
fn backoff(shared: &Shared, failures: &mut u32) {
    let wait = Duration::from_secs(1 << (*failures).min(6)).min(Duration::from_secs(60));
    *failures += 1;
    let until = Instant::now() + wait;
    while Instant::now() < until && !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---- The snapshot folder -------------------------------------------------------------------

/// SYSTEM and Administrators full control, nobody else, not inherited from `ProgramData`
/// (whose default lets Users create files in subfolders).
const SNAPSHOT_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// `%ProgramData%\QuickSearch`, created or re-secured so only SYSTEM and Administrators can use
/// it. Refused if it is a link, or owned by anyone else (a user could have made it first).
pub fn snapshot_dir() -> io::Result<PathBuf> {
    // Unelevated, CreateDirectory would succeed (Users may create folders in ProgramData) and
    // leave a folder owned by the user, which the service then refuses. So don't try.
    if !is_elevated() {
        return Err(io::Error::other("the snapshot folder is only used by an elevated process or the service"));
    }
    let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    let dir = base.join("QuickSearch");
    secure_dir(&dir)?;
    Ok(dir)
}

static DATE_CREATED: AtomicBool = AtomicBool::new(true);

/// Whether date created is indexed (`date_created` in `service.ini`, on by default). Set once
/// at service start, before the index is loaded.
pub fn date_created() -> bool {
    DATE_CREATED.load(Ordering::Relaxed)
}

pub fn set_date_created(on: bool) {
    DATE_CREATED.store(on, Ordering::Relaxed);
}

/// `service.ini` in [`snapshot_dir`]: `key = value` lines, `#` comments.
pub fn service_ini_path() -> io::Result<PathBuf> {
    Ok(snapshot_dir()?.join("service.ini"))
}

/// Reads `date_created` from `service.ini`. Missing file, unknown value, or a file not owned by
/// SYSTEM or Administrators (so not set by an admin): on.
pub fn read_date_created_setting() -> bool {
    let Ok(p) = service_ini_path() else { return true };
    if !owned_by_admins(&p).unwrap_or(false) {
        return true;
    }
    let Ok(text) = std::fs::read_to_string(&p) else { return true };
    parse_date_created(&text)
}

/// The `date_created` value in `service.ini` text (on unless it says `false`, `off`, `no` or `0`).
pub fn parse_date_created(text: &str) -> bool {
    let mut on = true;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("");
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("date_created")
        {
            on = !matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "off" | "no" | "0");
        }
    }
    on
}

/// The snapshot file in [`snapshot_dir`].
pub fn snapshot_path() -> io::Result<PathBuf> {
    Ok(snapshot_dir()?.join("index.qfi"))
}

struct LocalMem(*mut c_void);
impl Drop for LocalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LocalFree(self.0) };
        }
    }
}

/// A security descriptor from SDDL, freed on drop.
fn descriptor(sddl: &str) -> io::Result<LocalMem> {
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(sddl).as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut())
    };
    if ok == 0 {
        return Err(last_error());
    }
    Ok(LocalMem(sd))
}

fn secure_dir(dir: &Path) -> io::Result<()> {
    let w = wide_path(dir);
    let sd = descriptor(SNAPSHOT_SDDL)?;
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: 0 };
    if unsafe { CreateDirectoryW(w.as_ptr(), &sa) } != 0 {
        return Ok(()); // new, with the right ACL from the start
    }
    if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
        return Err(last_error());
    }
    let attrs = unsafe { GetFileAttributesW(w.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Err(last_error());
    }
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 || attrs & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(io::Error::other(format!("{} is a link or a file, not a folder: not used", dir.display())));
    }
    if !owned_by_admins(dir)? {
        return Err(io::Error::other(format!(
            "{} is owned by someone other than SYSTEM or Administrators: not used (delete it to fix)",
            dir.display()
        )));
    }
    // Reapply the ACL every time, in case it was changed.
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl = std::ptr::null_mut();
    if unsafe { GetSecurityDescriptorDacl(sd.0, &mut present, &mut dacl, &mut defaulted) } == 0 {
        return Err(last_error());
    }
    let err = unsafe {
        SetNamedSecurityInfoW(
            w.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null_mut(),
        )
    };
    if err != 0 {
        return Err(io::Error::from_raw_os_error(err as i32));
    }
    Ok(())
}

/// True if the file or folder's owner is SYSTEM or Administrators.
pub fn owned_by_admins(path: &Path) -> io::Result<bool> {
    let w = wide_path(path);
    let mut owner: PSID = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let err = unsafe {
        GetNamedSecurityInfoW(
            w.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    if err != 0 {
        return Err(io::Error::from_raw_os_error(err as i32));
    }
    let _sd = LocalMem(sd);
    let mut s: *mut u16 = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(owner, &mut s) } == 0 {
        return Err(last_error());
    }
    let _s = LocalMem(s as *mut c_void);
    let len = (0..).take_while(|&i| unsafe { *s.add(i) } != 0).count();
    let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s, len) });
    Ok(sid == "S-1-5-18" || sid == "S-1-5-32-544")
}

// ---- Process helpers -----------------------------------------------------------------------

/// True if this process runs with admin rights.
pub fn is_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut el = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok =
            GetTokenInformation(token, TokenElevation, &mut el as *mut _ as *mut c_void, size_of::<TOKEN_ELEVATION>() as u32, &mut len);
        CloseHandle(token);
        ok != 0 && el.TokenIsElevated != 0
    }
}

/// This process's private bytes.
pub fn private_bytes() -> u64 {
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut _, c.cb) == 0 {
            return 0;
        }
        c.PrivateUsage as u64
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn date_created_setting() {
        use super::parse_date_created as p;
        assert!(p(""));
        assert!(p("date_created = true
"));
        assert!(!p("date_created = false
"));
        assert!(!p("# comment
  Date_Created=off  # why
"));
        assert!(
            p("date_created = maybe
"),
            "unknown values keep it on"
        );
    }

    use super::*;

    #[test]
    fn a_panicking_watcher_is_caught_and_marked_failed() {
        let shared = Shared::default();
        let lines = std::sync::Mutex::new(Vec::new());
        guarded("test", &shared, &|l| lines.lock().unwrap().push(l), || panic!("boom {}", 7));
        assert!(shared.failed.load(Ordering::SeqCst));
        assert_eq!(*lines.lock().unwrap(), ["test panicked: boom 7"]);
        let fine = Shared::default();
        guarded("test", &fine, &|_| {}, || {});
        assert!(!fine.failed.load(Ordering::SeqCst));
    }
}
