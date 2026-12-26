//! Shared helpers for engine modules: hidden PowerShell/cmd runners with a timeout,
//! escaping, time helpers and small filesystem utilities.

#![allow(dead_code)]

use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn now_ms() -> i64 {
    (now_s() * 1000.0) as i64
}

/// Escape a string for safe use inside a PowerShell single-quoted literal.
pub fn psq(s: &str) -> String {
    s.replace('\'', "''")
}

/// Parse the last JSON value printed in `text` (PowerShell may print warnings before it).
pub fn parse_json_tail(text: &str) -> Option<Value> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(t) {
        return Some(v);
    }
    // Try from every `{` or `[` that starts a line / follows whitespace, from the end backwards.
    for (idx, ch) in t.char_indices().rev() {
        if ch == '{' || ch == '[' {
            if let Ok(v) = serde_json::from_str::<Value>(&t[idx..]) {
                return Some(v);
            }
        }
    }
    None
}

/// Run a PowerShell script hidden and return its parsed JSON output. `None` on timeout/error.
pub fn run_ps(script: &str, timeout_secs: u64) -> Option<Value> {
    let text = run_ps_text(script, timeout_secs)?;
    parse_json_tail(&text)
}

/// Run a PowerShell script hidden and return raw stdout (stderr ignored).
pub fn run_ps_text(script: &str, timeout_secs: u64) -> Option<String> {
    let out = run_exe(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ],
        timeout_secs,
    )?;
    Some(out.1)
}

/// Run a program hidden with a timeout. Returns `(success, stdout, stderr)`.
pub fn run_exe(prog: &str, args: &[&str], timeout_secs: u64) -> Option<(bool, String, String)> {
    use std::os::windows::process::CommandExt;
    use std::sync::mpsc;
    let prog = prog.to_string();
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let out = Command::new(&prog)
            .args(&args)
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let _ = tx.send(out);
    });
    let out = rx
        .recv_timeout(std::time::Duration::from_secs(timeout_secs))
        .ok()?
        .ok()?;
    Some((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

/// Convenience: true when the command ran and exited with success.
pub fn run_ok(prog: &str, args: &[&str], timeout_secs: u64) -> bool {
    matches!(run_exe(prog, args, timeout_secs), Some((true, _, _)))
}

/// A subfolder of the app's data directory (created on demand).
pub fn data_path(parts: &[&str]) -> PathBuf {
    let mut p = crate::settings::data_dir();
    for part in parts {
        p.push(part);
    }
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    p
}

/// Read and parse a JSON file, or `None`.
pub fn read_json(path: &std::path::Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Write a JSON file atomically (temp + rename).
pub fn write_json(path: &std::path::Path, value: &Value) -> bool {
    crate::settings::write_json_atomic(path, value).is_ok()
}

/// An 8-character backup id.
pub fn new_bid() -> String {
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{:04x}{:04x}", t & 0xffff, n & 0xffff)
}

/// Extract a string field from a JSON value.
pub fn sv(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

pub fn fv(v: &Value, key: &str) -> f64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

pub fn iv(v: &Value, key: &str) -> i64 {
    fv(v, key).round() as i64
}

pub fn arr(v: &Value, key: &str) -> Vec<Value> {
    match v.get(key) {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::Object(_)) => vec![v[key].clone()],
        _ => vec![],
    }
}

/// Ensure a PowerShell result that may be a single object (ConvertTo-Json collapses one-item
/// arrays) becomes an array.
pub fn to_array(v: Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a,
        Value::Object(_) => vec![v],
        _ => vec![],
    }
}

/// Format a bool/int for embedding in a PowerShell command.
pub fn ps_bool(b: bool) -> &'static str {
    if b {
        "$true"
    } else {
        "$false"
    }
}

/// Current local time as (year, month, day, hour, minute, second, weekday).
pub fn local_now() -> (i32, u32, u32, u32, u32, u32) {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    (
        st.wYear as i32,
        st.wMonth as u32,
        st.wDay as u32,
        st.wHour as u32,
        st.wMinute as u32,
        st.wSecond as u32,
    )
}

/// Read a REG_SZ / REG_DWORD value under HKCU or HKLM.
pub fn reg_get_str(hk: RegHive, path: &str, name: &str) -> Option<String> {
    let root = hk.root();
    let key = winreg::RegKey::predef(root).open_subkey(path).ok()?;
    key.get_value::<String, _>(name).ok()
}

pub fn reg_get_u32(hk: RegHive, path: &str, name: &str) -> Option<u32> {
    let root = hk.root();
    let key = winreg::RegKey::predef(root).open_subkey(path).ok()?;
    key.get_value::<u32, _>(name).ok()
}

pub fn reg_set_str(hk: RegHive, path: &str, name: &str, value: &str) -> bool {
    let root = hk.root();
    let key = match winreg::RegKey::predef(root).create_subkey(path) {
        Ok((k, _)) => k,
        Err(_) => return false,
    };
    key.set_value(name, &value).is_ok()
}

pub fn reg_set_u32(hk: RegHive, path: &str, name: &str, value: u32) -> bool {
    let root = hk.root();
    let key = match winreg::RegKey::predef(root).create_subkey(path) {
        Ok((k, _)) => k,
        Err(_) => return false,
    };
    key.set_value(name, &value).is_ok()
}

pub fn reg_delete_value(hk: RegHive, path: &str, name: &str) -> bool {
    let root = hk.root();
    let Ok(key) = winreg::RegKey::predef(root)
        .open_subkey_with_flags(path, winreg::enums::KEY_SET_VALUE | winreg::enums::KEY_READ)
    else {
        return false;
    };
    key.delete_value(name).is_ok()
}

pub fn reg_delete_key(hk: RegHive, path: &str) -> bool {
    let root = hk.root();
    winreg::RegKey::predef(root).delete_subkey_all(path).is_ok()
}

fn utf16_of(b: &[u8]) -> Vec<u16> {
    b.chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect()
}

/// Read any registry value as `(type_name, text)`: "dword" / "qword" / "sz" / "expand_sz" / "multi_sz" /
/// "binary" (hex) / "other". `None` when the value (or key) does not exist.
pub fn reg_get(hk: RegHive, path: &str, name: &str) -> Option<(String, String)> {
    use winreg::enums::{REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ};
    let root = hk.root();
    let key = winreg::RegKey::predef(root).open_subkey(path).ok()?;
    let raw = key.get_raw_value(name).ok()?;
    let b = &raw.bytes;
    let text = match raw.vtype {
        REG_DWORD if b.len() >= 4 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]).to_string(),
        REG_QWORD if b.len() >= 8 => {
            let mut a = [0u8; 8];
            a.copy_from_slice(&b[..8]);
            u64::from_le_bytes(a).to_string()
        }
        REG_SZ | REG_EXPAND_SZ => {
            let w = utf16_of(b);
            crate::win::from_wide_until(&w)
        }
        REG_MULTI_SZ => {
            let w = utf16_of(b);
            let joined: Vec<String> = w
                .split(|c| *c == 0)
                .filter(|s| !s.is_empty())
                .map(|s| crate::win::from_wide_until(s))
                .collect();
            joined.join("\n")
        }
        _ => b.iter().map(|x| format!("{x:02x}")).collect(),
    };
    let t = match raw.vtype {
        REG_DWORD => "dword",
        REG_QWORD => "qword",
        REG_SZ => "sz",
        REG_EXPAND_SZ => "expand_sz",
        REG_MULTI_SZ => "multi_sz",
        REG_BINARY => "binary",
        _ => "other",
    };
    Some((t.to_string(), text))
}

/// Write a registry value with the given type name ("dword", "sz", "expand_sz", "qword", "binary", "multi_sz").
pub fn reg_set_typed(hk: RegHive, path: &str, name: &str, typ: &str, data: &str) -> bool {
    use winreg::enums::{REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ};
    let root = hk.root();
    let Ok((key, _)) = winreg::RegKey::predef(root).create_subkey(path) else {
        return false;
    };
    match typ {
        "dword" => {
            let v = data.trim().parse::<i64>().unwrap_or(0) as u32;
            key.set_raw_value(
                name,
                &winreg::RegValue {
                    bytes: v.to_le_bytes().to_vec(),
                    vtype: REG_DWORD,
                },
            )
            .is_ok()
        }
        "qword" => {
            let v = data.trim().parse::<u64>().unwrap_or(0);
            key.set_raw_value(
                name,
                &winreg::RegValue {
                    bytes: v.to_le_bytes().to_vec(),
                    vtype: REG_QWORD,
                },
            )
            .is_ok()
        }
        "binary" => {
            let mut bytes = Vec::new();
            let clean: Vec<u8> = data.bytes().filter(|c| c.is_ascii_hexdigit()).collect();
            for pair in clean.chunks(2) {
                if pair.len() == 2 {
                    if let Ok(s) = std::str::from_utf8(pair) {
                        if let Ok(b) = u8::from_str_radix(s, 16) {
                            bytes.push(b);
                        }
                    }
                }
            }
            key.set_raw_value(
                name,
                &winreg::RegValue {
                    bytes,
                    vtype: REG_BINARY,
                },
            )
            .is_ok()
        }
        "multi_sz" => {
            let mut bytes: Vec<u8> = Vec::new();
            for part in data.split('\n') {
                for u in crate::win::wide(part) {
                    bytes.extend_from_slice(&u.to_le_bytes());
                }
            }
            // Ensure trailing double-NUL for an empty list.
            if bytes.is_empty() {
                bytes.extend_from_slice(&[0, 0]);
            }
            key.set_raw_value(
                name,
                &winreg::RegValue {
                    bytes,
                    vtype: REG_MULTI_SZ,
                },
            )
            .is_ok()
        }
        "expand_sz" => {
            let bytes: Vec<u8> = crate::win::wide(data)
                .iter()
                .flat_map(|u| u.to_le_bytes())
                .collect();
            key.set_raw_value(
                name,
                &winreg::RegValue {
                    bytes,
                    vtype: REG_EXPAND_SZ,
                },
            )
            .is_ok()
        }
        _ => {
            let bytes: Vec<u8> = crate::win::wide(data)
                .iter()
                .flat_map(|u| u.to_le_bytes())
                .collect();
            key.set_raw_value(
                name,
                &winreg::RegValue {
                    bytes,
                    vtype: REG_SZ,
                },
            )
            .is_ok()
        }
    }
}

/// True when the key exists.
pub fn reg_key_exists(hk: RegHive, path: &str) -> bool {
    winreg::RegKey::predef(hk.root()).open_subkey(path).is_ok()
}

#[derive(Clone, Copy, Debug)]
pub enum RegHive {
    Hkcu,
    Hklm,
}

impl RegHive {
    pub fn from_prefix(s: &str) -> Option<RegHive> {
        match s.to_ascii_uppercase().as_str() {
            "HKCU" | "HKEY_CURRENT_USER" => Some(RegHive::Hkcu),
            "HKLM" | "HKEY_LOCAL_MACHINE" => Some(RegHive::Hklm),
            _ => None,
        }
    }
}

impl RegHive {
    pub fn root(self) -> winreg::HKEY {
        match self {
            RegHive::Hkcu => winreg::enums::HKEY_CURRENT_USER,
            RegHive::Hklm => winreg::enums::HKEY_LOCAL_MACHINE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tail_finds_json_after_noise() {
        let v = parse_json_tail("WARNING: something\n{\"a\":1}").unwrap();
        assert_eq!(v["a"], 1);
        let a = parse_json_tail("[1,2,3]").unwrap();
        assert_eq!(a[2], 3);
        assert!(parse_json_tail("").is_none());
    }

    #[test]
    fn psq_doubles_quotes() {
        assert_eq!(psq("O'Brien"), "O''Brien");
    }

    #[test]
    fn bids_are_unique_eight_chars() {
        let a = new_bid();
        let b = new_bid();
        assert_eq!(a.len(), 8);
        assert_ne!(a, b);
    }
}
