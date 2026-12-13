//! Checks GitHub Releases for a newer version of Quick Search, verifies its ECDSA P-256 signature
//! using Windows CNG (`BCrypt`), and launches the signed installer.
//!
//! Uses the plain `/releases/latest` redirect rather than the GitHub API (no 60 req/hr limit).

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

use crate::fmt::wide;

const REPO_HOST: &str = "github.com";
const REPO_PATH: &str = "/TimWJT/quick-search";
const MAX_SIG_BYTES: usize = 4 * 1024;
const MAX_INSTALLER_BYTES: usize = 200 * 1024 * 1024;
const UPDATE_KEY: &str = env!("QUICKSEARCH_UPDATE_KEY");

/// A `major.minor.patch` version number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self { major, minor, patch }
    }

    /// Parses `"1.2.3"` (or `"v1.2.3"`).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().strip_prefix('v').unwrap_or(s.trim());
        let mut parts = s.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self { major, minor, patch })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The version compiled into this binary.
pub fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version::new(0, 0, 0))
}

/// Whether this build has an embedded update-verification public key.
pub fn can_install() -> bool {
    !UPDATE_KEY.is_empty()
}

/// Extracts the version from a GitHub `/releases/tag/v1.2.3` redirect URL.
pub fn parse_tag(location: &str) -> Option<Version> {
    const MARKER: &str = "/releases/tag/v";
    let at = location.find(MARKER)?;
    let rest = &location[at + MARKER.len()..];
    let tag = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    Version::parse(tag)
}

/// Checks GitHub for the newest published version, or `Ok(None)` if no release exists yet.
pub fn latest() -> Result<Option<Version>, String> {
    let path = format!("{REPO_PATH}/releases/latest");
    let resp = http_get(REPO_HOST, &path, false, 20_000, 0)?;
    read_latest(resp.status, resp.location.as_deref())
}

/// The answer to `/releases/latest`: a redirect to the newest release's tag, or 404 when
/// there is none. A redirect without a version it can read is an error, never "up to date".
fn read_latest(status: u32, location: Option<&str>) -> Result<Option<Version>, String> {
    match status {
        301 | 302 | 303 | 307 | 308 => match location.and_then(parse_tag) {
            Some(v) => Ok(Some(v)),
            None => Err("GitHub's answer had no version this app can read.".into()),
        },
        404 => Ok(None),
        code => Err(format!("GitHub returned unexpected HTTP {code}.")),
    }
}

/// Downloads the installer and its `.sig` file, verifies the ECDSA P-256 signature against
/// the embedded public key, and saves the verified installer to `%TEMP%\QuickSearch-update\`.
pub fn download(version: Version) -> Result<PathBuf, String> {
    if !can_install() {
        return Err("This build has no update signing key. Download the new version from GitHub.".into());
    }
    let name = format!("QuickSearch-{version}-setup.exe");
    let base = format!("{REPO_PATH}/releases/download/v{version}/{name}");

    let sig_resp = http_get(REPO_HOST, &format!("{base}.sig"), true, 60_000, MAX_SIG_BYTES)?;
    if sig_resp.status != 200 {
        return Err(format!("Couldn't download update signature (HTTP {}).", sig_resp.status));
    }
    let sig_hex = String::from_utf8(sig_resp.body).map_err(|_| "Update signature is not valid text.".to_owned())?;

    let exe_resp = http_get(REPO_HOST, &base, true, 300_000, MAX_INSTALLER_BYTES)?;
    if exe_resp.status != 200 {
        return Err(format!("Couldn't download installer (HTTP {}).", exe_resp.status));
    }

    if !verify(&exe_resp.body, sig_hex.trim(), UPDATE_KEY) {
        return Err("The update's signature doesn't match, so it was not installed.".into());
    }

    let folder = std::env::temp_dir().join("QuickSearch-update");
    std::fs::create_dir_all(&folder).map_err(|e| format!("Couldn't create temp folder: {e}"))?;
    let dest = folder.join(format!("QuickSearch-{version}-{}-setup.exe", std::process::id()));
    std::fs::write(&dest, &exe_resp.body).map_err(|e| format!("Couldn't save installer: {e}"))?;
    Ok(dest)
}

/// Deletes installers left from earlier updates (older than 5 minutes).
pub fn clean_up() {
    let folder = std::env::temp_dir().join("QuickSearch-update");
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return;
    };
    let cutoff = SystemTime::now().checked_sub(Duration::from_secs(300));
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        let Ok(modified) = meta.modified() else { continue };
        if cutoff.is_some_and(|c| modified < c) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Launches the verified installer elevated (UAC prompt) in silent mode.
/// Inno Setup stops the running service, replaces the files, restarts the service, and
/// relaunches Quick Search in the tray as the signed-in user.
pub fn run_installer(path: &Path) -> Result<(), String> {
    let file = wide(&path.display().to_string());
    let params = wide("/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP-");
    let res = unsafe { ShellExecuteW(None, w!("runas"), PCWSTR(file.as_ptr()), PCWSTR(params.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL) };
    if res.0 as isize <= 32 {
        return Err("Couldn't start the installer (or UAC was cancelled).".into());
    }
    Ok(())
}

// ---- WinHTTP ----------------------------------------------------------------------------

struct HttpResponse {
    status: u32,
    location: Option<String>,
    body: Vec<u8>,
}

struct WinHttpHandle(*mut std::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn http_get(host: &str, path: &str, follow_redirects: bool, timeout_ms: i32, max_bytes: usize) -> Result<HttpResponse, String> {
    unsafe {
        let ua = wide(&format!("QuickSearch/{}", current()));
        let session = WinHttpOpen(PCWSTR(ua.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if session.is_null() {
            return Err(format!("WinHttpOpen failed: {}", std::io::Error::last_os_error()));
        }
        let session = WinHttpHandle(session);
        let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, timeout_ms);

        let host_w = wide(host);
        let conn = WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0);
        if conn.is_null() {
            return Err(format!("Couldn't connect to {host}: {}", std::io::Error::last_os_error()));
        }
        let conn = WinHttpHandle(conn);

        let path_w = wide(path);
        let req = WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if req.is_null() {
            return Err(format!("WinHttpOpenRequest failed: {}", std::io::Error::last_os_error()));
        }
        let req = WinHttpHandle(req);

        if !follow_redirects {
            let disable = WINHTTP_DISABLE_REDIRECTS;
            let _ = WinHttpSetOption(Some(req.0), WINHTTP_OPTION_DISABLE_FEATURE, Some(&disable.to_ne_bytes()));
        }

        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(|e| format!("Network request failed: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|e| format!("No response from server: {e}"))?;

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut std::ffi::c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("Couldn't read HTTP status: {e}"))?;

        let location = query_header_string(req.0, WINHTTP_QUERY_LOCATION);

        let mut body = Vec::new();
        if max_bytes > 0 {
            let mut buf = [0u8; 64 * 1024];
            loop {
                let mut avail: u32 = 0;
                WinHttpQueryDataAvailable(req.0, &mut avail).map_err(|e| format!("Download interrupted: {e}"))?;
                if avail == 0 {
                    break;
                }
                let want = (avail as usize).min(buf.len());
                let mut read: u32 = 0;
                WinHttpReadData(req.0, buf.as_mut_ptr() as *mut std::ffi::c_void, want as u32, &mut read)
                    .map_err(|e| format!("Download read failed: {e}"))?;
                if read == 0 {
                    break;
                }
                if body.len() + read as usize > max_bytes {
                    return Err("The download is larger than expected, so it was stopped.".into());
                }
                body.extend_from_slice(&buf[..read as usize]);
            }
        }

        Ok(HttpResponse { status, location, body })
    }
}

unsafe fn query_header_string(req: *mut std::ffi::c_void, info_level: u32) -> Option<String> {
    unsafe {
        let mut len: u32 = 0;
        let _ = WinHttpQueryHeaders(req, info_level, PCWSTR::null(), None, &mut len, std::ptr::null_mut());
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize) / 2 + 1];
        if WinHttpQueryHeaders(
            req,
            info_level,
            PCWSTR::null(),
            Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
            &mut len,
            std::ptr::null_mut(),
        )
        .is_err()
        {
            return None;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }
}

// ---- ECDSA P-256 signature verification (Windows CNG / BCrypt) --------------------------

/// Verifies an ECDSA P-256 signature (`r || s`, 64 bytes as hex) of the SHA-256 of `data`
/// against a public key (`X || Y`, 64 bytes as hex). Matches `tools/sign-release.ps1`.
pub fn verify(data: &[u8], signature_hex: &str, public_key_hex: &str) -> bool {
    let Some(key) = decode_hex(public_key_hex.trim()) else {
        return false;
    };
    let Some(sig) = decode_hex(signature_hex.trim()) else {
        return false;
    };
    if key.len() != 64 || sig.len() != 64 {
        return false;
    }
    let Some(hash) = sha256(data) else {
        return false;
    };
    verify_p256_hash(&hash, &sig, &key)
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        if BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, PCWSTR::null(), BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0)).is_err()
        {
            return None;
        }
        let mut out = [0u8; 32];
        let ok = BCryptHash(alg, None, data, &mut out).is_ok();
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        if ok { Some(out) } else { None }
    }
}

fn verify_p256_hash(hash: &[u8; 32], sig: &[u8], pub_xy: &[u8]) -> bool {
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        if BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_ECDSA_P256_ALGORITHM, PCWSTR::null(), BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0))
            .is_err()
        {
            return false;
        }
        // BCRYPT_ECCKEY_BLOB header (dwMagic = BCRYPT_ECDSA_PUBLIC_P256_MAGIC, cbKey = 32) + X (32) + Y (32).
        let mut blob = Vec::with_capacity(8 + 64);
        blob.extend_from_slice(&BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
        blob.extend_from_slice(&32u32.to_le_bytes());
        blob.extend_from_slice(pub_xy);

        let mut key = BCRYPT_KEY_HANDLE::default();
        let imported = BCryptImportKeyPair(alg, None, BCRYPT_ECCPUBLIC_BLOB, &mut key, &blob, 0).is_ok();
        let valid = if imported {
            let ok = BCryptVerifySignature(key, None, hash, sig, BCRYPT_FLAGS(0)).is_ok();
            let _ = BCryptDestroyKey(key);
            ok
        } else {
            false
        };
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        valid
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_answer_is_not_up_to_date() {
        let v = read_latest(302, Some("https://github.com/x/y/releases/tag/v2.3.0")).unwrap();
        assert_eq!(v, Version::parse("2.3.0"));
        assert!(read_latest(302, None).is_err(), "no Location header");
        assert!(read_latest(302, Some("https://github.com/x/y/releases/tag/nightly")).is_err(), "a tag that isn't a version");
        assert_eq!(read_latest(404, None), Ok(None), "nothing published");
        assert!(read_latest(500, None).is_err());
    }

    #[test]
    fn parses_versions_and_tags() {
        assert_eq!(Version::parse("1.0.0"), Some(Version::new(1, 0, 0)));
        assert_eq!(Version::parse("v1.2.3"), Some(Version::new(1, 2, 3)));
        assert_eq!(Version::parse("1.2"), None);
        assert!(Version::new(1, 0, 1) > Version::new(1, 0, 0));
        assert!(Version::new(1, 1, 0) > Version::new(1, 0, 9));

        assert_eq!(parse_tag("https://github.com/TimWJT/quick-search/releases/tag/v1.0.0"), Some(Version::new(1, 0, 0)));
        assert_eq!(parse_tag("https://github.com/TimWJT/quick-search/releases"), None);
    }

    #[test]
    fn verifies_p256_signature_via_cng() {
        // Generate an ephemeral P-256 keypair in CNG, sign a message, export X||Y, and verify.
        unsafe {
            let mut alg = BCRYPT_ALG_HANDLE::default();
            BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_ECDSA_P256_ALGORITHM, PCWSTR::null(), BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0))
                .unwrap();
            let mut key = BCRYPT_KEY_HANDLE::default();
            BCryptGenerateKeyPair(alg, &mut key, 256, 0).unwrap();
            BCryptFinalizeKeyPair(key, 0).unwrap();

            let mut blob_len = 0u32;
            BCryptExportKey(key, None, BCRYPT_ECCPUBLIC_BLOB, None, &mut blob_len, 0).unwrap();
            let mut blob = vec![0u8; blob_len as usize];
            BCryptExportKey(key, None, BCRYPT_ECCPUBLIC_BLOB, Some(&mut blob), &mut blob_len, 0).unwrap();
            let pub_hex: String = blob[8..72].iter().map(|b| format!("{b:02x}")).collect();

            let payload = b"Quick Search test installer bytes";
            let hash = sha256(payload).unwrap();
            let mut sig_len = 0u32;
            BCryptSignHash(key, None, &hash, None, &mut sig_len, BCRYPT_FLAGS(0)).unwrap();
            let mut sig = vec![0u8; sig_len as usize];
            BCryptSignHash(key, None, &hash, Some(&mut sig), &mut sig_len, BCRYPT_FLAGS(0)).unwrap();
            let sig_hex: String = sig.iter().map(|b| format!("{b:02x}")).collect();

            let _ = BCryptDestroyKey(key);
            let _ = BCryptCloseAlgorithmProvider(alg, 0);

            assert!(verify(payload, &sig_hex, &pub_hex));
            assert!(!verify(b"tampered bytes", &sig_hex, &pub_hex));
            assert!(!verify(payload, &"00".repeat(64), &pub_hex));
            assert!(!verify(payload, "not-hex", &pub_hex));
        }
    }
}
