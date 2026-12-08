//! Raw NTFS `$MFT` record parser (platform-independent).
//!
//! Reads `FILE` records straight from `$MFT` extents or `FSCTL_GET_NTFS_FILE_RECORD`:
//! - validates and applies Update Sequence Array (USA) fixups
//! - decodes non-resident `$DATA` mapping-pairs (data runs)
//! - extracts `$STANDARD_INFORMATION` (timestamps, attributes), all non-DOS `$FILE_NAME`
//!   links (skipping namespace 2 = DOS 8.3), and unnamed `$DATA` size
//! - follows `$ATTRIBUTE_LIST` (resident or non-resident) into extension records

use quicksearch_proto::wtf8;

/// Attribute type codes in NTFS MFT records.
const ATTR_STANDARD_INFORMATION: u32 = 0x10;
const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_END: u32 = 0xFFFF_FFFF;

/// MFT record header flags.
const RECORD_IN_USE: u16 = 0x0001;
const RECORD_IS_DIR: u16 = 0x0002;

/// `$FILE_NAME` namespace 2 is DOS 8.3 short name — skipped by design.
const NAMESPACE_DOS: u8 = 2;

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// One non-DOS name (hard link) of an MFT record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MftLink {
    pub parent_frn: u64,
    /// WTF-8 encoded file or folder name.
    pub name: Vec<u8>,
}

/// Parsed metadata and hard links for one in-use base MFT record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MftRecord {
    /// Full 64-bit File Reference Number: `(sequence_number << 48) | record_number`.
    pub frn: u64,
    pub is_dir: bool,
    /// Win32 `FILE_ATTRIBUTE_*` bits (always includes `FILE_ATTRIBUTE_DIRECTORY` when `is_dir`).
    pub attributes: u32,
    /// Logical file size in bytes (`0` for directories).
    pub size: u64,
    /// Last modification time as Windows FILETIME (100 ns ticks since 1601-01-01 UTC).
    pub mtime: u64,
    /// Creation time as Windows FILETIME (100 ns ticks since 1601-01-01 UTC).
    pub ctime: u64,
    /// Every non-DOS `$FILE_NAME` link on this record.
    pub links: Vec<MftLink>,
}

/// One extent from an NTFS non-resident attribute's mapping pairs (data runs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataRun {
    /// Starting Logical Cluster Number on the volume, or `None` for a sparse run.
    pub lcn: Option<u64>,
    /// Length of the run in clusters.
    pub clusters: u64,
}

#[inline]
fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

#[inline]
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

#[inline]
fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}

/// NTFS always protects every 512-byte block with the Update Sequence Array (USA),
/// regardless of the physical disk's sector size (even on 4Kn drives).
pub const FIXUP_STRIDE: usize = 512;

/// Where an MFT record buffer came from, which controls USA fixup validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordSource {
    /// Raw on-disk `$MFT` read: every 512-byte block tail must equal the USN.
    RawDisk,
    /// `FSCTL_GET_NTFS_FILE_RECORD`: Windows may return either raw (USN-stamped) or
    /// already-fixed-up cached records.
    Fsctl,
}

/// Which form `apply_fixup` saw on the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixupForm {
    /// Block tails held the USN and were restored from the USA.
    Applied,
    /// Block tails already held the original bytes from the USA (FSCTL cache form).
    AlreadyFixed,
}

/// Three-way parse result so live refresh can distinguish deleted records from unparsable ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseOutcome {
    Parsed(MftRecord),
    NotInUse,
    Unparsable,
}

/// Validates the `FILE` signature and applies the Update Sequence Array (USA) fixup in place.
/// Returns `None` if the record header or USA is corrupt/incomplete.
pub fn apply_fixup(rec: &mut [u8], source: RecordSource) -> Option<FixupForm> {
    if rec.len() < FIXUP_STRIDE || rec.len() % FIXUP_STRIDE != 0 || &rec[0..4] != b"FILE" {
        return None;
    }
    let usa_off = u16_at(rec, 4) as usize;
    let usa_cnt = u16_at(rec, 6) as usize;
    let blocks = rec.len() / FIXUP_STRIDE;
    if usa_cnt != blocks + 1 {
        return None;
    }
    let usa_bytes = usa_cnt * 2;
    if usa_off + usa_bytes > rec.len() {
        return None;
    }
    let usn = u16_at(rec, usa_off);
    let all_usn = (0..blocks).all(|s| u16_at(rec, (s + 1) * FIXUP_STRIDE - 2) == usn);
    if all_usn {
        for s in 0..blocks {
            let end_off = (s + 1) * FIXUP_STRIDE - 2;
            let orig = u16_at(rec, usa_off + 2 + s * 2);
            rec[end_off..end_off + 2].copy_from_slice(&orig.to_le_bytes());
        }
        return Some(FixupForm::Applied);
    }
    if source == RecordSource::Fsctl {
        let all_fixed = (0..blocks).all(|s| {
            let end_off = (s + 1) * FIXUP_STRIDE - 2;
            let tail = u16_at(rec, end_off);
            let orig = u16_at(rec, usa_off + 2 + s * 2);
            tail == orig
        });
        if all_fixed {
            return Some(FixupForm::AlreadyFixed);
        }
    }
    None
}

/// Decodes NTFS non-resident mapping pairs (data runs) into `(lcn, clusters)` extents.
pub fn parse_data_runs(bytes: &[u8]) -> Vec<DataRun> {
    let mut runs = Vec::new();
    let mut pos = 0usize;
    let mut prev_lcn: i64 = 0;

    while pos < bytes.len() {
        let header = bytes[pos];
        if header == 0 {
            break;
        }
        pos += 1;
        let len_size = (header & 0x0F) as usize;
        let off_size = ((header >> 4) & 0x0F) as usize;
        if len_size == 0 || len_size > 8 || off_size > 8 || pos + len_size + off_size > bytes.len() {
            break;
        }

        let mut clusters: u64 = 0;
        for i in 0..len_size {
            clusters |= (bytes[pos + i] as u64) << (i * 8);
        }
        pos += len_size;

        if off_size == 0 {
            // Sparse run
            runs.push(DataRun { lcn: None, clusters });
        } else {
            let mut delta: i64 = 0;
            for i in 0..off_size {
                delta |= (bytes[pos + i] as i64) << (i * 8);
            }
            // Sign-extend if the top byte's high bit is set.
            if off_size < 8 && (bytes[pos + off_size - 1] & 0x80) != 0 {
                delta |= !0i64 << (off_size * 8);
            }
            pos += off_size;
            prev_lcn = prev_lcn.wrapping_add(delta);
            if prev_lcn < 0 {
                break;
            }
            runs.push(DataRun { lcn: Some(prev_lcn as u64), clusters });
        }
    }
    runs
}

/// Extracts all unnamed `$DATA` runs from record 0 (`$MFT`), following `$ATTRIBUTE_LIST`
/// extension records via `read_ext` if `$MFT` itself is heavily fragmented.
/// Also returns which fixup form record 0 came back in.
pub fn parse_mft_data_runs(
    rec0: &mut [u8],
    source: RecordSource,
    mut read_ext: impl FnMut(u64) -> Option<Vec<u8>>,
    mut read_clusters: impl FnMut(&[DataRun], usize) -> Option<Vec<u8>>,
) -> Result<(Vec<DataRun>, FixupForm), &'static str> {
    let form = apply_fixup(rec0, source).ok_or("corrupt $MFT record 0 fixup")?;
    let mut extents: Vec<(u64, Vec<DataRun>)> = Vec::new();
    let mut ext_records: Vec<u64> = Vec::new();

    collect_data_runs_in_record(rec0, &mut extents, Some(&mut ext_records), &mut read_clusters);

    ext_records.sort_unstable();
    ext_records.dedup();
    for ext_num in ext_records {
        if ext_num == 0 {
            continue;
        }
        if let Some(mut buf) = read_ext(ext_num)
            && apply_fixup(&mut buf, RecordSource::Fsctl).is_some()
            && is_valid_extension(&buf, 0)
        {
            collect_data_runs_in_record(&buf, &mut extents, None, &mut read_clusters);
        }
    }

    if extents.is_empty() {
        return Err("$MFT record 0 has no non-resident $DATA runs");
    }
    extents.sort_unstable_by_key(|(vcn, _)| *vcn);
    let mut all = Vec::new();
    for (_, runs) in extents {
        all.extend(runs);
    }
    Ok((all, form))
}

fn collect_data_runs_in_record(
    rec: &[u8],
    extents: &mut Vec<(u64, Vec<DataRun>)>,
    mut ext_records: Option<&mut Vec<u64>>,
    read_clusters: &mut impl FnMut(&[DataRun], usize) -> Option<Vec<u8>>,
) {
    let mut at = u16_at(rec, 20) as usize;
    while at + 8 <= rec.len() {
        let attr_type = u32_at(rec, at);
        if attr_type == ATTR_END {
            break;
        }
        let attr_len = u32_at(rec, at + 4) as usize;
        if attr_len < 16 || at + attr_len > rec.len() {
            break;
        }
        let attr = &rec[at..at + attr_len];
        let non_resident = attr[8] != 0;
        let name_len = attr[9] as usize;

        if attr_type == ATTR_DATA && name_len == 0 && non_resident && attr.len() >= 64 {
            let lowest_vcn = u64_at(attr, 16);
            let runs_off = u16_at(attr, 32) as usize;
            if runs_off < attr.len() {
                let runs = parse_data_runs(&attr[runs_off..]);
                if !runs.is_empty() {
                    extents.push((lowest_vcn, runs));
                }
            }
        } else if attr_type == ATTR_ATTRIBUTE_LIST
            && let Some(exts) = ext_records.as_deref_mut()
        {
            collect_attr_list_refs(attr, |t, _| t == ATTR_DATA, exts, read_clusters);
        }

        at += attr_len;
    }
}

/// Parses one MFT record. `rec` is modified in place for USA fixup.
///
/// - Returns `None` for unused records, extension records (`base_file_record != 0`), corrupt
///   records, or records with no non-DOS `$FILE_NAME`.
/// - When `$ATTRIBUTE_LIST` references extension records for `$STANDARD_INFORMATION`,
///   `$FILE_NAME`, or `$DATA`, calls `read_ext(ext_rec_num)` to fetch them.
/// - When `$ATTRIBUTE_LIST` is itself non-resident, calls `read_clusters(runs, byte_len)` to
///   fetch its contents.
pub fn parse_record(
    rec_num: u64,
    rec: &mut [u8],
    source: RecordSource,
    read_ext: impl FnMut(u64) -> Option<Vec<u8>>,
    read_clusters: impl FnMut(&[DataRun], usize) -> Option<Vec<u8>>,
) -> Option<MftRecord> {
    match parse_record_outcome(rec_num, rec, source, read_ext, read_clusters) {
        ParseOutcome::Parsed(m) => Some(m),
        ParseOutcome::NotInUse | ParseOutcome::Unparsable => None,
    }
}

/// Like [`parse_record`], but distinguishes unused records (`NotInUse`) from corrupt or
/// incomplete ones (`Unparsable`).
pub fn parse_record_outcome(
    rec_num: u64,
    rec: &mut [u8],
    source: RecordSource,
    mut read_ext: impl FnMut(u64) -> Option<Vec<u8>>,
    mut read_clusters: impl FnMut(&[DataRun], usize) -> Option<Vec<u8>>,
) -> ParseOutcome {
    if apply_fixup(rec, source).is_none() {
        return ParseOutcome::Unparsable;
    }
    let flags = u16_at(rec, 22);
    if flags & RECORD_IN_USE == 0 {
        return ParseOutcome::NotInUse;
    }
    // Skip extension records; they are read through their base record's $ATTRIBUTE_LIST.
    let base_ref = u64_at(rec, 32);
    if base_ref != 0 {
        return ParseOutcome::Unparsable;
    }

    let seq = u16_at(rec, 16) as u64;
    let frn = (seq << 48) | (rec_num & 0x0000_FFFF_FFFF_FFFF);
    let is_dir = flags & RECORD_IS_DIR != 0;

    let mut acc = RecordAcc::default();
    let mut ext_records = Vec::new();
    let mut wide_buf = Vec::new();

    parse_record_attrs(rec, &mut acc, Some(&mut ext_records), &mut wide_buf, &mut read_clusters);

    if !ext_records.is_empty() {
        ext_records.sort_unstable();
        ext_records.dedup();
        for ext_num in ext_records {
            if ext_num == rec_num {
                continue;
            }
            if let Some(mut buf) = read_ext(ext_num)
                && apply_fixup(&mut buf, RecordSource::Fsctl).is_some()
                && is_valid_extension(&buf, rec_num)
            {
                parse_record_attrs(&buf, &mut acc, None, &mut wide_buf, &mut read_clusters);
            }
        }
    }

    if acc.links.is_empty() {
        return ParseOutcome::Unparsable;
    }

    // Deduplicate links in case an attribute list + base record overlapped.
    if acc.links.len() > 1 {
        let mut i = 0;
        while i < acc.links.len() {
            let mut j = i + 1;
            while j < acc.links.len() {
                if (acc.links[i].parent_frn & 0x0000_FFFF_FFFF_FFFF) == (acc.links[j].parent_frn & 0x0000_FFFF_FFFF_FFFF)
                    && acc.links[i].name == acc.links[j].name
                {
                    acc.links.swap_remove(j);
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
    }

    let mut attributes = if acc.has_si { acc.si_attrs } else { acc.fn_attrs };
    if is_dir {
        attributes |= FILE_ATTRIBUTE_DIRECTORY;
    } else {
        attributes &= !FILE_ATTRIBUTE_DIRECTORY;
    }
    let size = if is_dir {
        0
    } else if acc.has_data_size {
        acc.data_size
    } else {
        acc.fn_size
    };
    let mtime = if acc.has_si { acc.si_mtime } else { acc.fn_mtime };
    let ctime = if acc.has_si { acc.si_ctime } else { acc.fn_ctime };

    ParseOutcome::Parsed(MftRecord { frn, is_dir, attributes, size, mtime, ctime, links: acc.links })
}

/// True if an extension record is in use and its `base_file_record` points back to `base_rec`.
fn is_valid_extension(rec: &[u8], base_rec: u64) -> bool {
    let flags = u16_at(rec, 22);
    let base_ref = u64_at(rec, 32) & 0x0000_FFFF_FFFF_FFFF;
    flags & RECORD_IN_USE != 0 && base_ref == (base_rec & 0x0000_FFFF_FFFF_FFFF)
}

#[derive(Default)]
struct RecordAcc {
    has_si: bool,
    si_ctime: u64,
    si_mtime: u64,
    si_attrs: u32,
    has_data_size: bool,
    data_size: u64,
    fn_ctime: u64,
    fn_mtime: u64,
    fn_size: u64,
    fn_attrs: u32,
    links: Vec<MftLink>,
}

fn parse_record_attrs(
    rec: &[u8],
    acc: &mut RecordAcc,
    mut ext_records: Option<&mut Vec<u64>>,
    wide_buf: &mut Vec<u16>,
    read_clusters: &mut impl FnMut(&[DataRun], usize) -> Option<Vec<u8>>,
) {
    let mut at = u16_at(rec, 20) as usize;
    while at + 8 <= rec.len() {
        let attr_type = u32_at(rec, at);
        if attr_type == ATTR_END {
            break;
        }
        let attr_len = u32_at(rec, at + 4) as usize;
        if attr_len < 16 || at + attr_len > rec.len() {
            break;
        }
        let attr = &rec[at..at + attr_len];
        let non_resident = attr[8] != 0;
        let name_len = attr[9] as usize;

        match attr_type {
            ATTR_STANDARD_INFORMATION if !non_resident => {
                if let Some(val) = resident_value(attr)
                    && val.len() >= 36
                {
                    acc.has_si = true;
                    acc.si_ctime = u64_at(val, 0);
                    acc.si_mtime = u64_at(val, 8);
                    acc.si_attrs = u32_at(val, 32);
                }
            }
            ATTR_FILE_NAME if !non_resident => {
                if let Some(val) = resident_value(attr)
                    && val.len() >= 66
                {
                    let parent_frn = u64_at(val, 0);
                    let ctime = u64_at(val, 8);
                    let mtime = u64_at(val, 16);
                    let real_size = u64_at(val, 48);
                    let fn_attrs = u32_at(val, 56);
                    let n_chars = val[64] as usize;
                    let namespace = val[65];

                    if namespace != NAMESPACE_DOS && n_chars > 0 && 66 + n_chars * 2 <= val.len() {
                        wide_buf.clear();
                        wide_buf.extend(val[66..66 + n_chars * 2].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])));
                        let mut name = Vec::with_capacity(n_chars);
                        wtf8::from_wide(wide_buf, &mut name);
                        acc.links.push(MftLink { parent_frn, name });
                        if acc.fn_ctime == 0 {
                            acc.fn_ctime = ctime;
                            acc.fn_mtime = mtime;
                            acc.fn_size = real_size;
                            acc.fn_attrs = fn_attrs;
                        }
                    }
                }
            }
            ATTR_DATA if name_len == 0 => {
                if !non_resident {
                    if attr.len() >= 24 {
                        acc.has_data_size = true;
                        acc.data_size = u32_at(attr, 16) as u64;
                    }
                } else if attr.len() >= 56 {
                    let lowest_vcn = u64_at(attr, 16);
                    if lowest_vcn == 0 {
                        acc.has_data_size = true;
                        acc.data_size = u64_at(attr, 48);
                    }
                }
            }
            ATTR_ATTRIBUTE_LIST => {
                if let Some(exts) = ext_records.as_deref_mut() {
                    collect_attr_list_refs(
                        attr,
                        |t, vcn| matches!(t, ATTR_STANDARD_INFORMATION | ATTR_FILE_NAME) || (t == ATTR_DATA && vcn == 0),
                        exts,
                        read_clusters,
                    );
                }
            }
            _ => {}
        }

        at += attr_len;
    }
}

fn resident_value(attr: &[u8]) -> Option<&[u8]> {
    if attr.len() < 24 {
        return None;
    }
    let val_len = u32_at(attr, 16) as usize;
    let val_off = u16_at(attr, 20) as usize;
    attr.get(val_off..val_off.checked_add(val_len)?)
}

fn collect_attr_list_refs(
    attr: &[u8],
    want_type: impl Fn(u32, u64) -> bool,
    out: &mut Vec<u64>,
    read_clusters: &mut impl FnMut(&[DataRun], usize) -> Option<Vec<u8>>,
) {
    let non_resident = attr[8] != 0;
    let owned;
    let list_bytes: &[u8] = if !non_resident {
        let Some(v) = resident_value(attr) else {
            return;
        };
        v
    } else {
        if attr.len() < 56 {
            return;
        }
        let real_size_u64 = u64_at(attr, 48);
        let runs_off = u16_at(attr, 32) as usize;
        if real_size_u64 == 0 || real_size_u64 > (16 << 20) || runs_off >= attr.len() {
            return;
        }
        let real_size = real_size_u64 as usize;
        let runs = parse_data_runs(&attr[runs_off..]);
        let Some(buf) = read_clusters(&runs, real_size) else {
            return;
        };
        owned = buf;
        &owned
    };

    let mut pos = 0usize;
    while pos + 26 <= list_bytes.len() {
        let entry_type = u32_at(list_bytes, pos);
        let entry_len = u16_at(list_bytes, pos + 4) as usize;
        if entry_len < 26 || pos + entry_len > list_bytes.len() {
            break;
        }
        let entry_name_len = list_bytes[pos + 6];
        let starting_vcn = u64_at(list_bytes, pos + 8);
        let rec_ref = u64_at(list_bytes, pos + 16) & 0x0000_FFFF_FFFF_FFFF;

        // For $DATA, only unnamed stream's first extent (starting_vcn == 0) carries real_size
        // (unless we're collecting $MFT's own data runs, where every extent matters).
        let keep = want_type(entry_type, starting_vcn) && (entry_type != ATTR_DATA || entry_name_len == 0);
        if keep {
            out.push(rec_ref);
        }
        pos += entry_len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper to build a valid MFT `FILE` record of `size` bytes (multiple of 512) with USA
    /// fixups either stamped (`stamp_usn = true`, raw on-disk form) or already restored
    /// (`stamp_usn = false`, FSCTL cached form).
    fn build_record_sized(size: usize, seq: u16, flags: u16, base_ref: u64, attrs: &[Vec<u8>], stamp_usn: bool) -> Vec<u8> {
        let blocks = size / FIXUP_STRIDE;
        let mut rec = vec![0u8; size];
        rec[0..4].copy_from_slice(b"FILE");
        let usa_off: u16 = 48;
        let usa_cnt: u16 = (blocks + 1) as u16;
        rec[4..6].copy_from_slice(&usa_off.to_le_bytes());
        rec[6..8].copy_from_slice(&usa_cnt.to_le_bytes());
        rec[16..18].copy_from_slice(&seq.to_le_bytes());
        let first_attr: u16 = ((48 + usa_cnt as usize * 2).next_multiple_of(8)) as u16;
        rec[20..22].copy_from_slice(&first_attr.to_le_bytes());
        rec[22..24].copy_from_slice(&flags.to_le_bytes());
        rec[32..40].copy_from_slice(&base_ref.to_le_bytes());

        let mut pos = first_attr as usize;
        for a in attrs {
            rec[pos..pos + a.len()].copy_from_slice(a);
            pos += a.len();
        }
        rec[pos..pos + 4].copy_from_slice(&ATTR_END.to_le_bytes());

        // Populate USA slots with original 512-byte block tails; stamp USN if raw on-disk form.
        let usn: u16 = 0x1234;
        rec[48..50].copy_from_slice(&usn.to_le_bytes());
        for s in 0..blocks {
            let end_off = (s + 1) * FIXUP_STRIDE - 2;
            let orig = [rec[end_off], rec[end_off + 1]];
            rec[50 + s * 2..52 + s * 2].copy_from_slice(&orig);
            if stamp_usn {
                rec[end_off..end_off + 2].copy_from_slice(&usn.to_le_bytes());
            }
        }
        rec
    }

    fn build_record(seq: u16, flags: u16, base_ref: u64, attrs: &[Vec<u8>]) -> Vec<u8> {
        build_record_sized(1024, seq, flags, base_ref, attrs, true)
    }

    fn resident_attr(attr_type: u32, val: &[u8]) -> Vec<u8> {
        let len = (24 + val.len()).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&attr_type.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 0; // resident
        a[16..20].copy_from_slice(&(val.len() as u32).to_le_bytes());
        a[20..22].copy_from_slice(&24u16.to_le_bytes());
        a[24..24 + val.len()].copy_from_slice(val);
        a
    }

    fn nonresident_data(lowest_vcn: u64, real_size: u64, runs: &[u8]) -> Vec<u8> {
        let len = (64 + runs.len()).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&ATTR_DATA.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 1; // non-resident
        a[16..24].copy_from_slice(&lowest_vcn.to_le_bytes());
        a[32..34].copy_from_slice(&64u16.to_le_bytes());
        a[48..56].copy_from_slice(&real_size.to_le_bytes());
        a[64..64 + runs.len()].copy_from_slice(runs);
        a
    }

    fn si_attr(ctime: u64, mtime: u64, attrs: u32) -> Vec<u8> {
        let mut val = vec![0u8; 48];
        val[0..8].copy_from_slice(&ctime.to_le_bytes());
        val[8..16].copy_from_slice(&mtime.to_le_bytes());
        val[32..36].copy_from_slice(&attrs.to_le_bytes());
        resident_attr(ATTR_STANDARD_INFORMATION, &val)
    }

    fn fn_attr(parent: u64, ns: u8, name: &str) -> Vec<u8> {
        let wide: Vec<u16> = name.encode_utf16().collect();
        let mut val = vec![0u8; 66 + wide.len() * 2];
        val[0..8].copy_from_slice(&parent.to_le_bytes());
        val[64] = wide.len() as u8;
        val[65] = ns;
        for (i, w) in wide.iter().enumerate() {
            val[66 + i * 2..68 + i * 2].copy_from_slice(&w.to_le_bytes());
        }
        resident_attr(ATTR_FILE_NAME, &val)
    }

    fn attr_list_entry(attr_type: u32, rec_ref: u64) -> Vec<u8> {
        let mut e = vec![0u8; 32];
        e[0..4].copy_from_slice(&attr_type.to_le_bytes());
        e[4..6].copy_from_slice(&32u16.to_le_bytes());
        e[16..24].copy_from_slice(&rec_ref.to_le_bytes());
        e
    }

    #[test]
    fn parses_file_with_hard_links_and_skips_dos() {
        let mut rec = build_record(
            3,
            RECORD_IN_USE,
            0,
            &[
                si_attr(133_000_000_000_000_000, 134_000_000_000_000_000, 0x22), // archive + hidden
                fn_attr(5, 2, "LONGFI~1.TXT"),                                   // DOS 8.3: skipped
                fn_attr(5, 1, "LongFileName.txt"),                               // Win32
                fn_attr(42, 3, "alias.txt"),                                     // Win32 & DOS hard link
                nonresident_data(0, 987_654_321, &[0x11, 0x04, 0x10, 0x00]),
            ],
        );
        let parsed = parse_record(100, &mut rec, RecordSource::RawDisk, |_| None, |_, _| None).unwrap();
        assert_eq!(parsed.frn, (3u64 << 48) | 100);
        assert!(!parsed.is_dir);
        assert_eq!(parsed.attributes, 0x22);
        assert_eq!(parsed.size, 987_654_321);
        assert_eq!(parsed.ctime, 133_000_000_000_000_000);
        assert_eq!(parsed.mtime, 134_000_000_000_000_000);
        assert_eq!(
            parsed.links,
            [MftLink { parent_frn: 5, name: b"LongFileName.txt".to_vec() }, MftLink { parent_frn: 42, name: b"alias.txt".to_vec() },]
        );
    }

    #[test]
    fn parses_resident_data_and_directories() {
        let mut file_rec =
            build_record(1, RECORD_IN_USE, 0, &[si_attr(10, 20, 0), fn_attr(5, 3, "tiny.txt"), resident_attr(ATTR_DATA, b"hello world")]);
        let f = parse_record(50, &mut file_rec, RecordSource::RawDisk, |_| None, |_, _| None).unwrap();
        assert_eq!(f.size, 11);
        assert!(!f.is_dir);

        let mut dir_rec = build_record(1, RECORD_IN_USE | RECORD_IS_DIR, 0, &[si_attr(10, 20, 0), fn_attr(5, 3, "Docs")]);
        let d = parse_record(51, &mut dir_rec, RecordSource::RawDisk, |_| None, |_, _| None).unwrap();
        assert_eq!(d.size, 0);
        assert!(d.is_dir);
        assert_ne!(d.attributes & FILE_ATTRIBUTE_DIRECTORY, 0);
    }

    #[test]
    fn follows_attribute_list_into_extension_record() {
        let mut list = Vec::new();
        list.extend(attr_list_entry(ATTR_FILE_NAME, 200));
        list.extend(attr_list_entry(ATTR_DATA, 200));
        let mut base = build_record(
            2,
            RECORD_IN_USE,
            0,
            &[si_attr(100, 200, 0), fn_attr(5, 1, "primary.bin"), resident_attr(ATTR_ATTRIBUTE_LIST, &list)],
        );
        let ext = build_record(
            1,
            RECORD_IN_USE,
            100, // base_ref points back to 100
            &[fn_attr(9, 1, "hardlink.bin"), nonresident_data(0, 4096, &[0x11, 0x01, 0x20, 0x00])],
        );
        let parsed = parse_record(100, &mut base, RecordSource::RawDisk, |n| (n == 200).then(|| ext.clone()), |_, _| None).unwrap();
        assert_eq!(parsed.size, 4096);
        assert_eq!(parsed.links.len(), 2);
        assert_eq!(parsed.links[1].name, b"hardlink.bin");

        // Stale extension record pointing to a different base record (or unused) must be ignored.
        let mut base2 = build_record(
            2,
            RECORD_IN_USE,
            0,
            &[si_attr(100, 200, 0), fn_attr(5, 1, "primary.bin"), resident_attr(ATTR_ATTRIBUTE_LIST, &list)],
        );
        let stale =
            build_record(1, RECORD_IN_USE, 999, &[fn_attr(9, 1, "ghost.bin"), nonresident_data(0, 9999, &[0x11, 0x01, 0x20, 0x00])]);
        let parsed2 = parse_record(100, &mut base2, RecordSource::RawDisk, |n| (n == 200).then(|| stale.clone()), |_, _| None).unwrap();
        assert_eq!(parsed2.links.len(), 1);
        assert_eq!(parsed2.size, 0);
    }

    #[test]
    fn bad_fixup_and_extension_records_are_skipped() {
        let mut rec = build_record(1, RECORD_IN_USE, 0, &[fn_attr(5, 1, "a.txt")]);
        rec[510] ^= 0xFF; // corrupt USN at end of block 0
        assert_eq!(parse_record_outcome(10, &mut rec, RecordSource::RawDisk, |_| None, |_, _| None), ParseOutcome::Unparsable);

        let mut ext = build_record(1, RECORD_IN_USE, 99, &[fn_attr(5, 1, "a.txt")]);
        assert_eq!(parse_record_outcome(10, &mut ext, RecordSource::RawDisk, |_| None, |_, _| None), ParseOutcome::Unparsable);

        let mut unused = build_record(1, 0, 0, &[fn_attr(5, 1, "gone.txt")]);
        assert_eq!(parse_record_outcome(10, &mut unused, RecordSource::Fsctl, |_| None, |_, _| None), ParseOutcome::NotInUse);
    }

    #[test]
    fn fixup_4096_byte_record_uses_512_byte_stride() {
        // 4Kn drive: 4096-byte MFT record still has usa_count = 9 (1 USN + 8 * 512-byte blocks).
        let mut rec = build_record_sized(
            4096,
            4,
            RECORD_IN_USE,
            0,
            &[si_attr(10, 20, 0), fn_attr(5, 1, "4kn.txt"), resident_attr(ATTR_DATA, &[0xAB; 600])],
            true,
        );
        let parsed = parse_record(77, &mut rec, RecordSource::RawDisk, |_| None, |_, _| None).unwrap();
        assert_eq!(parsed.size, 600);
        assert_eq!(parsed.links[0].name, b"4kn.txt");

        // Wrong usa_count (e.g. 2 for a 4096-byte record) is rejected.
        let mut bad = build_record_sized(4096, 4, RECORD_IN_USE, 0, &[fn_attr(5, 1, "bad.txt")], true);
        bad[6..8].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(apply_fixup(&mut bad, RecordSource::RawDisk), None);
    }

    #[test]
    fn fsctl_accepts_both_raw_and_already_fixed_records() {
        let attrs = [si_attr(10, 20, 0), fn_attr(5, 1, "cached.txt"), resident_attr(ATTR_DATA, b"abc")];
        let mut fixed = build_record_sized(1024, 2, RECORD_IN_USE, 0, &attrs, false);
        // RawDisk must reject already-fixed buffers (block tails != USN).
        assert_eq!(apply_fixup(&mut fixed.clone(), RecordSource::RawDisk), None);
        // Fsctl accepts already-fixed buffers and reports AlreadyFixed.
        assert_eq!(apply_fixup(&mut fixed.clone(), RecordSource::Fsctl), Some(FixupForm::AlreadyFixed));
        let parsed = parse_record(55, &mut fixed, RecordSource::Fsctl, |_| None, |_, _| None).unwrap();
        assert_eq!(parsed.size, 3);
        assert_eq!(parsed.links[0].name, b"cached.txt");

        // Fsctl also accepts raw USN-stamped buffers and reports Applied.
        let mut raw = build_record_sized(1024, 2, RECORD_IN_USE, 0, &attrs, true);
        assert_eq!(apply_fixup(&mut raw, RecordSource::Fsctl), Some(FixupForm::Applied));
    }

    #[test]
    fn decodes_data_runs_with_negative_delta_and_sparse() {
        // Run 1: len=10 (0x0A), lcn=+0x100 (0x00, 0x01) -> LCN 256, 10 clusters
        // Run 2: len=5  (0x05), delta=-16 (0xF0)        -> LCN 240, 5 clusters
        // Run 3: len=3  (0x03), sparse (off_size=0)     -> None, 3 clusters
        // End: 0x00
        let raw = [0x21, 0x0A, 0x00, 0x01, 0x11, 0x05, 0xF0, 0x01, 0x03, 0x00];
        let runs = parse_data_runs(&raw);
        assert_eq!(
            runs,
            [DataRun { lcn: Some(256), clusters: 10 }, DataRun { lcn: Some(240), clusters: 5 }, DataRun { lcn: None, clusters: 3 },]
        );
    }
}
