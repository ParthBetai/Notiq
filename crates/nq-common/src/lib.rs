//! Small helpers shared by every Notiq crate: data folder, JSON files, HTTPS agent, DPAPI.
use serde::{de::DeserializeOwned, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// `%APPDATA%\Notiq` (created on first use).
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
    let dir = base.join("Notiq");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The user's home folder (`%USERPROFILE%`).
pub fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\"))
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Read a JSON file; `None` if missing or invalid.
pub fn load_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Write JSON atomically (temp file + rename) so a crash never leaves half a file.
pub fn save_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    write_atomic(path, &bytes)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// One shared HTTPS client (Windows SChannel TLS, system root certificates).
pub fn http() -> &'static ureq::Agent {
    use std::sync::OnceLock;
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
        ureq::Agent::config_builder()
            .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
            .timeout_global(Some(std::time::Duration::from_secs(20)))
            .http_status_as_error(false)
            .user_agent("Notiq/2.0")
            .build()
            .into()
    })
}

/// Encrypt for the current Windows user (DPAPI).
pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    dpapi(data, true)
}

/// Decrypt data made by [`protect`].
pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    dpapi(data, false)
}

fn dpapi(data: &[u8], encrypt: bool) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let ok = if encrypt {
            CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        ok.ok()?;
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        Some(bytes)
    }
}

/// Save a secret string encrypted with DPAPI into the data folder.
pub fn save_secret(name: &str, value: &str) -> std::io::Result<()> {
    let enc = protect(value.as_bytes()).ok_or_else(|| std::io::Error::other("DPAPI failed"))?;
    write_atomic(&data_dir().join(name), &enc)
}

pub fn load_secret(name: &str) -> Option<String> {
    String::from_utf8(unprotect(&std::fs::read(data_dir().join(name)).ok()?)?).ok()
}

pub fn delete_secret(name: &str) {
    let _ = std::fs::remove_file(data_dir().join(name));
}

/// Append a line to `%APPDATA%\Notiq\notiq.log` (capped at ~1 MB).
pub fn log(msg: &str) {
    use std::io::Write;
    let path = data_dir().join("notiq.log");
    if std::fs::metadata(&path).map(|m| m.len() > 1_000_000).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} {}", now_ms(), msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dpapi_roundtrip() {
        let enc = protect(b"hello").unwrap();
        assert_ne!(enc, b"hello");
        assert_eq!(unprotect(&enc).unwrap(), b"hello");
    }
    #[test]
    fn json_roundtrip() {
        let p = std::env::temp_dir().join("nq-common-test.json");
        save_json(&p, &vec![1, 2, 3]).unwrap();
        assert_eq!(load_json::<Vec<i32>>(&p).unwrap(), vec![1, 2, 3]);
    }
}
