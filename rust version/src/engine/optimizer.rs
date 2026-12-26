//! Super Optimizer engine: cleanup, startup, services, registry repair, Windows repair and performance modes.
//!
//! Rules (same as the original): anything that changes the system saves a copy first so it can be undone (service
//! states, .reg/manifest entries, tweak values); anything that needs administrator rights checks for them and
//! returns `{"needAdmin": true}` instead of failing halfway; services outside a closed list and registry entries
//! that are not really broken are never touched.

#![allow(dead_code)]

use super::tr;
use crate::jobs::{Job, JobError};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

const V_DEFAULT: u32 = 0;
const V64: u32 = 0x100;
const V32: u32 = 0x200;

// ======================================================================================= generic helpers
fn admin() -> bool {
    crate::win::is_admin()
}

fn need_admin() -> Value {
    json!({ "needAdmin": true })
}

fn env_dir(var: &str) -> String {
    std::env::var(var).unwrap_or_default()
}

fn local_dir() -> String {
    let v = env_dir("LOCALAPPDATA");
    if v.is_empty() {
        format!("{}\\AppData\\Local", user_dir())
    } else {
        v
    }
}

fn roam_dir() -> String {
    let v = env_dir("APPDATA");
    if v.is_empty() {
        format!("{}\\AppData\\Roaming", user_dir())
    } else {
        v
    }
}

fn win_dir() -> String {
    let v = env_dir("WINDIR");
    if v.is_empty() {
        r"C:\Windows".into()
    } else {
        v
    }
}

fn pd_dir() -> String {
    let v = env_dir("ProgramData");
    if v.is_empty() {
        r"C:\ProgramData".into()
    } else {
        v
    }
}

fn user_dir() -> String {
    let v = env_dir("USERPROFILE");
    if v.is_empty() {
        local_dir().trim_end_matches("\\AppData\\Local").to_string()
    } else {
        v
    }
}

fn j(base: &str, rest: &str) -> String {
    format!(
        "{}\\{}",
        base.trim_end_matches('\\'),
        rest.trim_start_matches('\\')
    )
}

/// A path that starts with a drive letter (`C:\...`), like `os.path.isabs` on Windows.
fn is_abs_drive(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '%') {
                let end = i + 1 + end;
                let name: String = chars[i + 1..end].iter().collect();
                if !name.is_empty() && !name.contains('\\') && !name.contains('/') {
                    if let Ok(val) = std::env::var(&name) {
                        out.push_str(&val);
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn opt_data(parts: &[&str]) -> PathBuf {
    let mut v: Vec<&str> = vec!["optimizer"];
    v.extend_from_slice(parts);
    util_data(&v)
}

fn util_data(parts: &[&str]) -> PathBuf {
    super::util::data_path(parts)
}

fn short_path(p: &str, n: usize) -> String {
    let home = user_dir();
    let p = if !home.is_empty() && p.to_lowercase().starts_with(&home.to_lowercase()) {
        format!("%USERPROFILE%{}", &p[home.len()..])
    } else {
        p.to_string()
    };
    let chars: Vec<char> = p.chars().collect();
    if chars.len() <= n || n < 24 {
        return p;
    }
    let head: String = chars[..18].iter().collect();
    let tail: String = chars[chars.len() - (n - 19)..].iter().collect();
    format!("{head}…{tail}")
}

fn fmt_num(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// ======================================================================================= view-aware registry
fn view_root(hive: &str) -> winreg::HKEY {
    if hive.eq_ignore_ascii_case("HKLM") || hive.eq_ignore_ascii_case("HKEY_LOCAL_MACHINE") {
        HKEY_LOCAL_MACHINE
    } else if hive.eq_ignore_ascii_case("HKCR") || hive.eq_ignore_ascii_case("HKEY_CLASSES_ROOT") {
        winreg::enums::HKEY_CLASSES_ROOT
    } else if hive.eq_ignore_ascii_case("HKU") || hive.eq_ignore_ascii_case("HKEY_USERS") {
        winreg::enums::HKEY_USERS
    } else {
        HKEY_CURRENT_USER
    }
}

fn hive_name(h: winreg::HKEY) -> &'static str {
    if h == HKEY_LOCAL_MACHINE {
        "HKLM"
    } else if h == HKEY_CURRENT_USER {
        "HKCU"
    } else if h == winreg::enums::HKEY_CLASSES_ROOT {
        "HKCR"
    } else {
        "HKU"
    }
}

fn open_view(root: winreg::HKEY, path: &str, view: u32, access: u32) -> io::Result<RegKey> {
    RegKey::predef(root).open_subkey_with_flags(path, access | view)
}

fn subkeys_view(root: winreg::HKEY, path: &str, view: u32) -> Vec<String> {
    match open_view(root, path, view, KEY_READ) {
        Ok(k) => k.enum_keys().filter_map(|r| r.ok()).collect(),
        Err(_) => Vec::new(),
    }
}

fn raw_to_string(raw: &winreg::RegValue) -> String {
    use winreg::enums::{REG_DWORD, REG_EXPAND_SZ, REG_QWORD, REG_SZ};
    let b = &raw.bytes;
    match raw.vtype {
        REG_SZ | REG_EXPAND_SZ => {
            let w: Vec<u16> = b
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            crate::win::from_wide_until(&w)
        }
        REG_DWORD if b.len() >= 4 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]).to_string(),
        REG_QWORD if b.len() >= 8 => {
            let mut a = [0u8; 8];
            a.copy_from_slice(&b[..8]);
            u64::from_le_bytes(a).to_string()
        }
        _ => b.iter().map(|x| format!("{x:02x}")).collect(),
    }
}

fn values_view(root: winreg::HKEY, path: &str, view: u32) -> Vec<(String, winreg::RegValue)> {
    match open_view(root, path, view, KEY_READ) {
        Ok(k) => k
            .enum_values()
            .filter_map(|r| r.ok())
            .map(|(n, v)| (n, v))
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn get_raw_view(root: winreg::HKEY, path: &str, name: &str, view: u32) -> Option<winreg::RegValue> {
    let k = open_view(root, path, view, KEY_READ).ok()?;
    k.get_raw_value(name).ok()
}

fn get_str_view(root: winreg::HKEY, path: &str, name: &str, view: u32) -> Option<String> {
    get_raw_view(root, path, name, view).map(|r| raw_to_string(&r))
}

fn get_u32_view(root: winreg::HKEY, path: &str, name: &str, view: u32) -> Option<u32> {
    let raw = get_raw_view(root, path, name, view)?;
    if raw.vtype != winreg::enums::REG_DWORD || raw.bytes.len() < 4 {
        return None;
    }
    Some(u32::from_le_bytes([
        raw.bytes[0],
        raw.bytes[1],
        raw.bytes[2],
        raw.bytes[3],
    ]))
}

fn set_raw_view(
    root: winreg::HKEY,
    path: &str,
    name: &str,
    vtype: winreg::enums::RegType,
    bytes: &[u8],
    view: u32,
) -> bool {
    match RegKey::predef(root).create_subkey_with_flags(path, KEY_SET_VALUE | view) {
        Ok((k, _)) => k
            .set_raw_value(
                name,
                &winreg::RegValue {
                    bytes: bytes.to_vec(),
                    vtype,
                },
            )
            .is_ok(),
        Err(_) => false,
    }
}

fn set_dword_view(root: winreg::HKEY, path: &str, name: &str, value: u32, view: u32) -> bool {
    set_raw_view(
        root,
        path,
        name,
        winreg::enums::REG_DWORD,
        &value.to_le_bytes(),
        view,
    )
}

fn set_sz_view(root: winreg::HKEY, path: &str, name: &str, value: &str, view: u32) -> bool {
    let bytes: Vec<u8> = crate::win::wide(value)
        .iter()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    set_raw_view(root, path, name, winreg::enums::REG_SZ, &bytes, view)
}

fn delete_value_view(root: winreg::HKEY, path: &str, name: &str, view: u32) -> bool {
    match open_view(root, path, view, KEY_SET_VALUE) {
        Ok(k) => k.delete_value(name).is_ok(),
        Err(_) => false,
    }
}

fn delete_tree_view(root: winreg::HKEY, path: &str, view: u32) -> io::Result<()> {
    if let Ok(k) = open_view(root, path, view, KEY_READ) {
        let subs: Vec<String> = k.enum_keys().filter_map(|r| r.ok()).collect();
        drop(k);
        for s in subs {
            delete_tree_view(root, &format!("{path}\\{s}"), view)?;
        }
    }
    match RegKey::predef(root).delete_subkey_with_flags(path, view) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

// ======================================================================================= cleaner categories
#[derive(Clone)]
struct Cat {
    id: &'static str,
    label: &'static str,
    group: &'static str,
    desc: &'static str,
    default: Option<bool>,
    admin: bool,
    temp: bool,
    recycle: bool,
    process: &'static str,
    globs: Vec<String>,
    files: Vec<String>,
    refused: Option<String>,
}

impl Cat {
    fn is_default(&self) -> bool {
        if self.refused.is_some() {
            return false;
        }
        self.default
            .unwrap_or(self.group != "Apps" || self.id == "discord" || self.id == "steam_web")
    }
    fn desc_text(&self) -> String {
        if let Some(w) = &self.refused {
            return tr::t(w);
        }
        if !self.desc.is_empty() {
            return tr::t(self.desc);
        }
        let d = match self.id {
            "win_temp" => "Leftovers from installations and system tasks.",
            "dumps" => "Memory copies of programs that crashed. Only useful for debugging.",
            "do_cache" => "Pieces of updates your PC shares with other computers.",
            "recycle" => "Things you deleted. Once emptied, they can't be recovered.",
            "chrome" | "edge" | "brave" => {
                "Page, code and GPU cache. Doesn't touch passwords, history or tabs."
            }
            "opera" => "Page cache.",
            "firefox" => "Page and startup cache.",
            "discord" => "Images and videos you've already seen.",
            "spotify" => "Cached songs that aren't downloaded for offline listening.",
            "steam_web" => "Store and community cache.",
            _ => "",
        };
        if d.is_empty() {
            String::new()
        } else {
            tr::t(d)
        }
    }
}

fn base_cat(id: &'static str, label: &'static str, group: &'static str, desc: &'static str) -> Cat {
    Cat {
        id,
        label,
        group,
        desc,
        default: None,
        admin: false,
        temp: false,
        recycle: false,
        process: "",
        globs: Vec::new(),
        files: Vec::new(),
        refused: None,
    }
}

fn browser_cat(id: &'static str, label: &'static str, user_data: &str, proc: &'static str) -> Cat {
    let mut c = base_cat(id, label, "Browsers", "");
    c.process = proc;
    let subs = [
        "Cache",
        "Code Cache",
        "GPUCache",
        "DawnCache",
        "DawnGraphiteCache",
        "DawnWebGPUCache",
        "GrShaderCache",
        "ShaderCache",
        "Service Worker\\CacheStorage",
        "Service Worker\\ScriptCache",
    ];
    for prof in ["Default", "Profile *", "Guest Profile", "System Profile"] {
        for s in subs {
            c.globs.push(j(user_data, &format!("{prof}\\{s}")));
        }
    }
    for s in ["ShaderCache", "GrShaderCache", "GraphiteDawnCache"] {
        c.globs.push(j(user_data, s));
    }
    c
}

/// Why a temp root is refused (None when it's a sane temp folder).
fn temp_root_problem(root: &str, system_temp: bool) -> Option<&'static str> {
    let r = root.trim().trim_end_matches(['\\', '/']);
    if r.is_empty() || !is_abs_drive(r) {
        return Some("The folder path isn't valid.");
    }
    let low = r.replace('/', "\\").to_lowercase();
    if low.len() <= 3 {
        return Some("That would empty a whole drive.");
    }
    let win = win_dir().trim_end_matches('\\').to_lowercase();
    let sysdrive = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".into())
        .to_lowercase();
    let home = user_dir().trim_end_matches('\\').to_lowercase();
    let pd = pd_dir().trim_end_matches('\\').to_lowercase();
    if low == win
        || low == format!("{win}\\system32")
        || low == sysdrive
        || low == format!("{sysdrive}\\users")
        || low == home
        || low == pd
        || low == format!("{pd}\\microsoft")
    {
        return Some("Windows doesn't allow cleaning this folder.");
    }
    if system_temp {
        if low != format!("{win}\\temp") {
            return Some("Windows' temp folder is not where Windows keeps it.");
        }
    } else if low == format!("{win}\\temp") {
        return Some("That is Windows' own temp folder, not the user's.");
    }
    None
}

fn categories() -> Vec<Cat> {
    let local = local_dir();
    let roam = roam_dir();
    let win = win_dir();
    let pd = pd_dir();
    let mut v: Vec<Cat> = Vec::new();

    // temp folders
    let mut ut = base_cat(
        "user_temp",
        "User temporary files",
        "Windows",
        "Files programs leave in %TEMP%. Folders used recently or by a running program are kept.",
    );
    ut.temp = true;
    let tmp = std::env::var("TEMP")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| std::env::temp_dir().to_string_lossy().to_string());
    match temp_root_problem(&tmp, false) {
        Some(w) => ut.refused = Some(w.to_string()),
        None => ut.globs.push(tmp),
    }
    v.push(ut);

    let mut wt = base_cat("win_temp", "Windows temporary files", "Windows", "");
    wt.temp = true;
    wt.admin = true;
    let wtmp = j(&win, "Temp");
    match temp_root_problem(&wtmp, true) {
        Some(w) => wt.refused = Some(w.to_string()),
        None => wt.globs.push(wtmp),
    }
    v.push(wt);

    let mut thumbs = base_cat(
        "thumbs",
        "Thumbnail cache",
        "Windows",
        "Windows rebuilds them when you open folders.",
    );
    thumbs
        .files
        .push(j(&local, "Microsoft\\Windows\\Explorer\\thumbcache_*.db"));
    thumbs
        .files
        .push(j(&local, "Microsoft\\Windows\\Explorer\\iconcache_*.db"));
    v.push(thumbs);

    let mut dumps = base_cat("dumps", "Crash dumps and error reports", "Windows", "");
    for g in [
        j(&local, "CrashDumps"),
        j(&win, "Minidump"),
        j(&pd, "Microsoft\\Windows\\WER\\ReportArchive"),
        j(&pd, "Microsoft\\Windows\\WER\\ReportQueue"),
        j(&local, "Microsoft\\Windows\\WER\\ReportArchive"),
        j(&local, "Microsoft\\Windows\\WER\\ReportQueue"),
    ] {
        dumps.globs.push(g);
    }
    dumps.files.push(j(&win, "MEMORY.DMP"));
    v.push(dumps);

    let mut wu = base_cat(
        "wu_cache",
        "Windows Update downloads",
        "Windows",
        "Updates that are already installed. Unchecked by default.",
    );
    wu.admin = true;
    wu.default = Some(false);
    wu.globs.push(j(&win, "SoftwareDistribution\\Download"));
    v.push(wu);

    let mut dol = base_cat("do_cache", "Delivery Optimization", "Windows", "");
    dol.admin = true;
    dol.default = Some(false);
    dol.globs.push(j(
        &win,
        "ServiceProfiles\\NetworkService\\AppData\\Local\\Microsoft\\Windows\\DeliveryOptimization\\Cache",
    ));
    v.push(dol);

    v.push(browser_cat(
        "chrome",
        "Google Chrome",
        &j(&local, "Google\\Chrome\\User Data"),
        "chrome.exe",
    ));
    v.push(browser_cat(
        "edge",
        "Microsoft Edge",
        &j(&local, "Microsoft\\Edge\\User Data"),
        "msedge.exe",
    ));
    v.push(browser_cat(
        "brave",
        "Brave",
        &j(&local, "BraveSoftware\\Brave-Browser\\User Data"),
        "brave.exe",
    ));

    let mut opera = base_cat("opera", "Opera", "Browsers", "");
    opera.process = "opera.exe";
    opera
        .globs
        .push(j(&local, "Opera Software\\Opera Stable\\Cache"));
    opera
        .globs
        .push(j(&local, "Opera Software\\Opera GX Stable\\Cache"));
    v.push(opera);

    let mut ff = base_cat("firefox", "Firefox", "Browsers", "");
    ff.process = "firefox.exe";
    ff.globs
        .push(j(&local, "Mozilla\\Firefox\\Profiles\\*\\cache2"));
    ff.globs
        .push(j(&local, "Mozilla\\Firefox\\Profiles\\*\\startupCache"));
    v.push(ff);

    let mut discord = base_cat("discord", "Discord", "Apps", "");
    discord.process = "discord.exe";
    for s in ["Cache", "Code Cache", "GPUCache"] {
        discord.globs.push(j(&roam, &format!("discord\\{s}")));
    }
    v.push(discord);

    let mut spotify = base_cat("spotify", "Spotify", "Apps", "");
    spotify.process = "spotify.exe";
    spotify.globs.push(j(&local, "Spotify\\Data"));
    spotify.globs.push(j(&local, "Spotify\\Browser\\Cache"));
    v.push(spotify);

    let mut steam = base_cat("steam_web", "Steam (built-in browser)", "Apps", "");
    steam.process = "steamwebhelper.exe";
    steam.globs.push(j(&local, "Steam\\htmlcache"));
    v.push(steam);

    let mut nv = base_cat(
        "nvidia",
        "NVIDIA/DirectX shader cache",
        "Apps",
        "Games rebuild it; after cleaning, the first session may take longer to load.",
    );
    nv.default = Some(false);
    nv.globs.push(j(&local, "NVIDIA\\DXCache"));
    nv.globs.push(j(&local, "NVIDIA\\GLCache"));
    nv.globs.push(j(&local, "D3DSCache"));
    v.push(nv);

    let mut rec = base_cat("recycle", "Recycle Bin", "Windows", "");
    rec.recycle = true;
    v.push(rec);

    v
}

// ---------------------------------------------------------------- glob & walking
fn wild_match(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    // classic iterative wildcard match with '*' and '?'
    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = ni;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn has_wild(s: &str) -> bool {
    s.contains('*') || s.contains('?')
}

/// Expand a Windows pattern (backslash separated, `*` and `?` per component). `[` has no special meaning.
fn glob_path(pattern: &str) -> Vec<PathBuf> {
    if pattern.is_empty() || !is_abs_drive(pattern) {
        return Vec::new();
    }
    let parts: Vec<&str> = pattern.split('\\').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return Vec::new();
    }
    let mut cur: Vec<PathBuf> = vec![PathBuf::from(format!("{}\\", parts[0]))];
    for comp in &parts[1..] {
        let mut next: Vec<PathBuf> = Vec::new();
        for base in &cur {
            if has_wild(comp) {
                if let Ok(rd) = std::fs::read_dir(base) {
                    let mut hits: Vec<PathBuf> = rd
                        .flatten()
                        .filter(|e| wild_match(comp, &e.file_name().to_string_lossy()))
                        .map(|e| e.path())
                        .collect();
                    hits.sort();
                    next.extend(hits);
                }
            } else {
                let p = base.join(comp);
                if p.symlink_metadata().is_ok() {
                    next.push(p);
                }
            }
        }
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    cur
}

fn is_reparse(md: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes() & 0x400 != 0
}

fn expand_cat(c: &Cat) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    if c.refused.is_some() {
        return (dirs, files);
    }
    for g in &c.globs {
        if is_abs_drive(g) {
            for p in glob_path(g) {
                if let Ok(md) = p.symlink_metadata() {
                    if md.is_dir() && !is_reparse(&md) {
                        dirs.push(p);
                    }
                }
            }
        }
    }
    for g in &c.files {
        if is_abs_drive(g) {
            for p in glob_path(g) {
                if let Ok(md) = p.symlink_metadata() {
                    if md.is_file() {
                        files.push(p);
                    }
                }
            }
        }
    }
    (dirs, files)
}

fn mtime_s(md: &std::fs::Metadata) -> f64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

struct WalkOut {
    files: u64,
    size: u64,
    found: Vec<(PathBuf, u64)>,
    newest: f64,
}

#[allow(clippy::type_complexity)]
fn list_dir(
    cur: &Path,
    grace_secs: f64,
    now: f64,
    collect: bool,
) -> (Vec<PathBuf>, u64, u64, Vec<(PathBuf, u64)>, f64) {
    let mut subdirs = Vec::new();
    let mut files = 0u64;
    let mut size = 0u64;
    let mut found = Vec::new();
    let mut newest = 0f64;
    let Ok(rd) = std::fs::read_dir(cur) else {
        return (subdirs, files, size, found, newest);
    };
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue };
        if is_reparse(&md) {
            continue;
        }
        if md.is_dir() {
            subdirs.push(e.path());
            let m = mtime_s(&md);
            if m > newest {
                newest = m;
            }
            continue;
        }
        if !md.is_file() {
            continue;
        }
        let m = mtime_s(&md);
        if m > newest {
            newest = m;
        }
        if grace_secs > 0.0 && now - m < grace_secs {
            continue;
        }
        files += 1;
        size += md.len();
        if collect {
            found.push((e.path(), md.len()));
        }
    }
    (subdirs, files, size, found, newest)
}

fn walk_dirs(
    dirs: &[PathBuf],
    grace_secs: f64,
    collect: bool,
    cancel: &dyn Fn() -> bool,
) -> WalkOut {
    let now = super::util::now_s();
    let mut out = WalkOut {
        files: 0,
        size: 0,
        found: Vec::new(),
        newest: 0.0,
    };
    let mut stack: Vec<PathBuf> = dirs.to_vec();
    while let Some(d) = stack.pop() {
        if cancel() {
            break;
        }
        let (subs, f, s, found, newest) = list_dir(&d, grace_secs, now, collect);
        out.files += f;
        out.size += s;
        if newest > out.newest {
            out.newest = newest;
        }
        if collect {
            out.found.extend(found);
        }
        stack.extend(subs);
    }
    out
}

// ---------------------------------------------------------------- processes / in-use approximation
fn process_names() -> HashSet<String> {
    let mut out = HashSet::new();
    if let Some((_, stdout, _)) = super::util::run_exe("tasklist", &["/FO", "CSV", "/NH"], 15) {
        for line in stdout.lines() {
            let l = line.trim();
            if let Some(rest) = l.strip_prefix('"') {
                if let Some(end) = rest.find('"') {
                    out.insert(rest[..end].to_lowercase());
                }
            }
        }
    }
    out
}

struct InUse {
    /// parent folder of a running executable (normalised lowercase) -> process name
    dirs: HashMap<String, String>,
    /// full path of running executables (normalised lowercase)
    files: HashSet<String>,
}

fn norm_key(p: &str) -> String {
    p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// Running programs and where their own executable lives. Used as the "who is using this folder" query:
/// a temp folder is reported in use when a running program's executable is inside it.
fn in_use_index() -> InUse {
    let mut iu = InUse {
        dirs: HashMap::new(),
        files: HashSet::new(),
    };
    let script = "Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path } | ForEach-Object { [pscustomobject]@{ n=$_.Name; p=$_.Path } } | ConvertTo-Json -Compress";
    let Some(v) = super::util::run_ps(script, 8) else {
        return iu;
    };
    for p in super::util::to_array(v) {
        let path = super::util::sv(&p, "p");
        if path.is_empty() {
            continue;
        }
        let name = super::util::sv(&p, "n").to_lowercase();
        let name = if name.ends_with(".exe") {
            name
        } else {
            format!("{name}.exe")
        };
        let lower = norm_key(&path);
        iu.files.insert(lower.clone());
        if let Some((parent, _)) = lower.rsplit_once('\\') {
            iu.dirs.entry(parent.to_string()).or_insert(name);
        }
    }
    iu
}

impl InUse {
    fn for_dir(&self, norm: &str) -> Option<String> {
        if let Some(n) = self.dirs.get(norm) {
            return Some(n.clone());
        }
        let pre = format!("{norm}\\");
        for f in &self.files {
            if f.starts_with(&pre) {
                if let Some((parent, _)) = f.rsplit_once('\\') {
                    return self.dirs.get(parent).cloned();
                }
            }
        }
        None
    }
    fn for_file(&self, norm: &str) -> bool {
        self.files.contains(norm)
    }
}

// ---------------------------------------------------------------- temp folder rows
struct TempRow {
    name: String,
    path: PathBuf,
    kind: &'static str,
    size: u64,
    files: u64,
    kept: u64,
    kept_size: u64,
    newest: f64,
    status: &'static str,
    reason: String,
    items: Vec<(PathBuf, u64)>,
    root: PathBuf,
}

fn excluded(path: &str, exclude: &[String]) -> bool {
    if exclude.is_empty() {
        return false;
    }
    let n = norm_key(path);
    let base = Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    for x in exclude {
        let x = x.trim();
        if x.is_empty() || x.starts_with("loose:") {
            continue;
        }
        if is_abs_drive(x) {
            let xn = norm_key(x);
            if !xn.is_empty() && (n == xn || n.starts_with(&format!("{xn}\\"))) {
                return true;
            }
        } else if base == x.to_lowercase() {
            return true;
        }
    }
    false
}

/// First-level view of a temp folder: one row per folder (or junction, or the loose files). Every row says
/// whether it will be cleaned and why not.
fn temp_entries(
    root: &Path,
    days: i64,
    exclude: &[String],
    in_use: &InUse,
    cancel: &dyn Fn() -> bool,
) -> Vec<TempRow> {
    let limit = days.max(0) as f64 * 86400.0;
    let now = super::util::now_s();
    let root_s = root.to_string_lossy().to_string();
    let skip_loose = exclude
        .iter()
        .any(|x| x.starts_with("loose:") && norm_key(&x["loose:".len()..]) == norm_key(&root_s));
    let mut rows: Vec<TempRow> = Vec::new();
    let mut loose = TempRow {
        name: tr::t("(files directly in this folder)"),
        path: root.to_path_buf(),
        kind: "files",
        size: 0,
        files: 0,
        kept: 0,
        kept_size: 0,
        newest: 0.0,
        status: "clean",
        reason: String::new(),
        items: Vec::new(),
        root: root.to_path_buf(),
    };
    let Ok(rd) = std::fs::read_dir(root) else {
        return rows;
    };
    let entries: Vec<std::fs::DirEntry> = rd.flatten().collect();
    let mut dirs: Vec<(PathBuf, std::fs::Metadata)> = Vec::new();
    let mut files: Vec<(PathBuf, std::fs::Metadata)> = Vec::new();
    for e in entries {
        if cancel() {
            return Vec::new();
        }
        let Ok(st) = e.metadata() else { continue };
        let is_link = e.file_type().map(|t| t.is_symlink()).unwrap_or(false) || is_reparse(&st);
        if is_link {
            rows.push(TempRow {
                name: e.file_name().to_string_lossy().to_string(),
                path: e.path(),
                kind: "link",
                size: 0,
                files: 0,
                kept: 0,
                kept_size: 0,
                newest: mtime_s(&st),
                status: "link",
                reason: tr::t("Link to another folder: never followed"),
                items: Vec::new(),
                root: root.to_path_buf(),
            });
            continue;
        }
        if st.is_dir() {
            dirs.push((e.path(), st));
        } else {
            files.push((e.path(), st));
        }
    }
    for (p, st) in &dirs {
        if cancel() {
            return Vec::new();
        }
        let w = walk_dirs(std::slice::from_ref(p), 0.0, false, cancel);
        let newest = w.newest.max(mtime_s(st));
        let pnorm = norm_key(&p.to_string_lossy());
        let (status, reason) = if excluded(&p.to_string_lossy(), exclude) {
            ("excluded", tr::t("You chose to always keep it"))
        } else if let Some(user) = in_use.for_dir(&pnorm) {
            ("in_use", tr::tf("In use by {name}", &[("name", user)]))
        } else if now - newest < limit {
            ("recent", tr::t("Used recently"))
        } else {
            ("clean", String::new())
        };
        rows.push(TempRow {
            name: p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default(),
            path: p.clone(),
            kind: "dir",
            size: w.size,
            files: w.files,
            kept: 0,
            kept_size: 0,
            newest,
            status,
            reason,
            items: Vec::new(),
            root: root.to_path_buf(),
        });
    }
    for (p, st) in &files {
        let m = mtime_s(st);
        if m > loose.newest {
            loose.newest = m;
        }
        let pnorm = norm_key(&p.to_string_lossy());
        if skip_loose
            || excluded(&p.to_string_lossy(), exclude)
            || in_use.for_file(&pnorm)
            || now - m < limit
        {
            loose.kept += 1;
            loose.kept_size += st.len();
            continue;
        }
        loose.files += 1;
        loose.size += st.len();
        loose.items.push((p.clone(), st.len()));
    }
    if loose.files > 0 || loose.kept > 0 {
        if skip_loose {
            loose.status = "excluded";
            loose.reason = tr::t("You chose to keep them");
            loose.files = loose.kept;
            loose.size = loose.kept_size;
            loose.kept = 0;
            loose.kept_size = 0;
            loose.items.clear();
        } else if loose.files == 0 {
            loose.status = "recent";
            loose.reason = tr::t("All of them are recent or in use");
        }
        rows.push(loose);
    }
    rows.sort_by(|a, b| {
        (a.status != "clean")
            .cmp(&(b.status != "clean"))
            .then_with(|| b.size.cmp(&a.size))
    });
    rows
}

fn row_json(r: &TempRow, short_n: usize) -> Value {
    json!({
        "name": r.name,
        "path": r.path.to_string_lossy(),
        "short": short_path(&r.path.to_string_lossy(), short_n),
        "kind": r.kind,
        "size": r.size,
        "files": r.files,
        "kept": r.kept,
        "keptSize": r.kept_size,
        "newest": r.newest,
        "status": r.status,
        "reason": r.reason,
    })
}

const ROWS_SENT: usize = 300;

fn clean_opts(opts: &Value) -> (i64, Vec<String>) {
    let raw = opts.get("days").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_f64().map(|f| f as i64))
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    });
    let days = match raw {
        Some(d) if d == 1 || d == 7 || d == 30 => d,
        _ => 7,
    };
    let exclude: Vec<String> = opts
        .get("exclude")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|x| {
                    x.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| x.to_string())
                })
                .filter(|s| !s.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    (days, exclude)
}

struct Measured {
    idx: usize,
    row: Value,
}

fn measure_cat(
    idx: usize,
    c: &Cat,
    days: i64,
    exclude: &[String],
    in_use: Option<Arc<InUse>>,
    cancel: Arc<AtomicBool>,
) -> Measured {
    let is_admin = admin();
    let procs = process_names();
    let busy = if !c.process.is_empty() && procs.contains(c.process) {
        c.process.to_string()
    } else {
        String::new()
    };
    let (dirs, files) = expand_cat(c);
    let mut size: u64 = 0;
    let mut count: u64 = 0;
    let mut rows_out: Option<Vec<Value>> = None;
    let mut kept_size: u64 = 0;
    let mut kept_count: u64 = 0;
    let mut rest: Option<Value> = None;

    if c.recycle {
        let (s, n) = recycle_info();
        size = s as u64;
        count = n as u64;
    } else if c.temp {
        let iu = in_use.unwrap_or_else(|| {
            Arc::new(InUse {
                dirs: HashMap::new(),
                files: HashSet::new(),
            })
        });
        let mut rows: Vec<TempRow> = Vec::new();
        let cf = || cancel.load(Ordering::Relaxed);
        for d in &dirs {
            rows.extend(temp_entries(d, days, exclude, &iu, &cf));
        }
        rows.sort_by(|a, b| {
            (a.status != "clean")
                .cmp(&(b.status != "clean"))
                .then_with(|| b.size.cmp(&a.size))
        });
        for r in &rows {
            if r.status == "clean" {
                size += r.size;
                count += r.files;
            }
        }
        for r in rows.iter().filter(|r| r.status != "clean") {
            kept_size += r.size;
            kept_count += 1;
        }
        if rows.len() > ROWS_SENT {
            let more: Vec<&TempRow> = rows[ROWS_SENT..]
                .iter()
                .filter(|r| r.status == "clean")
                .collect();
            if !more.is_empty() {
                rest = Some(json!({
                    "size": more.iter().map(|r| r.size).sum::<u64>(),
                    "files": more.iter().map(|r| r.files).sum::<u64>(),
                    "count": more.len(),
                }));
            }
        }
        rows_out = Some(
            rows.iter()
                .take(ROWS_SENT)
                .map(|r| row_json(r, 70))
                .collect(),
        );
    } else {
        let cf = || cancel.load(Ordering::Relaxed);
        let w = walk_dirs(&dirs, 0.0, false, &cf);
        size = w.size;
        count = w.files;
        for f in &files {
            if let Ok(md) = f.metadata() {
                if md.is_file() {
                    size += md.len();
                    count += 1;
                }
            }
        }
    }

    let mut paths: Vec<String> = Vec::new();
    if c.recycle {
        paths.push(tr::t("All drives"));
    } else {
        for d in dirs.iter().take(4) {
            paths.push(short_path(&d.to_string_lossy(), 64));
        }
        for f in files.iter().take(2) {
            paths.push(short_path(&f.to_string_lossy(), 64));
        }
        if paths.is_empty() {
            paths.push(tr::t("(not present on this PC)"));
        }
    }

    let mut row = json!({
        "id": c.id,
        "g": tr::t(c.group),
        "label": tr::t(c.label),
        "size": size,
        "files": count,
        "def": c.is_default(),
        "admin": c.admin,
        "needs_admin": c.admin && !is_admin,
        "busy": busy,
        "desc": c.desc_text(),
        "paths": paths,
        "temp": c.temp,
    });
    if let Some(w) = &c.refused {
        row["skipped"] = json!(true);
        row["skipReason"] = json!(tr::t(w));
    }
    if let Some(rows) = rows_out {
        row["rows"] = json!(rows);
        row["keptSize"] = json!(kept_size);
        row["keptCount"] = json!(kept_count);
        if let Some(r) = rest {
            row["rest"] = r;
        }
    }
    Measured { idx, row }
}

/// `optimizer.clean_scan(opts)`: measures every cleaner category for real without deleting anything.
pub fn clean_scan(job: &mut Job, opts: &Value) -> Result<Value, JobError> {
    let (days, exclude) = clean_opts(opts);
    let cats = categories();
    let n = cats.len().max(1);
    let has_temp = cats.iter().any(|c| c.temp);
    let in_use: Option<Arc<InUse>> = if has_temp {
        job.progress(
            Some(0.02),
            Some(&tr::t("Checking which folders running programs are using…")),
            Value::Null,
            true,
        );
        Some(Arc::new(in_use_index()))
    } else {
        None
    };
    job.check()?;
    let cancel = Arc::new(AtomicBool::new(false));
    let mut rows: Vec<Option<Value>> = vec![None; n];
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel::<Measured>();
        for (i, c) in cats.iter().enumerate() {
            let tx = tx.clone();
            let exclude = exclude.clone();
            let in_use = in_use.clone();
            let cancel = cancel.clone();
            scope.spawn(move || {
                let m = measure_cat(i, c, days, &exclude, in_use, cancel);
                let _ = tx.send(m);
            });
        }
        drop(tx);
        let mut done = 0usize;
        let mut last = Instant::now() - Duration::from_secs(1);
        while done < n {
            if job.cancelled() {
                cancel.store(true, Ordering::Relaxed);
                break;
            }
            match rx.recv_timeout(Duration::from_millis(120)) {
                Ok(m) => {
                    done += 1;
                    rows[m.idx] = Some(m.row);
                    let pct = 0.05 + 0.94 * (done as f64) / (n as f64);
                    let msg = if done >= n {
                        String::new()
                    } else {
                        tr::tf(
                            "Measured {done} of {total} categories",
                            &[("done", done.to_string()), ("total", n.to_string())],
                        )
                    };
                    if last.elapsed() >= Duration::from_millis(100) || done >= n {
                        last = Instant::now();
                        job.progress(Some(pct.min(0.99)), Some(&msg), Value::Null, true);
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    job.check()?;
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    Ok(Value::Array(rows.into_iter().flatten().collect()))
}

// ---------------------------------------------------------------- recycle bin FFI
#[repr(C)]
struct ShQueryRbInfo {
    cb_size: u32,
    size: i64,
    num_items: i64,
}

#[link(name = "shell32")]
extern "system" {
    fn SHQueryRecycleBinW(root: *const u16, info: *mut ShQueryRbInfo) -> i32;
    fn SHEmptyRecycleBinW(hwnd: *mut core::ffi::c_void, root: *const u16, flags: u32) -> i32;
}

fn recycle_info() -> (i64, i64) {
    let mut info = ShQueryRbInfo {
        cb_size: std::mem::size_of::<ShQueryRbInfo>() as u32,
        size: 0,
        num_items: 0,
    };
    let r = unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut info) };
    if r == 0 {
        (info.size, info.num_items)
    } else {
        (0, 0)
    }
}

fn empty_recycle_bin() -> bool {
    let r = unsafe { SHEmptyRecycleBinW(std::ptr::null_mut(), std::ptr::null(), 0x7) };
    r == 0 || r == -2147418113
}

fn tidy_dirs(root: &Path, remove_root: bool) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue };
        if is_reparse(&md) {
            continue;
        }
        if md.is_dir() {
            let p = e.path();
            tidy_dirs(&p, true);
        }
    }
    if remove_root {
        let _ = std::fs::remove_dir(root);
    }
}

struct CleanPlan {
    id: String,
    found: Option<Vec<(PathBuf, u64)>>,
    tidy: Vec<(PathBuf, bool)>,
}

fn path_is_abs(p: &str) -> bool {
    is_abs_drive(p)
}

/// `optimizer.clean(ids, opts)`: deletes the chosen categories with real progress and a real Cancel.
pub fn clean(job: &mut Job, ids: &[String], opts: &Value) -> Result<Value, JobError> {
    let (days, exclude) = clean_opts(opts);
    let cats = categories();
    let by_id: HashMap<&str, &Cat> = cats.iter().map(|c| (c.id, c)).collect();
    let is_admin = admin();
    let procs = process_names();
    let cancel_flag = job.cancel_flag();
    let mut skipped_cats: Vec<String> = Vec::new();
    let mut busy_cats: Vec<String> = Vec::new();
    let mut run: Vec<&Cat> = Vec::new();
    for cid in ids {
        let Some(c) = by_id.get(cid.as_str()) else {
            continue;
        };
        if c.admin && !is_admin {
            skipped_cats.push(cid.clone());
        } else if !c.process.is_empty() && procs.contains(c.process) {
            busy_cats.push(cid.clone());
        } else {
            run.push(c);
        }
    }
    job.progress(
        Some(0.01),
        Some(&tr::t("Checking which folders running programs are using…")),
        Value::Null,
        true,
    );
    let need_iu = run.iter().any(|c| c.temp);
    let iu = if need_iu {
        in_use_index()
    } else {
        InUse {
            dirs: HashMap::new(),
            files: HashSet::new(),
        }
    };
    job.check()?;

    // ---- build the deletion plan (measures everything first, like the original)
    let cf = || cancel_flag.load(Ordering::Relaxed);
    let mut plans: Vec<CleanPlan> = Vec::new();
    for (i, c) in run.iter().enumerate() {
        job.check()?;
        let label_low = tr::t(c.label).to_lowercase();
        job.progress(
            Some(0.02 + 0.08 * (i as f64) / (run.len().max(1) as f64)),
            Some(&tr::tf("Preparing {name}", &[("name", label_low)])),
            Value::Null,
            true,
        );
        if c.recycle {
            plans.push(CleanPlan {
                id: c.id.to_string(),
                found: None,
                tidy: Vec::new(),
            });
            continue;
        }
        let (dirs, files) = expand_cat(c);
        let mut found: Vec<(PathBuf, u64)> = Vec::new();
        let mut tidy: Vec<(PathBuf, bool)> = Vec::new();
        if c.temp {
            for d in &dirs {
                let rows = temp_entries(d, days, &exclude, &iu, &cf);
                let mut clean_dirs: Vec<PathBuf> = Vec::new();
                for r in &rows {
                    if r.status != "clean" {
                        continue;
                    }
                    if r.kind == "files" {
                        found.extend(r.items.iter().cloned());
                    } else if r.kind == "dir" {
                        clean_dirs.push(r.path.clone());
                        tidy.push((r.path.clone(), true));
                    }
                }
                if !clean_dirs.is_empty() {
                    let w = walk_dirs(&clean_dirs, 0.0, true, &cf);
                    found.extend(w.found);
                }
            }
        } else {
            for d in &dirs {
                let w = walk_dirs(std::slice::from_ref(d), 0.0, true, &cf);
                found.extend(w.found);
                tidy.push((d.clone(), false));
            }
            for f in &files {
                if let Ok(md) = f.metadata() {
                    if md.is_file() {
                        found.push((f.clone(), md.len()));
                    }
                }
            }
        }
        plans.push(CleanPlan {
            id: c.id.to_string(),
            found: Some(found),
            tidy,
        });
    }
    job.check()?;

    let total_files: u64 = plans
        .iter()
        .map(|p| match &p.found {
            Some(f) => f.len() as u64,
            None => recycle_info().1.max(0) as u64,
        })
        .sum();
    let total_bytes: u64 = plans
        .iter()
        .map(|p| match &p.found {
            Some(f) => f.iter().map(|(_, s)| *s).sum::<u64>(),
            None => recycle_info().0.max(0) as u64,
        })
        .sum();

    let mut freed: u64 = 0;
    let mut deleted: u64 = 0;
    let mut skipped: u64 = 0;
    let mut per: Map<String, Value> = Map::new();
    let mut partial: Vec<String> = Vec::new();
    let mut cancelled = false;
    let t0 = Instant::now();

    macro_rules! report {
        ($extra:expr, $force:expr) => {{
            let el = t0.elapsed().as_secs_f64().max(0.001);
            let rate = (deleted as f64 / el).round();
            let left = total_files.saturating_sub(deleted + skipped);
            let done = deleted + skipped;
            let pct = if total_files > 0 {
                (done as f64 / total_files as f64).min(0.99)
            } else {
                0.0
            };
            let text = tr::tf(
                "Deleted {n} of {total} files",
                &[("n", fmt_num(deleted)), ("total", fmt_num(total_files))],
            );
            let mut data = json!({
                "deleted": deleted,
                "total": total_files,
                "freed": freed,
                "totalBytes": total_bytes,
                "skipped": skipped,
                "current": "",
                "rate": rate,
                "eta": if rate > 1.0 { Some((left as f64 / rate).round() as i64) } else { None },
            });
            if let Some(more) = $extra {
                if let (Some(dst), Some(src)) = (data.as_object_mut(), more.as_object()) {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
            }
            job.progress(Some(pct), Some(&text), data, $force);
        }};
    }

    'plans: for plan in &plans {
        if job.cancelled() {
            cancelled = true;
            break;
        }
        let Some(c) = by_id.get(plan.id.as_str()) else {
            continue;
        };
        let before = freed;
        if plan.found.is_none() {
            let (size, count) = recycle_info();
            if empty_recycle_bin() {
                freed += size.max(0) as u64;
                deleted += count.max(0) as u64;
            }
            per.insert(plan.id.clone(), json!(freed - before));
            continue;
        }
        let label = tr::t(c.label);
        if c.temp {
            job.progress(
                Some((deleted + skipped) as f64 / total_files.max(1) as f64),
                Some(&label),
                Value::Null,
                true,
            );
        } else {
            job.progress(
                Some((deleted + skipped) as f64 / total_files.max(1) as f64),
                Some(&label),
                Value::Null,
                true,
            );
        }
        let found = plan.found.as_ref().unwrap();
        let went = deleted + skipped;
        let mut last_report = Instant::now() - Duration::from_millis(250);
        for (fp, size) in found {
            if job.cancelled() {
                break;
            }
            match std::fs::remove_file(fp) {
                Ok(()) => {
                    freed += *size;
                    deleted += 1;
                }
                Err(_) => skipped += 1,
            }
            if last_report.elapsed() >= Duration::from_millis(150) {
                last_report = Instant::now();
                let cur = fp
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                let cur = if path_is_abs(&cur) {
                    short_path(&cur, 60)
                } else {
                    cur
                };
                report!(Some(json!({"current": cur})), false);
            }
        }
        for (folder, remove_root) in &plan.tidy {
            tidy_dirs(folder, *remove_root);
        }
        per.insert(plan.id.clone(), json!(freed - before));
        let cut = (deleted + skipped - went) < found.len() as u64;
        let mut extra = json!({ "id": plan.id, "catFreed": freed - before });
        if cut && job.cancelled() {
            partial.push(plan.id.clone());
            extra["partial"] = json!(true);
        }
        report!(Some(extra), true);
        if job.cancelled() {
            cancelled = true;
            break 'plans;
        }
    }
    if job.cancelled() {
        cancelled = true;
    }
    report!(Option::<Value>::None, true);
    for (cid, f) in &per {
        if let Some(c) = by_id.get(cid.as_str()) {
            job.progress(
                None,
                Some(&tr::t(c.label)),
                json!({ "id": cid, "catFreed": f, "partial": partial.contains(cid), "force": true }),
                true,
            );
        }
    }
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    Ok(json!({
        "freed": freed,
        "deleted": deleted,
        "skipped": skipped,
        "cancelled": cancelled,
        "per": per,
        "partial": partial,
        "skippedCats": skipped_cats,
        "busyCats": busy_cats,
    }))
}

// ======================================================================================= Part 2: startup/services/registry/repair/perf

#[derive(Clone, Copy)]
struct SvcDef {
    id: &'static str,
    svc: &'static [&'static str],
    name: &'static str,
    desc: &'static str,
    bal: Option<&'static str>,
    max: Option<&'static str>,
    warn: &'static str,
    printers: bool,
}

const SERVICES: &[SvcDef] = &[
    SvcDef { id: "DiagTrack", svc: &["DiagTrack"], name: "Windows telemetry", desc: "Sends usage and diagnostic data to Microsoft.", bal: Some("disabled"), max: Some("disabled"), warn: "", printers: false },
    SvcDef { id: "dmwappushservice", svc: &["dmwappushservice"], name: "Telemetry messages (WAP Push)", desc: "Helps telemetry receive messages.", bal: Some("disabled"), max: Some("disabled"), warn: "", printers: false },
    SvcDef { id: "Fax", svc: &["Fax"], name: "Fax", desc: "Send and receive faxes.", bal: Some("disabled"), max: Some("disabled"), warn: "", printers: false },
    SvcDef { id: "RetailDemo", svc: &["RetailDemo"], name: "Retail demo mode", desc: "Only used by display PCs in stores.", bal: Some("disabled"), max: Some("disabled"), warn: "", printers: false },
    SvcDef { id: "MapsBroker", svc: &["MapsBroker"], name: "Downloaded maps", desc: "Updates offline maps for the Maps app.", bal: Some("manual"), max: Some("disabled"), warn: "", printers: false },
    SvcDef { id: "RemoteRegistry", svc: &["RemoteRegistry"], name: "Remote registry", desc: "Lets another computer change this PC's registry.", bal: Some("disabled"), max: Some("disabled"), warn: "", printers: false },
    SvcDef { id: "WerSvc", svc: &["WerSvc"], name: "Error reporting", desc: "Sends reports to Microsoft when something fails.", bal: None, max: Some("disabled"), warn: "", printers: false },
    SvcDef { id: "Spooler", svc: &["Spooler"], name: "Print spooler", desc: "Needed to print.", bal: Some("manual"), max: Some("disabled"), warn: "", printers: true },
    SvcDef { id: "SysMain", svc: &["SysMain"], name: "SysMain (app preloading)", desc: "Loads the apps you use most into memory. On a fast SSD it's barely noticeable.", bal: None, max: Some("manual"), warn: "", printers: false },
    SvcDef { id: "WSearch", svc: &["WSearch"], name: "Search indexing", desc: "Builds the index that makes file search instant.", bal: None, max: Some("manual"), warn: "Searching for files from Start will be slower.", printers: false },
    SvcDef { id: "Xbox", svc: &["XblAuthManager", "XblGameSave", "XboxNetApiSvc", "XboxGipSvc"], name: "Xbox services", desc: "Xbox Live sign-in, saved games and networking.", bal: None, max: Some("manual"), warn: "If you play with Game Pass, use the Xbox app, Game Bar or an Xbox controller, leave them on (Xbox Accessory Management is what controllers and Game Bar rely on).", printers: false },
    SvcDef { id: "lfsvc", svc: &["lfsvc"], name: "Geolocation", desc: "Gives your location to apps that ask for it.", bal: None, max: Some("disabled"), warn: "Apps that use your location will no longer know it.", printers: false },
    SvcDef { id: "PhoneSvc", svc: &["PhoneSvc"], name: "Phone service", desc: "Calls from the PC through your phone.", bal: None, max: Some("manual"), warn: "", printers: false },
    SvcDef { id: "WbioSrvc", svc: &["WbioSrvc"], name: "Biometrics", desc: "Windows Hello fingerprint and face recognition.", bal: None, max: None, warn: "If you sign in with your fingerprint or face, don't touch it.", printers: false },
];

fn is_admin() -> bool {
    admin()
}

fn prog_data_opt(parts: &[&str]) -> PathBuf {
    // The reference tool kept machine backups under ProgramData; WatchTower keeps data in its own data dir
    // but also looks in legacy locations when reading. Writes always go to WatchTower data dir.
    opt_data(parts)
}

fn now_id() -> String {
    super::util::new_bid()
}

fn unique_bid_in(folders: &[PathBuf]) -> String {
    for _ in 0..200 {
        let bid = now_id();
        let exists = folders
            .iter()
            .any(|f| f.join(&bid).exists() || f.join(format!("{bid}.json")).exists());
        if !exists {
            return bid;
        }
    }
    format!("bid-{}", super::util::now_ms())
}

fn write_json_atomic(path: &Path, data: &Value) -> io::Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let s = serde_json::to_string(data).map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
    std::fs::write(&tmp, s)?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e
    })
}

fn read_json_file(path: &Path) -> Option<Value> {
    let b = std::fs::read(path).ok()?;
    serde_json::from_slice(&b).ok()
}

fn ps_json(script: &str, timeout: u64) -> Option<Value> {
    super::util::run_ps(script, timeout)
}
fn ps_json_list(script: &str, timeout: u64) -> Vec<Value> {
    match ps_json(script, timeout) {
        Some(Value::Array(a)) => a,
        Some(Value::Object(_)) => vec![ps_json(script, timeout).unwrap_or(Value::Null)],
        Some(v) if !v.is_null() => vec![v],
        _ => Vec::new(),
    }
}
fn ps_text(script: &str, timeout: u64) -> String {
    super::util::run_ps_text(script, timeout).unwrap_or_default()
}

fn _admin() -> bool {
    admin()
}
fn _need_admin() -> Value {
    need_admin()
}

// --------------------------------------------------------------------------------------- startup
fn file_company(path: &str) -> String {
    unsafe {
        type DWORD = u32;
        type UINT = u32;
        type LPCWSTR = *const u16;
        type LPVOID = *mut std::ffi::c_void;
        type BOOL = i32;
        #[link(name = "version")]
        extern "system" {
            fn GetFileVersionInfoSizeW(lptstrFilename: LPCWSTR, lpdwHandle: *mut DWORD) -> DWORD;
            fn GetFileVersionInfoW(
                lptstrFilename: LPCWSTR,
                dwHandle: DWORD,
                dwLen: DWORD,
                lpData: LPVOID,
            ) -> BOOL;
            fn VerQueryValueW(
                pBlock: LPVOID,
                lpSubBlock: LPCWSTR,
                lplpBuffer: *mut LPVOID,
                puLen: *mut UINT,
            ) -> BOOL;
        }
        let w = crate::win::wide(std::ffi::OsStr::new(path));
        let mut handle: DWORD = 0;
        let size = GetFileVersionInfoSizeW(w.as_ptr(), &mut handle);
        if size == 0 {
            return String::new();
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(w.as_ptr(), 0, size, buf.as_mut_ptr() as LPVOID) == 0 {
            return String::new();
        }
        let mut trans_ptr: LPVOID = std::ptr::null_mut();
        let mut trans_len: UINT = 0;
        let sub = crate::win::wide(std::ffi::OsStr::new(r"\VarFileInfo\Translation"));
        let mut pairs: Vec<(u16, u16)> = Vec::new();
        if VerQueryValueW(
            buf.as_mut_ptr() as LPVOID,
            sub.as_ptr(),
            &mut trans_ptr,
            &mut trans_len,
        ) != 0
            && trans_len >= 4
        {
            let count = (trans_len as usize) / 4;
            let slice = std::slice::from_raw_parts(trans_ptr as *const u16, count * 2);
            for i in 0..count {
                pairs.push((slice[i * 2], slice[i * 2 + 1]));
            }
        }
        if pairs.is_empty() {
            pairs.push((0x0409, 0x04B0));
        }
        for (lang, cp) in pairs {
            for key in ["CompanyName", "FileDescription", "ProductName"] {
                let q = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{key}");
                let qw = crate::win::wide(std::ffi::OsStr::new(&q));
                let mut ptr: LPVOID = std::ptr::null_mut();
                let mut len: UINT = 0;
                if VerQueryValueW(buf.as_mut_ptr() as LPVOID, qw.as_ptr(), &mut ptr, &mut len) != 0
                    && len > 0
                {
                    let slice = std::slice::from_raw_parts(ptr as *const u16, len as usize);
                    let s = crate::win::from_wide_until(slice);
                    let s = s.trim().to_string();
                    if !s.is_empty() && key == "CompanyName" {
                        return s;
                    }
                }
            }
        }
        String::new()
    }
}

fn cstr_u8(data: &[u8], off: usize) -> String {
    let mut end = off;
    while end < data.len() && data[end] != 0 {
        end += 1;
    }
    String::from_utf8_lossy(&data[off..end]).to_string()
}
fn cstr_u16(data: &[u8], off: usize) -> String {
    let mut end = off;
    while end + 1 < data.len() {
        let v = u16::from_le_bytes([data[end], data[end + 1]]);
        if v == 0 {
            break;
        }
        end += 2;
    }
    let mut u = Vec::new();
    let mut i = off;
    while i + 1 <= end {
        u.push(u16::from_le_bytes([data[i], data[i + 1]]));
        i += 2;
    }
    String::from_utf16_lossy(&u)
}
fn u16_at(data: &[u8], off: usize) -> u16 {
    if off + 2 <= data.len() {
        u16::from_le_bytes([data[off], data[off + 1]])
    } else {
        0
    }
}
fn u32_at(data: &[u8], off: usize) -> u32 {
    if off + 4 <= data.len() {
        u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
    } else {
        0
    }
}
fn i32_at(data: &[u8], off: usize) -> i32 {
    u32_at(data, off) as i32
}

fn read_lnk(path: &str) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    out.insert("target".into(), json!(""));
    out.insert("workdir".into(), json!(""));
    out.insert("icon".into(), json!(""));
    out.insert("args".into(), json!(""));
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(_) => return out,
    };
    if data.len() < 0x4c {
        return out;
    }
    let flags = u32_at(&data, 0x14);
    let mut off: usize = 0x4c;
    if flags & 0x01 != 0 {
        // HAS_ID_LIST
        if off + 2 > data.len() {
            return out;
        }
        let sz = u16_at(&data, off) as usize;
        off += 2 + sz;
    }
    if flags & 0x02 != 0 {
        // HAS_LINK_INFO
        if off + 4 > data.len() {
            return out;
        }
        let li_size = u32_at(&data, off) as usize;
        if li_size >= 0x1C && off + li_size <= data.len() {
            let li = &data[off..off + li_size];
            let li_flags = u32_at(li, 8);
            let base_off = u32_at(li, 16) as usize;
            if li_flags & 1 != 0 && base_off + 4 <= li.len() {
                let lbase_off = u32_at(li, base_off) as usize;
                if lbase_off < li.len() {
                    let t = cstr_u8(li, lbase_off);
                    if !t.is_empty() {
                        out.insert("target".into(), json!(t));
                    }
                }
            }
            // unicode base path
            if li.len() >= 0x24 {
                let ub = u32_at(li, 28) as usize;
                if ub > 0 && ub < li.len() {
                    let t = cstr_u16(li, ub);
                    if !t.is_empty() {
                        out.insert("target".into(), json!(t));
                    }
                }
            }
        }
        off += li_size;
    }
    // string data
    let is_unicode = flags & 0x80 != 0;
    let read_str = |d: &[u8], off: &mut usize| -> String {
        if *off + 2 > d.len() {
            return String::new();
        }
        let cch = u16_at(d, *off) as usize;
        *off += 2;
        if is_unicode {
            let need = cch * 2;
            if *off + need > d.len() {
                return String::new();
            }
            let mut u = Vec::with_capacity(cch);
            for i in 0..cch {
                u.push(u16_at(d, *off + i * 2));
            }
            *off += need;
            String::from_utf16_lossy(&u)
        } else {
            if *off + cch > d.len() {
                return String::new();
            }
            let s = String::from_utf8_lossy(&d[*off..*off + cch]).to_string();
            *off += cch;
            s
        }
    };
    let mut name = String::new();
    let mut rel = String::new();
    let mut args_s = String::new();
    let mut icon = String::new();
    if flags & 0x04 != 0 {
        name = read_str(&data, &mut off);
    }
    if flags & 0x08 != 0 {
        rel = read_str(&data, &mut off);
    }
    if flags & 0x10 != 0 {
        let _ = read_str(&data, &mut off);
    }
    if flags & 0x20 != 0 {
        args_s = read_str(&data, &mut off);
    }
    if flags & 0x40 != 0 {
        icon = read_str(&data, &mut off);
    }
    let _ = name;
    // extra data blocks: ENVIRONMENTAL_VARIABLES
    let mut extra_off = off;
    while extra_off + 8 <= data.len() {
        let bsize = u32_at(&data, extra_off) as usize;
        if bsize < 4 {
            break;
        }
        if extra_off + bsize > data.len() {
            break;
        }
        let sig = u32_at(&data, extra_off + 4);
        if sig == 0xA0000001 {
            // EnvironmentVariableDataBlock
            let t = cstr_u8(&data, extra_off + 8 + 260);
            let t = if t.is_empty() {
                cstr_u8(&data, extra_off + 8)
            } else {
                t
            };
            let u = cstr_u16(&data, extra_off + 8 + 260 + 520);
            let t = if !u.is_empty() { u } else { t };
            if !t.is_empty()
                && out
                    .get("target")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .is_empty()
            {
                out.insert("target".into(), json!(t));
            }
        }
        if sig == 0xA000000C {
            // IconEnvironmentDataBlock
            let t = cstr_u8(&data, extra_off + 8 + 260);
            let u = cstr_u16(&data, extra_off + 8 + 260 + 520);
            let t = if !u.is_empty() { u } else { t };
            if !t.is_empty() && icon.is_empty() {
                icon = t;
            }
        }
        extra_off += bsize;
    }
    // resolve relative
    if out
        .get("target")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .is_empty()
        && !rel.is_empty()
    {
        if let Some(parent) = Path::new(path).parent() {
            let p = parent.join(&rel);
            out.insert("target".into(), json!(p.to_string_lossy().to_string()));
        }
    }
    // icon fallback
    if out
        .get("target")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .is_empty()
        && !icon.is_empty()
    {
        let t = icon.split(',').next().unwrap_or("").to_string();
        out.insert("target".into(), json!(t));
        out.insert("from_icon".into(), json!(true));
    }
    for k in ["target", "workdir", "icon", "args"] {
        let v = out
            .get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !v.is_empty() {
            out.insert(k.into(), json!(expand_env(&v)));
        }
    }
    if !args_s.is_empty() {
        out.insert("args".into(), json!(args_s));
    }
    out
}

fn read_shortcut(path: &str) -> serde_json::Map<String, Value> {
    let p = path.to_lowercase();
    if p.ends_with(".lnk") {
        return read_lnk(path);
    }
    let mut out = serde_json::Map::new();
    out.insert("target".into(), json!(""));
    out.insert("icon".into(), json!(""));
    if p.ends_with(".url") {
        if let Ok(txt) = std::fs::read_to_string(path) {
            for line in txt.lines() {
                if let Some(v) = line.strip_prefix("URL=") {
                    out.insert("target".into(), json!(v.trim()));
                }
                if let Some(v) = line.strip_prefix("IconFile=") {
                    out.insert("icon".into(), json!(v.trim()));
                }
            }
        }
    }
    out
}

fn approved(hive_h: winreg::HKEY, sub: &str, name: &str) -> bool {
    let base = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
    let path = format!("{base}\\{sub}");
    if let Some(raw) = get_raw_view(hive_h, &path, name, V_DEFAULT) {
        if raw.bytes.len() >= 1 {
            let b = raw.bytes[0];
            // even = enabled, odd = disabled (Task Manager convention)
            return b % 2 == 0;
        }
    }
    // also check RunOnce/StartupFolder variants when asked
    true
}
fn set_approved(hive_h: winreg::HKEY, sub: &str, name: &str, enabled: bool) {
    let base = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
    let path = format!("{base}\\{sub}");
    let bytes: Vec<u8> = if enabled {
        let mut v = vec![0u8; 12];
        v[0] = 0x02;
        v
    } else {
        let mut v = vec![0u8; 12];
        v[0] = 0x03;
        // append FILETIME-ish 8 bytes (current time)
        let ft = ((super::util::now_s() as u64 + 11_644_473_600u64) * 10_000_000u64).to_le_bytes();
        v.extend_from_slice(&ft);
        v
    };
    let _ = set_raw_view(
        hive_h,
        &path,
        name,
        winreg::enums::REG_BINARY,
        &bytes,
        V_DEFAULT,
    );
}

fn exe_name_from_cmd(cmd: &str) -> String {
    let t = cmd.trim().trim_matches('"');
    // find .exe boundary
    let low = t.to_lowercase();
    if let Some(pos) = low.find(".exe") {
        let p = &t[..pos + 4];
        return Path::new(p)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| p.to_string());
    }
    t.split_whitespace()
        .next()
        .unwrap_or(t)
        .rsplit('\\')
        .next()
        .unwrap_or(t)
        .to_string()
}

fn image_path(cmd: &str) -> String {
    let mut cmd = expand_env(cmd.trim());
    if cmd.to_lowercase().starts_with("\\systemroot\\") {
        cmd = format!("{}\\{}", win_dir(), &cmd[12..]);
    }
    if cmd.starts_with('"') {
        return cmd[1..].split('"').next().unwrap_or("").to_string();
    }
    // shortest .exe/.sys/.dll before word boundary
    let low = cmd.to_lowercase();
    let mut best: Option<usize> = None;
    for ext in [".exe", ".sys", ".dll"] {
        let mut from = 0;
        while let Some(pos) = low[from..].find(ext) {
            let p = from + pos + ext.len();
            let ok = p == low.len() || !low.as_bytes()[p].is_ascii_alphanumeric();
            if ok {
                best = Some(best.map_or(p, |b| b.min(p)));
                break;
            }
            from = from + pos + 1;
        }
    }
    if let Some(p) = best {
        return cmd[..p].trim().to_string();
    }
    cmd.split_whitespace().next().unwrap_or("").to_string()
}

fn abs_missing(cmd: &str, _view: u32) -> bool {
    let exe = image_path(cmd);
    if exe.is_empty() {
        return false;
    }
    let low = exe.to_lowercase();
    if low.contains("msiexec") || low.contains("rundll32") {
        return false;
    }
    let ex = expand_env(&exe);
    if is_abs_drive(&ex) {
        return !Path::new(&ex).exists();
    }
    false
}

#[derive(Clone)]
struct StartupEntry {
    id: String,
    name: String,
    command: String,
    exe: String,
    company: String,
    enabled: bool,
    type_: String, // run|folder|task|service
    where_: String,
    hive: String,
    view: u32,
    missing: bool,
    locked: bool,
    path: String,
}

fn list_run_entries() -> Vec<StartupEntry> {
    let mut out = Vec::new();
    let specs: &[(winreg::HKEY, &str, u32, &str, &str)] = &[
        (
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            V_DEFAULT,
            "HKCU",
            "Run",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            V64,
            "HKLM",
            "Run",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            V32,
            "HKLM",
            "Run32",
        ),
    ];
    for (hive_h, path, view, hive, label) in specs {
        for (name, raw) in values_view(*hive_h, path, *view) {
            let cmd = raw_to_string(&raw);
            if cmd.trim().is_empty() {
                continue;
            }
            let en = approved(*hive_h, "Run", &name);
            let exe = image_path(&cmd);
            let missing = is_abs_drive(&expand_env(&exe)) && !Path::new(&expand_env(&exe)).exists();
            out.push(StartupEntry {
                id: format!("run|{hive}|{view}|{name}"),
                name: name.clone(),
                command: cmd.clone(),
                exe: exe.clone(),
                company: String::new(),
                enabled: en,
                type_: "run".into(),
                where_: label.to_string(),
                hive: hive.to_string(),
                view: *view,
                missing,
                locked: false,
                path: format!("{hive}\\{}\\{}: {}", path, name, name),
            });
        }
    }
    out
}

fn list_startup_folder_entries() -> Vec<StartupEntry> {
    let mut out = Vec::new();
    let user_start = j(
        &roam_dir(),
        r"Microsoft\Windows\Start Menu\Programs\Startup",
    );
    let common_start = j(&pd_dir(), r"Microsoft\Windows\Start Menu\Programs\Startup");
    for (dir, hive, hive_h) in [
        (user_start, "HKCU", HKEY_CURRENT_USER),
        (common_start, "HKLM", HKEY_LOCAL_MACHINE),
    ] {
        let rd = match std::fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for ent in rd.flatten() {
            let p = ent.path();
            let name = ent.file_name().to_string_lossy().to_string();
            if name.to_lowercase() == "desktop.ini" {
                continue;
            }
            let full = p.to_string_lossy().to_string();
            let sc = read_shortcut(&full);
            let target = sc
                .get("target")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let en = approved(hive_h, "StartupFolder", &full);
            let exe = if target.is_empty() {
                full.clone()
            } else {
                image_path(&target)
            };
            let missing = !target.is_empty()
                && is_abs_drive(&expand_env(&target))
                && !Path::new(&expand_env(&target)).exists();
            out.push(StartupEntry {
                id: format!("folder|{hive}|{full}"),
                name: name.clone(),
                command: target.clone(),
                exe: exe.clone(),
                company: String::new(),
                enabled: en,
                type_: "folder".into(),
                where_: "Startup folder".into(),
                hive: hive.into(),
                view: V_DEFAULT,
                missing,
                locked: false,
                path: full,
            });
        }
    }
    out
}

fn list_task_entries() -> Vec<StartupEntry> {
    let script = r#"
$ErrorActionPreference='SilentlyContinue'
Get-ScheduledTask | ForEach-Object {
  $t=$_; $trigs=@($t.Triggers | ForEach-Object { $_.CimClass.CimClassName })
  $has = $false
  foreach($x in $trigs){ if($x -match 'LogonTrigger|BootTrigger'){ $has=$true } }
  if(-not $has){ return }
  $a = $t.Actions | Where-Object { $_.CimClass.CimClassName -eq 'MSFT_TaskExecAction' } | Select-Object -First 1
  [pscustomobject]@{
    TaskName=$t.TaskName; TaskPath=$t.TaskPath; State=[string]$t.State; Author=[string]$t.Author;
    Execute=if($a){[string]$a.Execute}else{''}; Arguments=if($a){[string]$a.Arguments}else{''};
    Triggers=($trigs -join ',')
  }
} | ConvertTo-Json -Depth 4 -Compress
"#;
    let mut out = Vec::new();
    for v in ps_json_list(script, 30) {
        let tp = super::util::sv(&v, "TaskPath");
        if tp.to_lowercase().starts_with("\\microsoft\\") {
            continue;
        }
        let tn = super::util::sv(&v, "TaskName");
        let full = format!("{}{}", tp, tn);
        let state = super::util::sv(&v, "State");
        let enabled = state.to_lowercase() != "disabled";
        let exe0 = super::util::sv(&v, "Execute");
        let args = super::util::sv(&v, "Arguments");
        let cmd = if args.trim().is_empty() {
            exe0.clone()
        } else {
            format!("{} {}", exe0, args)
        };
        let exe = image_path(&exe0);
        let missing = is_abs_drive(&expand_env(&exe)) && !Path::new(&expand_env(&exe)).exists();
        out.push(StartupEntry {
            id: format!("task|{}", full),
            name: tn.clone(),
            command: cmd,
            exe,
            company: String::new(),
            enabled,
            type_: "task".into(),
            where_: "Task Scheduler".into(),
            hive: "HKLM".into(),
            view: V64,
            missing,
            locked: false,
            path: full,
        });
    }
    out
}

static CRITICAL_SVC: &[&str] = &[
    "wuauserv",
    "bits",
    "cryptsvc",
    "eventlog",
    "rpcss",
    "lsm",
    "winmgmt",
    "windefend",
    "mpssvc",
    "bfe",
    "dhcp",
    "dnscache",
    "netlogon",
    "schedule",
    "plugplay",
    "power",
    "audiosrv",
    "audioendpointbuilder",
    "msiserver",
    "trustedinstaller",
    "wscsvc",
    "sense",
];

fn list_service_entries() -> Vec<StartupEntry> {
    let mut out = Vec::new();
    let base = r"SYSTEM\CurrentControlSet\Services";
    let names = subkeys_view(HKEY_LOCAL_MACHINE, base, V64);
    let wind = win_dir().to_lowercase();
    for name in names {
        let p = format!("{base}\\{name}");
        let start = get_u32_view(HKEY_LOCAL_MACHINE, &p, "Start", V64).unwrap_or(99);
        if start != 2 {
            continue;
        }
        let typ = get_u32_view(HKEY_LOCAL_MACHINE, &p, "Type", V64).unwrap_or(0);
        if typ & 0x30 == 0 {
            continue;
        } // not a win32 service
        let image = get_str_view(HKEY_LOCAL_MACHINE, &p, "ImagePath", V64).unwrap_or_default();
        if image.is_empty() {
            continue;
        }
        let exe = expand_env(&image_path(&image));
        let exe_low = exe.to_lowercase();
        if !wind.is_empty() && exe_low.starts_with(&wind) {
            continue;
        }
        if exe.is_empty() {
            continue;
        }
        let display = get_str_view(HKEY_LOCAL_MACHINE, &p, "DisplayName", V64)
            .unwrap_or_else(|| name.clone());
        let missing = is_abs_drive(&exe) && !Path::new(&exe).exists();
        let locked = CRITICAL_SVC.iter().any(|s| s.eq_ignore_ascii_case(&name));
        out.push(StartupEntry {
            id: format!("service|{name}"),
            name: display,
            command: image,
            exe,
            company: String::new(),
            enabled: true,
            type_: "service".into(),
            where_: "Services".into(),
            hive: "HKLM".into(),
            view: V64,
            missing,
            locked,
            path: name.clone(),
        });
    }
    out
}

fn start_apps_cache() -> Vec<Value> {
    static C: OnceLock<Mutex<(f64, Vec<Value>)>> = OnceLock::new();
    let c = C.get_or_init(|| Mutex::new((0.0, Vec::new())));
    if let Ok(mut g) = c.lock() {
        if super::util::now_s() - g.0 < 60.0 {
            return g.1.clone();
        }
        let v = ps_json_list(
            "Get-StartApps | Select-Object Name, AppID | ConvertTo-Json -Compress",
            40,
        );
        g.0 = super::util::now_s();
        g.1 = v.clone();
        return v;
    }
    Vec::new()
}

fn store_logo(location: &str, logo_rel: &str) -> String {
    if logo_rel.is_empty() || location.is_empty() {
        return String::new();
    }
    let base = Path::new(location).join(logo_rel);
    let d = base.parent().unwrap_or(Path::new(location));
    let stem = base
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    if base.is_file() {
        return base.to_string_lossy().to_string();
    }
    let mut cands: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(d) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            let nl = n.to_lowercase();
            if nl.starts_with(&stem) && nl.ends_with(".png") {
                cands.push(n);
            }
        }
    }
    for pref in [
        "targetsize-48.",
        "targetsize-48_altform-unplated",
        "scale-200",
        "scale-100",
        "",
    ] {
        for f in &cands {
            if pref.is_empty() || f.to_lowercase().contains(pref) {
                return d.join(f).to_string_lossy().to_string();
            }
        }
    }
    String::new()
}

fn load_indirect(src: &str) -> Option<String> {
    unsafe {
        use windows_sys::Win32::UI::Shell::SHLoadIndirectString;
        let w = crate::win::wide(std::ffi::OsStr::new(src));
        let mut buf = [0u16; 512];
        let hr = SHLoadIndirectString(
            w.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            std::ptr::null_mut(),
        );
        if hr == 0 {
            let s = crate::win::from_wide_until(&buf);
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn resolve_resource(package_full_name: &str, name: &str, reference: &str) -> Option<String> {
    let mut res = reference
        .strip_prefix("ms-resource:")
        .unwrap_or(reference)
        .to_string();
    if !res.starts_with("//") {
        let tail = if res.contains('/') {
            res.clone()
        } else {
            format!("Resources/{res}")
        };
        res = format!("//{name}/{tail}");
    }
    let src = format!("@{{{}?ms-resource:{}}}", package_full_name, res);
    load_indirect(&src)
}

fn packaged_startup() -> Vec<Value> {
    let apps = start_apps_cache();
    let mut name_by_pfn: HashMap<String, String> = HashMap::new();
    for a in &apps {
        let appid = super::util::sv(a, "AppID");
        let nm = super::util::sv(a, "Name");
        if let Some((pfn, _)) = appid.split_once('!') {
            if !nm.is_empty() {
                name_by_pfn.entry(pfn.to_string()).or_insert(nm);
            }
        }
    }
    let pkgs = ps_json_list("Get-AppxPackage -PackageTypeFilter Main | Select-Object Name,PackageFamilyName,PackageFullName,InstallLocation,@{n='Pub';e={$_.PublisherDisplayName}} | ConvertTo-Json -Depth 4 -Compress", 40);
    let mut out = Vec::new();
    for p in pkgs {
        let loc = super::util::sv(&p, "InstallLocation");
        let mf = Path::new(&loc).join("AppxManifest.xml");
        if loc.is_empty() || !mf.exists() {
            continue;
        }
        let txt = std::fs::read_to_string(&mf)
            .or_else(|_| {
                let b = std::fs::read(&mf)?;
                Ok::<String, io::Error>(String::from_utf8_lossy(&b).to_string())
            })
            .unwrap_or_default();
        if !txt.to_lowercase().contains("windows.startuptask") {
            continue;
        }
        let pfn = super::util::sv(&p, "PackageFamilyName");
        let pfull = super::util::sv(&p, "PackageFullName");
        let pkg_name = super::util::sv(&p, "Name");
        let pub_ = super::util::sv(&p, "Pub");
        // minimal XML attribute extraction
        let mut pubname = String::new();
        // PublisherDisplayName
        if let Some(pos) = txt.find("PublisherDisplayName=") {
            let rest = &txt[pos + 22..];
            let q = rest.chars().next().unwrap_or('"');
            if q == '"' || q == '\'' {
                if let Some(end) = rest[1..].find(q) {
                    pubname = rest[1..1 + end].to_string();
                }
            }
        }
        // find StartupTask blocks
        let mut search = txt.as_str();
        while let Some(pos) = search.to_lowercase().find("<startuptask") {
            let rest = &search[pos..];
            let end = rest.find('>').unwrap_or(rest.len());
            let tag = &rest[..end];
            let get_attr = |k: &str| -> String {
                let needle = format!("{k}=\"");
                if let Some(i) = tag.find(&needle) {
                    let r = &tag[i + needle.len()..];
                    if let Some(e) = r.find('"') {
                        return r[..e].to_string();
                    }
                }
                let needle = format!("{k}='");
                if let Some(i) = tag.find(&needle) {
                    let r = &tag[i + needle.len()..];
                    if let Some(e) = r.find('\'') {
                        return r[..e].to_string();
                    }
                }
                String::new()
            };
            let tid = get_attr("TaskId");
            if !tid.is_empty() {
                let default_on = get_attr("Enabled").to_lowercase() == "true";
                let state_key = format!("Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\SystemAppData\\{pfn}\\{tid}");
                let state = get_u32_view(HKEY_CURRENT_USER, &state_key, "State", V_DEFAULT);
                let (on, locked) = match state {
                    Some(0) | Some(1) => (false, false),
                    Some(2) => (true, false),
                    Some(3) => (false, true),
                    Some(4) => (true, true),
                    _ => (default_on, false),
                };
                let mut dn = name_by_pfn.get(&pfn).cloned().unwrap_or_default();
                if dn.is_empty() {
                    dn = get_attr("DisplayName");
                }
                if dn.is_empty() || dn.starts_with("ms-resource:") || dn == pkg_name {
                    if dn.starts_with("ms-resource:") {
                        dn = resolve_resource(&pfull, &pkg_name, &dn).unwrap_or_default();
                    }
                    if dn.is_empty() || dn == pkg_name {
                        dn = pkg_name.split('.').last().unwrap_or(&pkg_name).to_string();
                    }
                }
                // icon
                let mut logo = String::new();
                // try VisualElements Square44x44Logo
                if let Some(vpos) = txt.find("VisualElements") {
                    // search around VisualElements tag
                    let _ = vpos;
                }
                // simple scan for Square44x44Logo=
                if let Some(lp) = txt.find("Square44x44Logo=\"") {
                    let r = &txt[lp + 17..];
                    if let Some(e) = r.find('"') {
                        logo = r[..e].to_string();
                    }
                }
                if logo.is_empty() {
                    if let Some(lp) = txt.find("Square44x44Logo='") {
                        let r = &txt[lp + 17..];
                        if let Some(e) = r.find('\'') {
                            logo = r[..e].to_string();
                        }
                    }
                }
                if logo.is_empty() {
                    /* Logo element */
                    let tl = txt.to_lowercase();
                    if let Some(lp) = tl.find("<logo>") {
                        let r = &txt[lp + 6..];
                        if let Some(e) = r.find('<') {
                            logo = r[..e].trim().to_string();
                        }
                    }
                }
                let icon_path = if logo.is_empty() {
                    String::new()
                } else {
                    store_logo(&loc, &logo)
                };
                let isrc = if icon_path.is_empty() {
                    String::new()
                } else {
                    format!("png:{icon_path}")
                };
                out.push(json!({
                     "id": format!("pkg|{pfn}|{tid}"), "name": dn, "pub": if pub_.is_empty(){pubname.clone()} else {pub_.clone()},
                    "on": on, "origin": "store", "path": tr::tf("App startup task ({id})", &[("id", tid.clone())]),
                    "target": loc, "locked": locked, "isrc": isrc
                }));
            }
            search = &search[pos + 1 + end.min(rest.len().saturating_sub(1))..];
            if search.is_empty() {
                break;
            }
        }
    }
    out
}

fn impacts() -> HashMap<String, String> {
    static C: OnceLock<Mutex<(f64, HashMap<String, String>)>> = OnceLock::new();
    let c = C.get_or_init(|| Mutex::new((0.0, HashMap::new())));
    if let Ok(g) = c.lock() {
        if super::util::now_s() - g.0 < 600.0 {
            return g.1.clone();
        }
    }
    let mut data: HashMap<String, String> = HashMap::new();
    let folder = Path::new(&win_dir())
        .join("System32")
        .join("wdi")
        .join("LogFiles")
        .join("StartupInfo");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&folder)
        .ok()
        .into_iter()
        .flat_map(|rd| rd.flatten())
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("xml"))
                .unwrap_or(false)
        })
        .collect();
    files.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    for f in files.iter().rev().take(3) {
        let txt = std::fs::read_to_string(f).unwrap_or_default();
        // very small extraction: find <Process ... Name="..."> blocks and CpuUsage/DiskUsage children
        let mut pos = 0usize;
        while let Some(i) = txt[pos..].find("<Process") {
            let i = i + pos;
            let end = txt[i..].find("/>").map(|e| i + e).unwrap_or(txt.len());
            let block_end = txt[i..]
                .find("</Process>")
                .map(|e| i + e + 10)
                .unwrap_or(end + 2);
            let block = &txt[i..block_end.min(txt.len())];
            let get_attr = |name: &str| -> String {
                let needle = format!("{}=\"", name);
                if let Some(p) = block.find(&needle) {
                    let r = &block[p + needle.len()..];
                    if let Some(e) = r.find('"') {
                        return r[..e].to_string();
                    }
                }
                String::new()
            };
            let name = get_attr("Name").to_lowercase();
            let grab = |tag: &str| -> f64 {
                let needle = format!("<{}>", tag);
                let needle2 = format!("\"{}\">", tag); // sometimes Name="CpuUsage">123
                if let Some(p) = block.to_lowercase().find(&needle.to_lowercase()) {
                    let r = &block[p + needle.len()..];
                    if let Some(e) = r.find('<') {
                        return r[..e].trim().parse::<f64>().unwrap_or(0.0);
                    }
                }
                // attribute-style in WDI: <Data Name="CpuUsage">123</Data>
                let pat = format!("Name=\"{}\"", tag);
                if let Some(p) = block.find(&pat) {
                    let r = &block[p..];
                    if let Some(gt) = r.find('>') {
                        let r2 = &r[gt + 1..];
                        if let Some(e) = r2.find('<') {
                            return r2[..e].trim().parse::<f64>().unwrap_or(0.0);
                        }
                    }
                }
                0.0
            };
            let cpu = grab("CpuUsage") / 1000.0;
            let disk = grab("DiskUsage");
            let lvl = if cpu > 1000.0 || disk > 3_000_000.0 {
                "high"
            } else if cpu > 300.0 || disk > 300_000.0 {
                "medium"
            } else {
                "low"
            };
            if !name.is_empty() {
                let base = Path::new(&name)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&name)
                    .to_lowercase();
                data.insert(base, lvl.into());
            }
            pos = block_end;
            if pos <= i {
                break;
            }
        }
    }
    if let Ok(mut g) = c.lock() {
        *g = (super::util::now_s(), data.clone());
    }
    data
}

static SCRIPT_HOSTS: &[&str] = &[
    "wscript.exe",
    "cscript.exe",
    "powershell.exe",
    "pwsh.exe",
    "cmd.exe",
    "mshta.exe",
    "rundll32.exe",
    "conhost.exe",
];
static REC_NAMES: &[&str] = &[
    "steam",
    "discord",
    "spotify",
    "epicgames",
    "onedrive",
    "teams",
    "skype",
    "adobe",
    "creative cloud",
    "battle.net",
    "origin",
    "ea desktop",
    "ubisoft",
    "dropbox",
    "googledrive",
    "zoom",
    "riot",
    "roblox",
];
static REVIEW_NAMES: &[&str] = &[
    "wscript.exe",
    "cscript.exe",
    "powershell.exe",
    "pwsh.exe",
    "cmd.exe",
    "mshta.exe",
    "rundll32.exe",
];

fn icon_src(target: &str, origin: &str) -> String {
    let t = target.trim().trim_matches('"');
    if t.is_empty() {
        return String::new();
    }
    let base = Path::new(t)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    if SCRIPT_HOSTS.contains(&base.as_str()) {
        return "script".into();
    }
    if origin == "store" {
        return String::new();
    }
    let t = expand_env(t);
    let low = t.to_lowercase();
    if low.ends_with(".bat")
        || low.ends_with(".cmd")
        || low.ends_with(".vbs")
        || low.ends_with(".ps1")
        || low.ends_with(".js")
    {
        return "script".into();
    }
    if low.ends_with(".exe")
        || low.ends_with(".dll")
        || low.ends_with(".ico")
        || low.ends_with(".lnk")
    {
        return format!("exe:{t}");
    }
    String::new()
}

fn indirect_display(text: &str) -> String {
    let t = text.trim();
    if !t.starts_with('@') {
        return t.to_string();
    }
    load_indirect(t).unwrap_or_else(|| t.to_string())
}

fn is_windows_part(exe: &str) -> bool {
    let exe = exe.trim();
    if exe.is_empty() {
        return false;
    }
    let base = Path::new(exe)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    if REVIEW_NAMES.contains(&base.as_str()) {
        return false;
    }
    let win = win_dir().to_lowercase();
    let ex = expand_env(exe).to_lowercase();
    !win.is_empty() && ex.starts_with(&win)
}

static SECURITY_SVC_PREFIXES: &[&str] = &[
    "avp",
    "windefend",
    "wdnissvc",
    "mpssvc",
    "ekrn",
    "bdservicehost",
    "vsserv",
    "avast",
    "avg",
    "norton",
    "mcafee",
    "mbamservice",
    "sophos",
    "vgc",
    "vgk",
    "easyanticheat",
    "beservice",
    "battleye",
    "faceit",
];
static SECURITY_WORDS: &[&str] = &[
    "antivirus",
    "anti-virus",
    "anticheat",
    "anti-cheat",
    "defender",
    "endpoint protection",
];
fn security_service_name(name: &str, disp: &str) -> bool {
    let n = name.to_lowercase();
    let d = disp.to_lowercase();
    SECURITY_SVC_PREFIXES.iter().any(|p| n.starts_with(p))
        || SECURITY_WORDS.iter().any(|w| d.contains(w))
}

pub fn startup_list(job: &mut Job) -> Result<Value, JobError> {
    job.progress(
        Some(0.1),
        Some(&tr::t("Registry and Startup folder")),
        Value::Null,
        false,
    );
    let mut base: Vec<StartupEntry> = Vec::new();
    let mut others: Vec<StartupEntry> = Vec::new();
    let mut pk: Vec<Value> = Vec::new();
    let mut imp: HashMap<String, String> = HashMap::new();
    std::thread::scope(|s| {
        let b = s.spawn(|| {
            let mut v = list_run_entries();
            v.extend(list_startup_folder_entries());
            v
        });
        let p = s.spawn(|| packaged_startup());
        let i = s.spawn(|| impacts());
        let t = s.spawn(|| list_task_entries());
        let sv = s.spawn(|| list_service_entries());
        let mut every = b.join().unwrap_or_default();
        let mut tlist = t.join().unwrap_or_default();
        let mut slist = sv.join().unwrap_or_default();
        every.append(&mut tlist);
        every.append(&mut slist);
        for e in every {
            if e.type_ == "run" || e.type_ == "folder" {
                base.push(e);
            } else if (e.type_ == "task" || e.type_ == "service") && !is_windows_part(&e.exe) {
                others.push(e);
            }
        }
        pk = p.join().unwrap_or_default();
        imp = i.join().unwrap_or_default();
    });
    job.progress(
        Some(0.85),
        Some(&tr::t("Startup impact")),
        Value::Null,
        false,
    );
    let measured = !imp.is_empty();
    // group run/folder by basename(exe) lower or name lower
    let mut groups: Vec<(String, Vec<StartupEntry>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for e in base {
        let key = {
            let b = Path::new(&e.exe)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            if b.is_empty() {
                e.name.to_lowercase()
            } else {
                b
            }
        };
        if let Some(&idx) = index.get(&key) {
            groups[idx].1.push(e);
        } else {
            index.insert(key.clone(), groups.len());
            groups.push((key, vec![e]));
        }
    }
    let mut items: Vec<Value> = Vec::new();
    for (key, es) in groups {
        let e = &es[0];
        let on = es.iter().any(|x| x.enabled);
        let exe_name = Path::new(&e.exe)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&e.name)
            .to_string();
        let level = if !on {
            "none".to_string()
        } else {
            imp.get(&exe_name.to_lowercase())
                .cloned()
                .unwrap_or(if measured {
                    "low".into()
                } else {
                    "unmeasured".into()
                })
        };
        let hklm = es
            .iter()
            .any(|x| x.id.starts_with("run|HKLM") || x.id.starts_with("folder|HKLM"));
        let children: Vec<String> = if es.len() > 1 || e.type_ == "folder" {
            es.iter().map(|x| x.command.clone()).collect()
        } else {
            Vec::new()
        };
        let isrc = icon_src(
            &e.exe,
            if e.type_ == "folder" {
                "folder"
            } else {
                "registry"
            },
        );
        let mut it = json!({
            "id": format!("grp|{key}"),
            "ids": es.iter().map(|x| x.id.clone()).collect::<Vec<_>>(),
            "onIds": es.iter().filter(|x| x.enabled).map(|x| x.id.clone()).collect::<Vec<_>>(),
            "name": exe_name,
            "pub": e.company.clone(),
            "on": on,
            "impact": level,
            "origin": if e.type_=="folder" {"folder"} else {"registry"},
            "path": if es.len()==1 { format!("{}: {}", e.where_, e.name) } else { e.where_.clone() },
            "target": e.exe.clone(),
            "hklm": hklm,
            "missing": es.iter().any(|x| x.missing),
            "children": children,
            "count": if es.len()>1 { es.len() } else { 0 },
            "isrc": isrc,
            "icon": Value::Null,
        });
        let low = exe_name.to_lowercase();
        if REVIEW_NAMES.contains(&low.as_str()) {
            it["review"] = json!(true);
            it["note"] = json!(tr::t("Runs a script when you sign in. Check what it is before touching it: it may be yours."));
        }
        if on
            && REC_NAMES.iter().any(|r| {
                format!("{} {}", exe_name.to_lowercase(), e.company.to_lowercase()).contains(r)
            })
        {
            it["rec"] = json!(true);
        }
        if low == "securityhealthsystray.exe" {
            it["note"] = json!(tr::t(
                "The Windows Security icon in the system tray. Best left on."
            ));
        }
        items.push(it);
    }
    for e in others {
        let exe_name = Path::new(&e.exe)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&e.name)
            .to_string();
        let on = e.enabled;
        let mut name = indirect_display(&e.name);
        if e.type_ == "task" {
            let rest = e.id.splitn(2, '|').nth(1).unwrap_or(&e.name);
            let parts: Vec<&str> = rest.trim_matches('\\').split('\\').collect();
            if parts.last().map(|s| s.starts_with("S-1-")).unwrap_or(false) && parts.len() > 1 {
                name = parts[parts.len() - 2].to_string();
            }
            if name.is_empty() {
                name = parts.last().copied().unwrap_or(&e.name).to_string();
            }
        }
        let mut it = json!({
            "id": e.id.clone(),
            "ids": [e.id.clone()],
            "onIds": if on { vec![e.id.clone()] } else { vec![] },
            "name": name,
            "pub": e.company.clone(),
            "on": on,
            "impact": if !on { "none".into() } else { imp.get(&exe_name.to_lowercase()).cloned().unwrap_or(if measured {"low".into()} else {"unmeasured".into()}) },
            "origin": e.type_,
            "path": format!("{}: {}", e.where_, e.id.splitn(2,'|').nth(1).unwrap_or(&e.name)),
            "target": e.exe.clone(),
            "hklm": true,
            "missing": e.missing,
            "children": [],
            "count": 0,
            "isrc": icon_src(&e.exe, "registry"),
            "icon": Value::Null,
        });
        if e.type_ == "service" {
            it["note"] = json!(tr::t("A service: it starts by itself with Windows, even when the program's own startup entry is off."));
            let svc_name = e.id.splitn(2, '|').nth(1).unwrap_or("");
            if e.locked || security_service_name(svc_name, it["name"].as_str().unwrap_or("")) {
                it["locked"] = json!(true);
                let msg = if security_service_name(svc_name, it["name"].as_str().unwrap_or("")) {
                    tr::t("Security software or an anti-cheat: turning it off from here could leave your PC unprotected or stop a game. Use the program's own settings.")
                } else {
                    tr::t("Part of Windows or a driver: it can't be changed from here.")
                };
                it["lockText"] = json!(msg);
            }
        } else {
            it["note"] = json!(tr::t(
                "A scheduled task that runs when you sign in or when Windows starts."
            ));
            let low = exe_name.to_lowercase();
            if REVIEW_NAMES.contains(&low.as_str()) {
                it["review"] = json!(true);
            }
        }
        items.push(it);
    }
    for p in pk {
        let mut it = p.clone();
        let id = super::util::sv(&it, "id");
        let on = it.get("on").and_then(|v| v.as_bool()).unwrap_or(false);
        let name = super::util::sv(&it, "name");
        it["ids"] = json!([id.clone()]);
        it["onIds"] = json!(if on { vec![id] } else { Vec::<String>::new() });
        it["impact"] = json!(if !on {
            "none".to_string()
        } else {
            imp.get(&format!("{}.exe", name.to_lowercase()))
                .cloned()
                .unwrap_or(if measured {
                    "low".into()
                } else {
                    "unmeasured".into()
                })
        });
        if on
            && REC_NAMES.iter().any(|r| {
                format!(
                    "{} {}",
                    name.to_lowercase(),
                    super::util::sv(&it, "pub").to_lowercase()
                )
                .contains(r)
            })
        {
            it["rec"] = json!(true);
        }
        items.push(it);
    }
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    Ok(json!({ "items": items, "measured": measured, "admin": admin() }))
}

pub fn startup_set(ids: &[String], enabled: bool) -> Result<Value, String> {
    let mut done: Vec<String> = Vec::new();
    if !admin()
        && ids
            .iter()
            .any(|i| i.starts_with("run|HKLM") || i.starts_with("folder|HKLM"))
    {
        return Ok(need_admin());
    }
    for id in ids {
        if id.starts_with("pkg|") {
            let parts: Vec<&str> = id.splitn(4, '|').collect();
            if parts.len() == 4 {
                let (pfn, tid) = (parts[2], parts[3]);
                let path = format!("Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\SystemAppData\\{pfn}\\{tid}");
                let _ = set_dword_view(
                    HKEY_CURRENT_USER,
                    &path,
                    "State",
                    if enabled { 2 } else { 1 },
                    V_DEFAULT,
                );
            }
        } else if id.starts_with("run|") {
            let parts: Vec<&str> = id.splitn(5, '|').collect();
            if parts.len() == 5 {
                let hive = parts[1];
                let _view: u32 = parts[2].parse().unwrap_or(V_DEFAULT);
                let name = parts[3..5].join("|");
                let hive_h = if hive == "HKLM" {
                    HKEY_LOCAL_MACHINE
                } else {
                    HKEY_CURRENT_USER
                };
                set_approved(hive_h, "Run", &name, enabled);
                // also toggle RunOnce? no, Task Manager uses StartupApproved mapping
            }
        } else if id.starts_with("folder|") {
            let parts: Vec<&str> = id.splitn(3, '|').collect();
            if parts.len() == 3 {
                let hive = parts[1];
                let full = parts[2];
                let hive_h = if hive == "HKLM" {
                    HKEY_LOCAL_MACHINE
                } else {
                    HKEY_CURRENT_USER
                };
                set_approved(hive_h, "StartupFolder", full, enabled);
            }
        } else if id.starts_with("task|") {
            let task = id.splitn(2, '|').nth(1).unwrap_or("");
            let status = Command::new("schtasks")
                .args([
                    "/Change",
                    "/TN",
                    task,
                    if enabled { "/ENABLE" } else { "/DISABLE" },
                ])
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            match status {
                Ok(o) if o.status.success() => {}
                Ok(o) => {
                    let msg = String::from_utf8_lossy(&o.stdout).to_string()
                        + &String::from_utf8_lossy(&o.stderr);
                    return Err(msg.trim().chars().take(200).collect());
                }
                Err(e) => return Err(e.to_string()),
            }
        } else if id.starts_with("service|") {
            let name = id.splitn(2, '|').nth(1).unwrap_or("");
            if CRITICAL_SVC.iter().any(|s| s.eq_ignore_ascii_case(name)) {
                return Err(tr::t("Essential Windows service"));
            }
            let start = if enabled { "auto" } else { "demand" };
            let o = Command::new("sc.exe")
                .args(["config", name, &format!("start= {start}")])
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            match o {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    let msg = String::from_utf8_lossy(&out.stdout).to_string()
                        + &String::from_utf8_lossy(&out.stderr);
                    return Err(msg.trim().chars().take(200).collect());
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        done.push(id.clone());
    }
    Ok(json!({"ok": true, "changed": done}))
}

pub fn boot_info() -> Value {
    let bios = get_u32_view(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Power",
        "FwPOSTTime",
        V64,
    )
    .map(|v| v as f64 / 1000.0);
    let mut boots: Vec<Value> = Vec::new();
    if admin() {
        let rows = ps_json_list("Get-WinEvent -FilterHashtable @{LogName='Microsoft-Windows-Diagnostics-Performance/Operational'; Id=100} -MaxEvents 7 -ErrorAction SilentlyContinue | ForEach-Object { $x=[xml]$_.ToXml(); [pscustomobject]@{ t=$_.TimeCreated.ToString('o'); ms=[int](($x.Event.EventData.Data | Where-Object Name -eq 'MainPathBootTime').'#text') } } | ConvertTo-Json -Compress", 30);
        let mut rows = rows;
        rows.reverse();
        for e in rows {
            let ms = super::util::fv(&e, "ms");
            if ms > 0.0 {
                boots.push(
                    json!({"t": super::util::sv(&e,"t"), "s": (ms/1000.0*10.0).round()/10.0 }),
                );
            }
        }
    }
    json!({"bios": bios, "boots": boots, "admin": admin()})
}

pub fn open_location(path: &str) -> bool {
    let p = expand_env(path);
    let pb = PathBuf::from(&p);
    if pb.is_file() {
        crate::win::reveal_in_explorer(&pb);
        return true;
    }
    if pb.is_dir() {
        return crate::win::open_folder(&pb);
    }
    false
}
pub fn open_startup_page() -> Value {
    let ok = Command::new("taskmgr.exe")
        .args(["/7", "/startup"])
        .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
        .spawn()
        .is_ok();
    json!(ok)
}
pub fn startup_icons(srcs: &[Value]) -> Value {
    let mut specs: Vec<Value> = Vec::new();
    let mut origs: Vec<String> = Vec::new();
    for s in srcs.iter().take(80) {
        if let Some(src) = s.as_str() {
            if src.starts_with("png:") {
                specs.push(json!(format!("file:{}", &src[4..])));
                origs.push(src.to_string());
            } else if src.starts_with("exe:") {
                specs.push(json!(format!("file:{}", &src[4..])));
                origs.push(src.to_string());
            }
        }
    }
    let icons = crate::engine::monitor::icons(&specs, 5.0);
    let mut out = serde_json::Map::new();
    if let Some(m) = icons.as_object() {
        for (i, src) in origs.iter().enumerate() {
            let spec = specs.get(i).and_then(|v| v.as_str()).unwrap_or("");
            if let Some(v) = m.get(spec) {
                out.insert(src.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

// --------------------------------------------------------------------------------------- services
fn service_start_mode(name: &str) -> Option<String> {
    let p = format!(r"SYSTEM\CurrentControlSet\Services\{name}");
    let v = get_u32_view(HKEY_LOCAL_MACHINE, &p, "Start", V64)?;
    Some(match v {
        0 | 1 | 2 => "auto".into(),
        4 => "disabled".into(),
        _ => "manual".into(),
    })
}
fn service_delayed(name: &str) -> bool {
    let p = format!(r"SYSTEM\CurrentControlSet\Services\{name}");
    get_u32_view(HKEY_LOCAL_MACHINE, &p, "DelayedAutostart", V64) == Some(1)
}
fn set_service_delayed(name: &str, on: bool) {
    let p = format!(r"SYSTEM\CurrentControlSet\Services\{name}");
    let _ = set_dword_view(
        HKEY_LOCAL_MACHINE,
        &p,
        "DelayedAutostart",
        if on { 1 } else { 0 },
        V64,
    );
}
fn service_running_map(names: &[String]) -> HashSet<String> {
    if names.is_empty() {
        return HashSet::new();
    }
    let quoted: Vec<String> = names
        .iter()
        .map(|n| format!("'{}'", n.replace("'", "''")))
        .collect();
    let script = format!("Get-Service -Name {} -ErrorAction SilentlyContinue | Where-Object {{ $_.Status -eq 'Running' }} | Select-Object -ExpandProperty Name | ConvertTo-Json -Compress", quoted.join(","));
    let mut out = HashSet::new();
    match ps_json(&script, 20) {
        Some(Value::Array(a)) => {
            for v in a {
                if let Some(s) = v.as_str() {
                    out.insert(s.to_string());
                }
            }
        }
        Some(Value::String(s)) => {
            out.insert(s);
        }
        _ => {}
    }
    out
}
fn printer_names_real() -> Vec<String> {
    let rows = ps_json_list("Get-CimInstance Win32_Printer | Select-Object -ExpandProperty Name | ConvertTo-Json -Compress", 20);
    let virt = [
        "pdf", "xps", "onenote", "fax", "anydesk", "send to", "evernote", "snagit", "cutepdf",
        "writer",
    ];
    let mut names: Vec<String> = Vec::new();
    for v in rows {
        if let Some(s) = v.as_str() {
            names.push(s.to_string());
        }
    }
    // sometimes returns a single string
    if names.is_empty() {
        if let Some(Value::String(s)) = ps_json("Get-CimInstance Win32_Printer | Select-Object -ExpandProperty Name | ConvertTo-Json -Compress", 20) {
            names.push(s);
        }
    }
    names
        .into_iter()
        .filter(|n| {
            let l = n.to_lowercase();
            !virt.iter().any(|v| l.contains(v))
        })
        .collect()
}

pub fn services_list() -> Value {
    let mut all_names: Vec<String> = Vec::new();
    for e in SERVICES {
        for s in e.svc {
            all_names.push((*s).to_string());
        }
    }
    let running = service_running_map(&all_names);
    let printers = printer_names_real();
    let mut out = Vec::new();
    for e in SERVICES {
        let present: Vec<String> = e
            .svc
            .iter()
            .filter(|s| service_start_mode(s).is_some())
            .map(|s| s.to_string())
            .collect();
        if present.is_empty() {
            continue;
        }
        let modes: Vec<String> = present
            .iter()
            .filter_map(|s| service_start_mode(s))
            .collect();
        let cur = if modes.iter().any(|m| m == "auto") {
            "auto"
        } else if modes.iter().any(|m| m == "manual") {
            "manual"
        } else {
            "disabled"
        };
        let delayed = cur == "auto" && present.iter().any(|s| service_delayed(s));
        let mut item = json!({
            "id": e.id, "bal": e.bal, "max": e.max,
            "name": tr::t(e.name), "desc": tr::t(e.desc),
            "svc": present,
            "run": present.iter().any(|s| running.contains(s)),
            "start": cur,
            "delayed": delayed,
        });
        if !e.warn.is_empty() {
            item["warn"] = json!(tr::t(e.warn));
        }
        if e.printers {
            if !printers.is_empty() {
                item["bal"] = Value::Null;
                let names = printers
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                item["warn"] = json!(tr::tf(
                    "You have printers installed ({names}): leave it as it is.",
                    &[("names", names.clone())]
                ));
            } else {
                let d = item["desc"].as_str().unwrap_or("").to_string();
                item["desc"] = json!(format!(
                    "{} {}",
                    d,
                    tr::t("Your PC has no printers installed.")
                ));
                item["warn"] = json!(tr::t("If you ever need to print, turn it back on."));
            }
        }
        out.push(item);
    }
    json!({"items": out, "admin": admin()})
}

pub fn services_apply(changes: &Value) -> Value {
    if !admin() {
        return need_admin();
    }
    let mut prev: serde_json::Map<String, Value> = serde_json::Map::new();
    let mut delayed: Vec<String> = Vec::new();
    let mut running_list: Vec<String> = Vec::new();
    let mut todo: Vec<(String, String)> = Vec::new(); // (svc, mode)
    let obj = changes.as_object().cloned().unwrap_or_default();
    for e in SERVICES {
        let Some(mode_v) = obj.get(e.id) else {
            continue;
        };
        let Some(mode) = mode_v.as_str() else {
            continue;
        };
        if !["auto", "manual", "disabled"].contains(&mode) {
            continue;
        }
        for svc in e.svc {
            let Some(cur) = service_start_mode(svc) else {
                continue;
            };
            prev.insert((*svc).to_string(), json!(cur));
            if cur == "auto" && service_delayed(svc) {
                delayed.push((*svc).to_string());
            }
            // running state
            // we can check cheaply via sc query or Get-Service; use service_running_map later; easier: check now
            let running = service_running_map(&vec![svc.to_string()]).contains(*svc);
            if running {
                running_list.push((*svc).to_string());
            }
            todo.push(((*svc).to_string(), mode.to_string()));
        }
    }
    if !obj.is_empty() && todo.is_empty() {
        return json!({"ok": false, "results": [], "backup": Value::Null, "error": tr::t("Couldn't read from Windows")});
    }
    let bid = unique_bid_in(&[opt_data(&["services"])]);
    let backup = json!({"t": super::util::now_s(), "prev": Value::Object(prev.clone()), "delayed": delayed, "running": running_list});
    let bpath = opt_data(&["services"]).join(format!("{bid}.json"));
    if let Err(e) = write_json_atomic(&bpath, &backup) {
        return json!({"ok": false, "results": [], "backup": Value::Null, "error": tr::tf("Nothing was changed: the backup of the services couldn't be saved ({error}).", &[("error", e.to_string())])});
    }
    let mut results: Vec<Value> = Vec::new();
    for (svc, mode) in &todo {
        let mut script = format!(
            "Set-Service -Name '{}' -StartupType {} -ErrorAction Stop;",
            svc.replace("'", "''"),
            match mode.as_str() {
                "auto" => "Automatic",
                "manual" => "Manual",
                _ => "Disabled",
            }
        );
        if mode == "disabled" {
            script.push_str(&format!(
                " Stop-Service -Name '{}' -Force -ErrorAction SilentlyContinue;",
                svc.replace("'", "''")
            ));
        }
        script.push_str(" 'ok'");
        let out = ps_text(&script, 40);
        let ok = out
            .lines()
            .last()
            .map(|l| l.trim().contains("ok"))
            .unwrap_or(false);
        results.push(json!({"svc": svc, "ok": ok}));
    }
    let all_ok = results
        .iter()
        .all(|r| r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false));
    json!({"ok": all_ok, "results": results, "backup": bid})
}

fn restore_service_one(svc: &str, mode: &str, delayed: bool, was_running: bool) -> bool {
    let ok = if mode == "auto" && delayed {
        Command::new("sc.exe")
            .args(["config", svc, "start=", "delayed-auto"])
            .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    } else {
        let typ = match mode {
            "auto" => "Automatic",
            "disabled" => "Disabled",
            _ => "Manual",
        };
        let script = format!(
            "Set-Service -Name '{}' -StartupType {} -ErrorAction Stop; 'ok'",
            svc.replace("'", "''"),
            typ
        );
        let out = ps_text(&script, 40);
        let ok = out
            .lines()
            .last()
            .map(|l| l.trim().contains("ok"))
            .unwrap_or(false);
        if ok && mode == "auto" {
            set_service_delayed(svc, false);
        }
        ok
    };
    if mode == "auto" || (was_running && mode != "disabled") {
        let _ = ps_text(
            &format!(
                "Start-Service -Name '{}' -ErrorAction SilentlyContinue; 'ok'",
                svc.replace("'", "''")
            ),
            40,
        );
    }
    ok
}

fn services_undo_impl(bid: &str, mut say: impl FnMut(f64, String)) -> Result<Value, String> {
    if !admin() {
        return Ok(need_admin());
    }
    let p = opt_data(&["services"]).join(format!(
        "{}.json",
        Path::new(bid)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(bid)
    ));
    let data = read_json_file(&p).ok_or_else(|| tr::t("That backup is gone."))?;
    let prev = data
        .get("prev")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let delayed: HashSet<String> = data
        .get("delayed")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let running: HashSet<String> = data
        .get("running")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let items: Vec<(String, String)> = prev
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("manual").to_string()))
        .collect();
    let mut bad: Vec<String> = Vec::new();
    let total = items.len().max(1);
    for (n, (svc, mode)) in items.iter().enumerate() {
        say(
            n as f64 / total as f64,
            tr::tf(
                "Restoring {name} ({n} of {total})",
                &[
                    ("name", svc.clone()),
                    ("n", (n + 1).to_string()),
                    ("total", total.to_string()),
                ],
            ),
        );
        if !restore_service_one(svc, mode, delayed.contains(svc), running.contains(svc)) {
            bad.push(svc.clone());
        }
    }
    Ok(json!({"ok": bad.is_empty(), "restored": total as i64 - bad.len() as i64, "failed": bad}))
}
pub fn services_undo(bid: &str) -> Result<Value, String> {
    services_undo_impl(bid, |_, _| {})
}
pub fn services_undo_job(job: &mut Job, bid: &str) -> Result<Value, JobError> {
    let r = services_undo_impl(bid, |p, t| {
        job.progress(Some(p), Some(&t), Value::Null, true)
    })
    .map_err(JobError::Failed)?;
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    Ok(r)
}

// --------------------------------------------------------------------------------------- registry repair
#[derive(Clone, Debug)]
struct RegRef {
    hive: String,
    path: String,
    view: u32,
    value: Option<String>,
}
impl RegRef {
    fn to_str(&self) -> String {
        let has = self.value.is_some();
        let val = self.value.clone().unwrap_or_default();
        format!(
            "{}|{}|{}|{}|{}",
            self.hive,
            self.path,
            self.view,
            val,
            if has { 1 } else { 0 }
        )
    }
    fn from_str(s: &str) -> Option<Self> {
        let parts: Vec<&str> = s.split('|').collect();
        if parts.len() < 5 {
            return None;
        }
        let flag = parts.last()?.trim();
        if flag != "0" && flag != "1" {
            return None;
        }
        // find view token index (2..len-1)
        let mut view_idx: Option<usize> = None;
        for i in 2..(parts.len() - 1) {
            if parts[i] == "0" || parts[i] == "256" || parts[i] == "512" {
                view_idx = Some(i);
                break;
            }
        }
        let vi = view_idx?;
        let hive = parts[0].to_string();
        let path = parts[1..vi].join("|");
        let view: u32 = parts[vi].parse().ok()?;
        let value_raw = parts[vi + 1..parts.len() - 1].join("|");
        if flag == "0" {
            if !value_raw.is_empty() {
                return None;
            }
            Some(RegRef {
                hive,
                path,
                view,
                value: None,
            })
        } else {
            Some(RegRef {
                hive,
                path,
                view,
                value: Some(value_raw),
            })
        }
    }
    fn display(&self) -> String {
        let mut base = format!("{}\\{}", self.hive, self.path);
        if self.view == V32
            && self.hive.eq_ignore_ascii_case("HKLM")
            && self.path.to_lowercase().starts_with("software\\")
        {
            base = format!("HKLM\\SOFTWARE\\WOW6432Node\\{}", &self.path[9..]);
        }
        if let Some(v) = &self.value {
            format!("{}  ?  {}", base, v)
        } else {
            base
        }
    }
}
fn reg_user_needs_admin(hive: &str, path: &str) -> bool {
    hive.eq_ignore_ascii_case("HKLM")
        || (hive.eq_ignore_ascii_case("HKCU")
            && path.to_lowercase().starts_with("software\\policies"))
}

fn key_owner_sid(root: winreg::HKEY, path: &str, view: u32) -> Option<String> {
    unsafe {
        use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
        use windows_sys::Win32::Security::Authorization::{
            ConvertSidToStringSidW, GetSecurityInfo, SE_REGISTRY_KEY,
        };
        use windows_sys::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
        use windows_sys::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, KEY_READ};
        let mut h = winreg::HKEY::default();
        let wpath = crate::win::wide(std::ffi::OsStr::new(path));
        let status = RegOpenKeyExW(root, wpath.as_ptr(), 0, (KEY_READ | view) as u32, &mut h);
        if status != 0 {
            return None;
        }
        let mut owner = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let rc = GetSecurityInfo(
            h as _,
            SE_REGISTRY_KEY,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd,
        );
        let _ = RegCloseKey(h);
        if rc != 0 {
            return None;
        }
        let mut s: windows_sys::core::PWSTR = std::ptr::null_mut();
        if ConvertSidToStringSidW(owner, &mut s) == 0 {
            if !sd.is_null() {
                LocalFree(sd as HLOCAL);
            }
            return None;
        }
        let mut len = 0usize;
        while *s.add(len) != 0 {
            len += 1;
        }
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, len));
        LocalFree(s as HLOCAL);
        if !sd.is_null() {
            LocalFree(sd as HLOCAL);
        }
        Some(out)
    }
}

fn windows_protected(r: &RegRef) -> bool {
    let root = view_root(&r.hive);
    const TI_SID: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
    if let Some(owner) = key_owner_sid(root, &r.path, r.view) {
        if owner.eq_ignore_ascii_case(TI_SID) {
            return true;
        }
    } else {
        // unreadable owner => treat as protected conservatively
        // but if key doesn't exist, not protected
        let exists = open_view(root, &r.path, r.view, KEY_READ).is_ok();
        if exists {
            return true;
        }
        return false;
    }
    // try opening with needed rights
    let access = if r.value.is_some() {
        KEY_SET_VALUE
    } else {
        winreg::enums::KEY_ALL_ACCESS
    };
    match open_view(root, &r.path, r.view, access) {
        Ok(_) => false,
        Err(e) => e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(5),
    }
}

fn looks_like_path(s: &str) -> bool {
    let t = s.trim().trim_matches('"');
    is_abs_drive(t)
        || t.starts_with("\\\\")
        || t.to_lowercase().contains("\\system32\\")
        || t.to_lowercase().contains("\\program files")
}
fn path_missing(s: &str) -> bool {
    let t = expand_env(s.trim().trim_matches('"'));
    if t.is_empty() {
        return false;
    }
    let exe = image_path(&t);
    if exe.is_empty() {
        return false;
    }
    if !is_abs_drive(&exe) {
        return false;
    }
    !Path::new(&exe).exists()
}
fn command_target_exists(cmd: &str) -> bool {
    !path_missing(cmd)
}

fn still_broken(r: &RegRef) -> bool {
    let root = view_root(&r.hive);
    let path_l = r.path.to_lowercase();
    if let Some(name) = &r.value {
        if let Some(raw) = get_raw_view(root, &r.path, name, r.view) {
            let val = raw_to_string(&raw);
            if path_l.contains("uninstall") {
                return path_missing(&val);
            }
            if path_l.contains("app paths") || path_l.ends_with("app paths") {
                return path_missing(&val);
            }
            if path_l.contains("shared dlls") || path_l.contains("shareddlls") {
                return path_missing(&val);
            }
            // Run / startup command values
            if path_l.contains("\\run") || path_l.contains("startupapproved") {
                return path_missing(&val);
            }
            // generic: only if value looks like a path/cmd and is missing
            if looks_like_path(&val) {
                return path_missing(&val);
            }
            return false;
        } else {
            return false; // value gone already
        }
    } else {
        // key entry: broken if target referenced by known key types is missing / orphan
        // Uninstall key: check DisplayIcon/UninstallString/QuietUninstallString
        if path_l.contains("uninstall") {
            let un = get_str_view(root, &r.path, "UninstallString", r.view)
                .or_else(|| get_str_view(root, &r.path, "QuietUninstallString", r.view));
            let di = get_str_view(root, &r.path, "DisplayIcon", r.view);
            let any = un.clone().or(di.clone());
            if let Some(s) = any {
                return path_missing(&s);
            }
            return false;
        }
        if path_l.contains("app paths") {
            let def = get_str_view(root, &r.path, "", r.view);
            if let Some(s) = def {
                return path_missing(&s);
            }
            return false;
        }
        // default: key exists means not "missing target" unless we can prove; keep safe
        return false;
    }
}

pub fn registry_scan(job: &mut Job) -> Result<Value, JobError> {
    job.progress(
        Some(0.02),
        Some(&tr::t("Scanning the registry")),
        Value::Null,
        false,
    );
    let mut groups: Vec<Value> = Vec::new();
    let mut push_group = |name: &str, items: Vec<Value>| {
        if !items.is_empty() {
            groups.push(json!({"g": tr::t(name), "items": items}));
        }
    };

    // Broken uninstallers
    job.progress(Some(0.05), Some(&tr::t("Uninstallers")), Value::Null, false);
    let mut uninstall_items: Vec<Value> = Vec::new();
    for (hive_h, hive, view) in [
        (HKEY_LOCAL_MACHINE, "HKLM", V64),
        (HKEY_LOCAL_MACHINE, "HKLM", V32),
        (HKEY_CURRENT_USER, "HKCU", V_DEFAULT),
    ] {
        let base = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
        for sub in subkeys_view(hive_h, base, view) {
            let p = format!("{base}\\{sub}");
            let disp = get_str_view(hive_h, &p, "DisplayName", view).unwrap_or_default();
            let un = get_str_view(hive_h, &p, "UninstallString", view)
                .or_else(|| get_str_view(hive_h, &p, "QuietUninstallString", view))
                .unwrap_or_default();
            let di = get_str_view(hive_h, &p, "DisplayIcon", view).unwrap_or_default();
            let target = if !un.is_empty() {
                un.clone()
            } else {
                di.clone()
            };
            if target.is_empty() {
                continue;
            }
            let exe = image_path(&target);
            if exe.is_empty() || !is_abs_drive(&expand_env(&exe)) {
                continue;
            }
            if Path::new(&expand_env(&exe)).exists() {
                continue;
            }
            let name = if disp.is_empty() { sub.clone() } else { disp };
            let r = RegRef {
                hive: hive.into(),
                path: p.clone(),
                view,
                value: None,
            };
            if windows_protected(&r) {
                continue;
            }
            uninstall_items.push(json!({"id": r.to_str(), "k": r.display(), "why": tr::tf("\"{name}\": the uninstaller {path} no longer exists.", &[("name",name.clone()), ("path",short_path(&exe,64))]) }));
        }
    }
    push_group("Broken uninstallers", uninstall_items);

    // Broken app paths
    job.progress(Some(0.25), Some(&tr::t("App paths")), Value::Null, false);
    let mut app_items: Vec<Value> = Vec::new();
    for view in [V64, V32] {
        let base = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
        for sub in subkeys_view(HKEY_LOCAL_MACHINE, base, view) {
            let p = format!("{base}\\{sub}");
            let def = get_str_view(HKEY_LOCAL_MACHINE, &p, "", view).unwrap_or_default();
            if def.is_empty() {
                continue;
            }
            let exe = image_path(&def);
            if exe.is_empty() || !is_abs_drive(&expand_env(&exe)) {
                continue;
            }
            if Path::new(&expand_env(&exe)).exists() {
                continue;
            }
            let r = RegRef {
                hive: "HKLM".into(),
                path: p.clone(),
                view,
                value: Some(String::new()),
            }; // default value
            if windows_protected(&RegRef {
                value: None,
                ..r.clone()
            }) {
                continue;
            }
            app_items.push(json!({"id": r.to_str(), "k": r.display(), "why": tr::tf("\"{name}\": the file {path} no longer exists.", &[("name",sub.clone()), ("path",short_path(&exe,64))]) }));
        }
    }
    push_group("Broken app paths", app_items);

    // Startup entries pointing nowhere
    job.progress(Some(0.45), Some(&tr::t("Startup")), Value::Null, false);
    let mut run_items: Vec<Value> = Vec::new();
    for (hive_h, hive, view) in [
        (HKEY_CURRENT_USER, "HKCU", V_DEFAULT),
        (HKEY_LOCAL_MACHINE, "HKLM", V64),
        (HKEY_LOCAL_MACHINE, "HKLM", V32),
    ] {
        let base = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
        for (name, raw) in values_view(hive_h, base, view) {
            let cmd = raw_to_string(&raw);
            let exe = image_path(&cmd);
            if exe.is_empty() || !is_abs_drive(&expand_env(&exe)) {
                continue;
            }
            if Path::new(&expand_env(&exe)).exists() {
                continue;
            }
            let r = RegRef {
                hive: hive.into(),
                path: base.into(),
                view,
                value: Some(name.clone()),
            };
            if windows_protected(&r) {
                continue;
            }
            run_items.push(json!({"id": r.to_str(), "k": r.display(), "why": tr::tf("\"{name}\": the file {path} no longer exists.", &[("name",name.clone()), ("path",short_path(&exe,64))]) }));
        }
    }
    push_group("Startup entries pointing nowhere", run_items);

    // Missing shared files
    job.progress(Some(0.60), Some(&tr::t("Shared files")), Value::Null, false);
    let mut shared: Vec<Value> = Vec::new();
    let base = r"SOFTWARE\Microsoft\Windows\CurrentVersion\SharedDLLs";
    for (name, _raw) in values_view(HKEY_LOCAL_MACHINE, base, V64) {
        let exe = expand_env(&name);
        if is_abs_drive(&exe) && !Path::new(&exe).exists() {
            let r = RegRef {
                hive: "HKLM".into(),
                path: base.into(),
                view: V64,
                value: Some(name.clone()),
            };
            if windows_protected(&r) {
                continue;
            }
            shared.push(json!({"id": r.to_str(), "k": r.display(), "why": tr::tf("The shared file {path} no longer exists.", &[("path", short_path(&exe,64))]) }));
        }
    }
    push_group("Missing shared files", shared);

    // Orphaned file types (HKCU\Software\Classes\.<ext> pointing to missing handler/progid command) - simplified safe check
    job.progress(Some(0.75), Some(&tr::t("File types")), Value::Null, false);
    let mut ftypes: Vec<Value> = Vec::new();
    let classes = r"Software\Classes";
    for sub in subkeys_view(HKEY_CURRENT_USER, classes, V_DEFAULT) {
        if !sub.starts_with('.') {
            continue;
        }
        let p = format!("{classes}\\{sub}\\shell\\open\\command");
        if let Some(cmd) = get_str_view(HKEY_CURRENT_USER, &p, "", V_DEFAULT) {
            let exe = image_path(&cmd);
            if !exe.is_empty()
                && is_abs_drive(&expand_env(&exe))
                && !Path::new(&expand_env(&exe)).exists()
            {
                let r = RegRef {
                    hive: "HKCU".into(),
                    path: format!("{classes}\\{sub}"),
                    view: V_DEFAULT,
                    value: None,
                };
                if windows_protected(&r) {
                    continue;
                }
                ftypes.push(json!({"id": r.to_str(), "k": r.display(), "why": tr::tf("The file type {name} points to a program that no longer exists.", &[("name", sub.clone())]) }));
            }
        }
    }
    push_group("Orphaned file types", ftypes);

    // Broken context menu entries (simplified: HKCR/HKCU Classes *\shellex\ContextMenuHandlers with missing InprocServer32)
    job.progress(Some(0.88), Some(&tr::t("Context menu")), Value::Null, false);
    let mut ctx: Vec<Value> = Vec::new();
    for (hive_h, hive, view) in [(HKEY_CURRENT_USER, "HKCU", V_DEFAULT)] {
        let base = r"Software\Classes\*\shellex\ContextMenuHandlers";
        for sub in subkeys_view(hive_h, base, view) {
            let p = format!("{base}\\{sub}");
            let clsid = get_str_view(hive_h, &p, "", view).unwrap_or_default();
            if !clsid.starts_with('{') {
                continue;
            }
            // lookup CLSID
            let mut dll: Option<String> = None;
            for (rh, base2, rv) in [
                (HKEY_LOCAL_MACHINE, r"SOFTWARE\Classes", V64),
                (HKEY_CURRENT_USER, r"Software\Classes", V_DEFAULT),
                (HKEY_LOCAL_MACHINE, r"SOFTWARE\Classes", V32),
            ] {
                let cp = format!("{base2}\\CLSID\\{clsid}\\InprocServer32");
                if let Some(v) = get_str_view(rh, &cp, "", rv) {
                    dll = Some(v);
                    break;
                }
            }
            if let Some(d) = dll {
                let exe = image_path(&d);
                if !exe.is_empty()
                    && is_abs_drive(&expand_env(&exe))
                    && !Path::new(&expand_env(&exe)).exists()
                {
                    let r = RegRef {
                        hive: hive.into(),
                        path: p.clone(),
                        view,
                        value: None,
                    };
                    if windows_protected(&r) {
                        continue;
                    }
                    ctx.push(json!({"id": r.to_str(), "k": r.display(), "why": tr::tf("The context-menu entry {name} points to a file that no longer exists.", &[("name", sub.clone())]) }));
                }
            }
        }
    }
    push_group("Broken context menu entries", ctx);

    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    Ok(Value::Array(groups))
}

fn reg_export_key(hive: &str, path: &str, view: u32, file: &Path) -> bool {
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let full = format!("{}\\{}", hive, path);
    let mut args = vec![
        "export".to_string(),
        full,
        file.to_string_lossy().to_string(),
        "/y".to_string(),
    ];
    if view == V32 {
        args.push("/reg:32".into());
    } else if view == V64 {
        args.push("/reg:64".into());
    }
    Command::new("reg.exe")
        .args(&args)
        .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}
fn reg_import_key(file: &Path, view: u32) -> bool {
    let mut args = vec!["import".to_string(), file.to_string_lossy().to_string()];
    if view == V32 {
        args.push("/reg:32".into());
    } else if view == V64 {
        args.push("/reg:64".into());
    }
    Command::new("reg.exe")
        .args(&args)
        .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn registry_backups_exist() -> bool {
    let d = opt_data(&["registry"]);
    std::fs::read_dir(&d)
        .ok()
        .map(|rd| {
            rd.flatten().any(|e| {
                e.path().is_dir() || e.path().extension().and_then(|s| s.to_str()) == Some("json")
            })
        })
        .unwrap_or(false)
}

pub fn registry_fix(job: &mut Job, ids: &[String]) -> Result<Value, JobError> {
    let mut refs: Vec<(String, RegRef)> = Vec::new();
    for id in ids {
        match RegRef::from_str(id) {
            Some(r) => refs.push((id.clone(), r)),
            None => {
                return Ok(
                    json!({"fixed":0,"failed":[{"k":id,"err":"Bad entry"}],"backup":Value::Null}),
                )
            }
        }
    }
    if !admin()
        && refs
            .iter()
            .any(|(_, r)| reg_user_needs_admin(&r.hive, &r.path))
    {
        return Ok(need_admin());
    }
    let bid = unique_bid_in(&[opt_data(&["registry"])]);
    let folder = opt_data(&["registry"]).join(&bid);
    if let Err(e) = std::fs::create_dir_all(&folder) {
        return Ok(
            json!({"fixed":0,"failed":[{"k":"backup","err":e.to_string()}],"backup":Value::Null}),
        );
    }
    let mut manifest: Vec<Value> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let mut fixed = 0i64;
    let total = refs.len().max(1);
    for (n, (_id, r)) in refs.iter().enumerate() {
        job.progress(
            Some(n as f64 / total as f64),
            Some(&r.display()),
            Value::Null,
            false,
        );
        if windows_protected(r) {
            failed.push(json!({"k": r.display(), "err": tr::t("Windows protects this entry; it was left as is.")}));
            continue;
        }
        if !still_broken(r) {
            failed.push(
                json!({"k": r.display(), "err": tr::t("It works again, so it was left as it is.")}),
            );
            continue;
        }
        let root = view_root(&r.hive);
        if let Some(name) = &r.value {
            // backup value
            let raw = match get_raw_view(root, &r.path, name, r.view) {
                Some(v) => v,
                None => continue,
            };
            let entry = json!({"kind":"value","hive":r.hive,"path":r.path,"view":r.view,"name":name, "type": (unsafe { std::mem::transmute::<winreg::enums::RegType, u8>(raw.vtype) } as u32),"data": raw.bytes, "k": r.display()});
            manifest.push(entry.clone());
            if let Err(e) = write_json_atomic(
                &folder.join("manifest.json"),
                &Value::Array(manifest.clone()),
            ) {
                manifest.pop();
                failed.push(json!({"k":r.display(),"err": tr::tf("not changed, its backup couldn't be saved ({error})", &[("error", e.to_string())])}));
                break;
            }
            if !delete_value_view(root, &r.path, name, r.view) {
                // revert manifest entry
                manifest.pop();
                let _ = write_json_atomic(
                    &folder.join("manifest.json"),
                    &Value::Array(manifest.clone()),
                );
                failed.push(json!({"k":r.display(),"err": tr::t("Windows protects this entry; it was left as is.")}));
                continue;
            }
            fixed += 1;
        } else {
            // key backup
            let fname = format!("{:03}.reg", manifest.len());
            let file = folder.join(&fname);
            if !reg_export_key(&r.hive, &r.path, r.view, &file) {
                failed.push(
                    json!({"k":r.display(),"err": tr::t("Could not export the key for backup.")}),
                );
                continue;
            }
            let entry = json!({"kind":"key","hive":r.hive,"path":r.path,"view":r.view,"file":fname,"k":r.display()});
            manifest.push(entry.clone());
            if let Err(e) = write_json_atomic(
                &folder.join("manifest.json"),
                &Value::Array(manifest.clone()),
            ) {
                manifest.pop();
                let _ = std::fs::remove_file(&file);
                failed.push(json!({"k":r.display(),"err": tr::tf("not changed, its backup couldn't be saved ({error})", &[("error", e.to_string())])}));
                break;
            }
            match delete_tree_view(root, &r.path, r.view) {
                Ok(()) => {
                    fixed += 1;
                }
                Err(e) => {
                    manifest.pop();
                    let _ = write_json_atomic(
                        &folder.join("manifest.json"),
                        &Value::Array(manifest.clone()),
                    );
                    // try to restore
                    let _ = reg_import_key(&file, r.view);
                    let msg = if e.kind() == io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(5)
                    {
                        tr::t("Windows protects this entry; it was left as is.")
                    } else {
                        e.to_string()
                    };
                    failed.push(json!({"k":r.display(),"err": msg}));
                }
            }
        }
    }
    if manifest.is_empty() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    let backup = if manifest.is_empty() {
        Value::Null
    } else {
        json!(bid)
    };
    let folder_s = folder.to_string_lossy().to_string();
    Ok(
        json!({"fixed": fixed, "failed": failed, "backup": backup, "folder": if manifest.is_empty(){Value::Null}else{json!(folder_s.clone())}, "folders": if manifest.is_empty(){Vec::<String>::new()} else {vec![folder_s]} }),
    )
}

fn registry_undo_impl(bid: &str, mut say: impl FnMut(f64, String)) -> Result<Value, String> {
    let name = Path::new(bid)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(bid);
    let folder = opt_data(&["registry"]).join(name);
    let manifest = read_json_file(&folder.join("manifest.json"))
        .ok_or_else(|| tr::t("That backup is gone."))?;
    let arr = manifest.as_array().cloned().unwrap_or_default();
    if arr
        .iter()
        .any(|e| e.get("hive").and_then(|v| v.as_str()).unwrap_or("") == "HKLM")
        && !admin()
    {
        return Ok(need_admin());
    }
    let total = arr.len().max(1);
    let mut ok_count = 0usize;
    for (n, e) in arr.iter().enumerate() {
        say(
            n as f64 / total as f64,
            tr::tf(
                "Restoring registry entries ({n} of {total})",
                &[("n", (n + 1).to_string()), ("total", total.to_string())],
            ),
        );
        let kind = e.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let hive = e.get("hive").and_then(|v| v.as_str()).unwrap_or("HKCU");
        let path = e.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let view = e
            .get("view")
            .and_then(|v| v.as_u64())
            .unwrap_or(V_DEFAULT as u64) as u32;
        let root = view_root(hive);
        let done = if kind == "value" {
            let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let vtype_u = e.get("type").and_then(|v| v.as_u64()).unwrap_or(1u64) as u32;
            let vtype: winreg::enums::RegType = unsafe { std::mem::transmute(vtype_u as u8) };
            let bytes: Vec<u8> = e
                .get("data")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_u64().map(|n| n as u8))
                        .collect()
                })
                .unwrap_or_default();
            set_raw_view(root, path, name, vtype, &bytes, view)
        } else if kind == "key" {
            let file = e.get("file").and_then(|v| v.as_str()).unwrap_or("");
            reg_import_key(&folder.join(file), view)
        } else {
            false
        };
        if done {
            ok_count += 1;
        }
    }
    Ok(
        json!({"ok": ok_count == arr.len(), "restored": ok_count, "folder": folder.to_string_lossy().to_string()}),
    )
}
pub fn registry_undo(bid: &str) -> Result<Value, String> {
    registry_undo_impl(bid, |_, _| {})
}
pub fn registry_undo_job(job: &mut Job, bid: &str) -> Result<Value, JobError> {
    let r = registry_undo_impl(bid, |p, t| {
        job.progress(Some(p), Some(&t), Value::Null, true)
    })
    .map_err(JobError::Failed)?;
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    Ok(r)
}

// --------------------------------------------------------------------------------------- repair
fn parse_pct(text: &str) -> Option<f64> {
    let mut last: Option<f64> = None;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_digit() || chars[i] == '.' || chars[i] == ',')
            {
                i += 1;
            }
            let num: String = chars[start..i].iter().collect();
            // skip spaces
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && chars[j] == '%' {
                let n = num.replace(',', ".");
                if let Ok(v) = n.parse::<f64>() {
                    if v >= 0.0 && v <= 100.0 {
                        last = Some(v / 100.0);
                    }
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    last
}
fn is_bar(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || !t.contains('%') {
        return false;
    }
    t.chars().all(|c| {
        matches!(
            c,
            '[' | ']' | '=' | '-' | ' ' | '\t' | '\r' | '\n' | '.' | ',' | '%'
        ) || c.is_ascii_digit()
    })
}

fn oem_cp() -> u32 {
    unsafe { windows_sys::Win32::Globalization::GetOEMCP() }
}
fn ansi_cp() -> u32 {
    unsafe { windows_sys::Win32::Globalization::GetACP() }
}
fn decode_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let u: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u);
    }
    // try UTF-8 first
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    // try OEM/ANSI via MultiByteToWideChar
    for cp in [oem_cp(), ansi_cp(), 65001u32] {
        unsafe {
            use windows_sys::Win32::Globalization::MultiByteToWideChar;
            let len = MultiByteToWideChar(
                cp,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                std::ptr::null_mut(),
                0,
            );
            if len > 0 {
                let mut w = vec![0u16; len as usize];
                let len2 = MultiByteToWideChar(
                    cp,
                    0,
                    bytes.as_ptr(),
                    bytes.len() as i32,
                    w.as_mut_ptr(),
                    len,
                );
                if len2 > 0 {
                    w.truncate(len2 as usize);
                    return String::from_utf16_lossy(&w);
                }
            }
        }
    }
    String::from_utf8_lossy(bytes).to_string()
}

fn stream_cmd(
    job: &mut Job,
    prog: &str,
    args: &[&str],
    range: (f64, f64),
    tool: &str,
) -> Result<i32, JobError> {
    use std::io::Read;
    let mut cmd = Command::new(prog);
    cmd.args(args);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.creation_flags(crate::engine::util::CREATE_NO_WINDOW);
    let mut child = cmd.spawn().map_err(|e| JobError::Failed(e.to_string()))?;
    job.log(&format!("> {} {}", prog, args.join(" ")));
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let tx2 = tx.clone();
    let spawn_reader2 = |mut pipe: Box<dyn Read + Send>, tx: std::sync::mpsc::Sender<Vec<u8>>| {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let _ = tx.send(buf[..n].to_vec());
                    }
                    Err(_) => break,
                }
            }
        });
    };
    if let Some(p) = out_pipe {
        spawn_reader2(Box::new(p), tx);
    } else {
        drop(tx);
    }
    if let Some(p) = err_pipe {
        spawn_reader2(Box::new(p), tx2);
    }
    let start = Instant::now();
    let mut pending = String::new();
    let mut last_emit = Instant::now();
    let mut last_pct: f64 = range.0;
    let mut saw_pct = false;
    let mut last_line = String::new();
    loop {
        if job.cancelled() {
            let _ = child.kill();
            return Err(JobError::Cancelled);
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(chunk) => {
                let text = decode_bytes(&chunk)
                    .replace("\r\n", "\n")
                    .replace('\r', "\n");
                pending.push_str(&text);
                while let Some(pos) = pending.find('\n') {
                    let line = pending[..pos].trim_end().to_string();
                    pending = pending[pos + 1..].to_string();
                    if line.trim().is_empty() {
                        continue;
                    }
                    if is_bar(&line) {
                        if let Some(pct) = parse_pct(&line) {
                            last_pct = range.0 + (range.1 - range.0) * pct;
                            saw_pct = true;
                            job.progress(Some(last_pct), Some(&format!("{tool}...")), json!({"live":line,"hasPct":true,"el":start.elapsed().as_secs(),"quiet":false}), false);
                        }
                        continue;
                    }
                    if line == last_line {
                        continue;
                    }
                    last_line = line.clone();
                    job.log(&line);
                    if let Some(pct) = parse_pct(&line) {
                        last_pct = range.0 + (range.1 - range.0) * pct;
                        saw_pct = true;
                    }
                    job.progress(Some(last_pct), Some(&line), json!({"live":line,"hasPct":saw_pct,"el":start.elapsed().as_secs(),"quiet":false}), false);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if last_emit.elapsed() >= Duration::from_secs(1) {
                    last_emit = Instant::now();
                    job.progress(Some(last_pct), None, json!({"el":start.elapsed().as_secs(),"quiet":!saw_pct && start.elapsed().as_secs()>8, "hasPct":saw_pct}), false);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if let Some(st) = child
            .try_wait()
            .map_err(|e| JobError::Failed(e.to_string()))?
        {
            // drain remaining
            while let Ok(chunk) = rx.try_recv() {
                let text = decode_bytes(&chunk)
                    .replace("\r\n", "\n")
                    .replace("\r", "\n");
                pending.push_str(&text);
            }
            for line in pending.lines() {
                let l = line.trim_end();
                if !l.trim().is_empty() && !is_bar(l) {
                    job.log(l);
                }
            }
            return Ok(st.code().unwrap_or(0));
        }
    }
    let st = child.wait().map_err(|e| JobError::Failed(e.to_string()))?;
    Ok(st.code().unwrap_or(0))
}

fn restart_explorer() {
    let _ = Command::new("taskkill.exe")
        .args(["/f", "/im", "explorer.exe"])
        .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
        .output();
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(500));
        let names = process_names();
        if names.contains("explorer.exe") {
            return;
        }
    }
    let _ = Command::new("cmd.exe")
        .args(["/c", "start", "", "explorer.exe"])
        .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
        .spawn();
}

pub fn repair(job: &mut Job, rid: &str, unattended: bool) -> Result<Value, JobError> {
    if unattended && ["sfc", "dism", "chkdsk", "wu", "net"].contains(&rid) && !admin() {
        return Ok(need_admin());
    }
    if rid == "net" && unattended {
        return Err(JobError::Failed(tr::t("The network reset erases static IP and DNS settings, so it only runs when you start it yourself from Super Optimizer.")));
    }
    if ["sfc", "dism", "chkdsk", "wu", "net"].contains(&rid) && !admin() {
        return Ok(need_admin());
    }
    let mut extra = serde_json::Map::new();
    let code = match rid {
        "sfc" => stream_cmd(job, "sfc.exe", &["/scannow"], (0.0, 0.99), "sfc")?,
        "dism" => stream_cmd(
            job,
            "DISM.exe",
            &["/Online", "/Cleanup-Image", "/RestoreHealth"],
            (0.0, 0.99),
            "DISM",
        )?,
        "chkdsk" => {
            let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
            // chkdsk wants drive as arg
            let drive = format!("{}\\", sys.trim_end_matches('\\'));
            stream_cmd(job, "chkdsk.exe", &[&drive, "/scan"], (0.0, 0.99), "chkdsk")?
        }
        "wu" => {
            job.progress(
                Some(0.02),
                Some(&tr::t("Stopping Windows Update services...")),
                Value::Null,
                false,
            );
            let _ = Command::new("net")
                .args(["stop", "wuauserv"])
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            let _ = Command::new("net")
                .args(["stop", "bits"])
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            let _ = Command::new("net")
                .args(["stop", "cryptSvc"])
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            let _ = Command::new("net")
                .args(["stop", "msiserver"])
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            let stamp = chrono::Local::now().format("%Y%m%d%H%M%S").to_string();
            let sd = Path::new(&win_dir()).join("SoftwareDistribution");
            let cat = Path::new(&win_dir()).join("System32").join("catroot2");
            for (p, label) in [(&sd, "SoftwareDistribution"), (&cat, "catroot2")] {
                if p.exists() {
                    let dst = p.with_extension(format!("old-{stamp}"));
                    let _ = std::fs::rename(p, &dst);
                    job.log(&format!(
                        "Renamed {label} to {}",
                        dst.file_name().unwrap_or_default().to_string_lossy()
                    ));
                }
            }
            let _ = Command::new("net")
                .args(["start", "wuauserv"])
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            let _ = Command::new("net")
                .args(["start", "bits"])
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            let _ = Command::new("net")
                .args(["start", "cryptSvc"])
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
            extra.insert(
                "msg".into(),
                json!(tr::t("Windows Update is ready to search again.")),
            );
            0
        }
        "net" => {
            let bid = unique_bid_in(&[opt_data(&["network"])]);
            let folder = opt_data(&["network"]).join(&bid);
            if let Err(e) = std::fs::create_dir_all(&folder) {
                return Ok(json!({"code":1,"error": e.to_string()}));
            }
            let dump = ps_text("netsh interface ip dump", 30);
            let conf = ps_text("netsh interface ip show config", 30);
            let adp = ps_text(
                "Get-NetIPConfiguration -All | ConvertTo-Json -Depth 5 -Compress",
                30,
            );
            let _ = std::fs::write(folder.join("restore.netsh"), &dump);
            let _ = std::fs::write(folder.join("adapters.txt"), &conf);
            let _ = std::fs::write(folder.join("adapters.json"), &adp);
            job.progress(
                Some(0.2),
                Some(&tr::t("Flushing DNS...")),
                Value::Null,
                false,
            );
            let _ = stream_cmd(job, "ipconfig.exe", &["/flushdns"], (0.2, 0.4), "ipconfig");
            job.progress(
                Some(0.5),
                Some(&tr::t("Resetting Winsock...")),
                Value::Null,
                false,
            );
            let _ = stream_cmd(job, "netsh.exe", &["winsock", "reset"], (0.5, 0.7), "netsh");
            job.progress(
                Some(0.75),
                Some(&tr::t("Resetting IP...")),
                Value::Null,
                false,
            );
            let _ = stream_cmd(
                job,
                "netsh.exe",
                &["int", "ip", "reset"],
                (0.75, 0.95),
                "netsh",
            );
            extra.insert("backup".into(), json!(folder.to_string_lossy().to_string()));
            extra.insert(
                "msg".into(),
                json!(tr::t("Network stack reset. Restart Windows to finish.")),
            );
            0
        }
        "icons" => {
            let _ = Command::new("taskkill.exe")
                .args(["/f", "/im", "explorer.exe"])
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            std::thread::sleep(Duration::from_millis(600));
            let local = local_dir();
            let mut n = 0i64;
            let explorer = Path::new(&local).join("Microsoft/Windows/Explorer");
            if let Ok(rd) = std::fs::read_dir(&explorer) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_lowercase();
                    if (name.starts_with("iconcache_") || name.starts_with("thumbcache_"))
                        && name.ends_with(".db")
                    {
                        if std::fs::remove_file(e.path()).is_ok() {
                            n += 1;
                        }
                    }
                }
            }
            let ic = Path::new(&local).join("IconCache.db");
            if ic.exists() && std::fs::remove_file(&ic).is_ok() {
                n += 1;
            }
            if admin() {
                let _ = Command::new("net.exe")
                    .args(["stop", "FontCache"])
                    .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                    .output();
                let fontcache = Path::new(&win_dir())
                    .join("ServiceProfiles/LocalService/AppData/Local/FontCache");
                if let Ok(rd) = std::fs::read_dir(&fontcache) {
                    for e in rd.flatten() {
                        let name = e.file_name().to_string_lossy().to_string();
                        if name.to_lowercase().contains("fontcache") {
                            let _ = std::fs::remove_file(e.path());
                        }
                    }
                }
                let _ = Command::new("net.exe")
                    .args(["start", "FontCache"])
                    .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                    .output();
            } else {
                job.log(&tr::t("The font cache needs administrator mode: skipped."));
            }
            let _ = Command::new("ie4uinit.exe")
                .arg("-show")
                .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
                .output();
            restart_explorer();
            job.log(&tr::tf(
                "{n} icon cache files deleted.",
                &[("n", n.to_string())],
            ));
            0
        }
        "explorer" => {
            restart_explorer();
            0
        }
        _ => return Err(JobError::Failed(tr::t("Unknown repair action"))),
    };
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    let mut out = serde_json::Map::new();
    out.insert("code".into(), json!(code));
    for (k, v) in extra {
        out.insert(k, v);
    }
    Ok(Value::Object(out))
}

pub fn restore_point(job: &mut Job, desc: &str) -> Result<Value, JobError> {
    if !admin() {
        return Ok(need_admin());
    }
    job.progress(
        Some(0.1),
        Some(&tr::t("Creating the restore point...")),
        Value::Null,
        false,
    );
    let mut say = |p: f64, t: &str| job.progress(Some(p), Some(t), Value::Null, false);
    let r = create_restore_point_full(desc, "MODIFY_SETTINGS", &mut say);
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    let ok = r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    let msg = r
        .get("msg")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let reason = r
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut out = serde_json::Map::new();
    out.insert("ok".into(), json!(ok));
    out.insert(
        "msg".into(),
        json!(if msg.is_empty() {
            reason
        } else {
            msg.chars().take(300).collect::<String>()
        }),
    );
    out.insert("result".into(), r);
    Ok(Value::Object(out))
}

// --------------------------------------------------------------------------------------- restore point
fn rp_reason_text(reason: &str, detail: &str, drive: &str) -> String {
    match reason {
        "ok" => tr::t("Restore point created."),
        "needs_admin" => tr::t("Creating a restore point needs administrator rights."),
        "protection_off" => tr::tf("System Protection is turned off for drive {drive}, so Windows cannot create restore points.", &[("drive", drive.to_string())]),
        "service_disabled" => tr::t("The Volume Shadow Copy service is disabled, and restore points depend on it."),
        "policy" => tr::t("Restore points are turned off by a policy on this PC."),
        "failed" => if detail.is_empty() { tr::t("Windows did not create a new restore point and gave no reason.") } else { tr::tf("Windows could not create it: {detail}", &[("detail", detail.to_string())]) },
        _ => tr::t("Windows did not create a new restore point and gave no reason."),
    }
}

pub fn create_restore_point_full(
    description: &str,
    kind: &str,
    say: &mut dyn FnMut(f64, &str),
) -> Value {
    let desc = {
        let d = description.split_whitespace().collect::<Vec<_>>().join(" ");
        let d = if d.is_empty() {
            "WatchTower".to_string()
        } else {
            d
        };
        d.chars().take(120).collect::<String>()
    };
    let kind = match kind {
        "APPLICATION_INSTALL"
        | "APPLICATION_UNINSTALL"
        | "DEVICE_DRIVER_INSTALL"
        | "MODIFY_SETTINGS"
        | "CANCELLED_OPERATION" => kind,
        _ => "MODIFY_SETTINGS",
    };
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let drive_s = format!("{}\\", drive.trim_end_matches('\\'));
    if !admin() {
        let msg = rp_reason_text("needs_admin", "", &drive_s);
        return json!({"ok":false,"reason":"needs_admin","detail":"","msg":msg,"lifted":false});
    }
    say(0.15, &tr::t("Creating the restore point..."));
    // policy
    let policy = get_u32_view(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Policies\Microsoft\Windows NT\SystemRestore",
        "DisableSR",
        V64,
    )
    .unwrap_or(0);
    if policy == 1 {
        let msg = rp_reason_text("policy", "", &drive_s);
        return json!({"ok":false,"reason":"policy","detail":"","msg":msg,"lifted":false});
    }
    // service check
    let mut services_off = false;
    for s in ["VSS", "swprv"] {
        let p = format!(r"SYSTEM\CurrentControlSet\Services\{s}");
        if get_u32_view(HKEY_LOCAL_MACHINE, &p, "Start", V64) == Some(4) {
            services_off = true;
        }
    }
    if services_off {
        let msg = rp_reason_text("service_disabled", "", &drive_s);
        return json!({"ok":false,"reason":"service_disabled","detail":"","msg":msg,"lifted":false});
    }

    // attempt frequency override
    let sr_key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\SystemRestore";
    let prior = get_raw_view(
        HKEY_LOCAL_MACHINE,
        sr_key,
        "SystemRestorePointCreationFrequency",
        V64,
    );
    let marker_dir = opt_data(&["backups"]);
    let _ = std::fs::create_dir_all(&marker_dir);
    let marker = marker_dir.join("rp_frequency.json");
    let _ = write_json_atomic(&marker, &json!({"had": prior.is_some()}));
    let _ = set_dword_view(
        HKEY_LOCAL_MACHINE,
        sr_key,
        "SystemRestorePointCreationFrequency",
        0,
        V64,
    );

    let before = ps_json("Get-ComputerRestorePoint -ErrorAction SilentlyContinue | Select-Object -Last 1 -ExpandProperty SequenceNumber", 60);
    let script = format!("$ErrorActionPreference='Stop'; $d='{}'; $out=@{{ok=$false;err='';hr='';before=$null;after=$null;warn=@()}}; try{{ $b=Get-ComputerRestorePoint -ErrorAction SilentlyContinue | Select-Object -Last 1 -ExpandProperty SequenceNumber; $out.before=$b; Enable-ComputerRestore -Drive '{}'; Checkpoint-Computer -Description $d -RestorePointType {} -ErrorAction Stop; $a=Get-ComputerRestorePoint -ErrorAction SilentlyContinue | Select-Object -Last 1 -ExpandProperty SequenceNumber; $out.after=$a; $out.ok=$true }} catch {{ $out.err=$_.Exception.Message; try{{ $out.hr = ('{{0:X8}}' -f $_.Exception.HResult) }} catch {{}} }}; $out | ConvertTo-Json -Compress", desc.replace("'","''"), drive_s.replace('\\', "\\\\"), kind);
    let full = format!("$ProgressPreference='SilentlyContinue'; [Console]::OutputEncoding=[Text.Encoding]::UTF8; {}", script);
    let res =
        ps_json(&full, 420).unwrap_or_else(|| json!({"ok":false,"err":"timeout","before":before}));

    // restore prior
    if let Some(raw) = prior {
        let _ = set_raw_view(
            HKEY_LOCAL_MACHINE,
            sr_key,
            "SystemRestorePointCreationFrequency",
            raw.vtype,
            &raw.bytes,
            V64,
        );
    } else {
        let _ = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags(sr_key, KEY_SET_VALUE | V64)
            .and_then(|k| k.delete_value("SystemRestorePointCreationFrequency"));
    }
    let _ = std::fs::remove_file(&marker);

    let after = res.get("after").and_then(|v| v.as_i64());
    let before_n = res.get("before").and_then(|v| v.as_i64());
    let created = match (before_n, after) {
        (Some(b), Some(a)) => a > b,
        (None, Some(_)) => true,
        _ => res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
    };
    if created {
        let msg = rp_reason_text("ok", "", &drive_s);
        return json!({"ok":true,"reason":"ok","detail":"","msg":msg,"seq": after, "desc": desc, "lifted": true});
    }
    let err = res
        .get("err")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let hr = res
        .get("hr")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let low = format!("{} {}", hr.to_lowercase(), err.to_lowercase());
    let reason = if low.contains("80070422") {
        if services_off {
            "service_disabled"
        } else {
            "protection_off"
        }
    } else if low.contains("80070005") {
        "needs_admin"
    } else {
        "failed"
    };
    let msg = rp_reason_text(reason, &err, &drive_s);
    json!({"ok":false,"reason":reason,"detail":err,"msg":msg,"lifted": true})
}

// --------------------------------------------------------------------------------------- performance
#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

fn parse_guid(s: &str) -> Option<Guid> {
    let t = s.trim().trim_matches('{').trim_matches('}');
    let p: Vec<&str> = t.split('-').collect();
    if p.len() != 5 {
        return None;
    }
    let d1 = u32::from_str_radix(p[0], 16).ok()?;
    let d2 = u16::from_str_radix(p[1], 16).ok()?;
    let d3 = u16::from_str_radix(p[2], 16).ok()?;
    if p[3].len() != 4 || p[4].len() != 12 {
        return None;
    }
    let mut d4 = [0u8; 8];
    let p3 = u16::from_str_radix(p[3], 16).ok()?.to_be_bytes();
    d4[0] = p3[0];
    d4[1] = p3[1];
    for i in 0..6 {
        d4[2 + i] = u8::from_str_radix(&p[4][i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(Guid {
        data1: d1,
        data2: d2,
        data3: d3,
        data4: d4,
    })
}
fn fmt_guid(g: &Guid) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}
fn overlay_name(g: &Guid) -> &'static str {
    match fmt_guid(g).as_str() {
        "961cc777-2547-4f9d-8174-7d86181b8a7a" => "saver",
        "ded574b5-45a0-4f42-8737-46345c09c238" => "best",
        "00000000-0000-0000-0000-000000000000" => "balanced",
        "3af9b8d9-7c97-431d-ad78-34a8bfea439f" => "balanced",
        _ => "balanced",
    }
}
fn overlay_guid(name: &str) -> Option<Guid> {
    parse_guid(match name {
        "saver" => "961cc777-2547-4f9d-8174-7d86181b8a7a",
        "best" => "ded574b5-45a0-4f42-8737-46345c09c238",
        "balanced" => "00000000-0000-0000-0000-000000000000",
        _ => return None,
    })
}
unsafe fn powrprof_sym(name: &[u8]) -> Option<*const ()> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let lib = LoadLibraryW(crate::win::wide("powrprof.dll").as_ptr());
    if lib.is_null() {
        return None;
    }
    GetProcAddress(lib, name.as_ptr()).map(|f| f as *const ())
}
fn overlay_get() -> Option<Guid> {
    unsafe {
        type Fn = unsafe extern "system" fn(*mut Guid) -> u32;
        let p = powrprof_sym(b"PowerGetEffectiveOverlayScheme\0")?;
        let f: Fn = std::mem::transmute(p);
        let mut g = Guid {
            data1: 0,
            data2: 0,
            data3: 0,
            data4: [0; 8],
        };
        if f(&mut g) == 0 {
            Some(g)
        } else {
            None
        }
    }
}
fn overlay_set(g: &Guid) -> u32 {
    unsafe {
        type Fn = unsafe extern "system" fn(*const Guid) -> u32;
        let Some(p) = powrprof_sym(b"PowerSetActiveOverlayScheme\0") else {
            return 1;
        };
        let f: Fn = std::mem::transmute(p);
        f(g as *const Guid)
    }
}
fn plans_list() -> (Vec<Value>, bool) {
    let out = super::util::run_exe("powercfg.exe", &["/list"], 10);
    let a_out = super::util::run_exe("powercfg.exe", &["/a"], 10);
    let standby = a_out
        .map(|o| o.1.to_lowercase().contains("s0"))
        .unwrap_or(false);
    let mut plans = Vec::new();
    if let Some(o) = out {
        for line in o.1.lines() {
            let line = line.trim();
            let mut guid = String::new();
            for tok in line.split_whitespace() {
                if tok.len() == 36 && tok.chars().filter(|c| *c == '-').count() == 4 {
                    guid = tok.to_lowercase();
                    break;
                }
            }
            if guid.is_empty() {
                continue;
            }
            let on = line.contains('*');
            let name = if let Some(a) = line.find('(') {
                if let Some(b) = line.rfind(')') {
                    if b > a {
                        line[a + 1..b].to_string()
                    } else {
                        guid.clone()
                    }
                } else {
                    guid.clone()
                }
            } else {
                guid.clone()
            };
            plans.push(json!({"guid":guid, "name":name, "on":on}));
        }
    }
    (plans, standby)
}
fn visual_fx_get() -> String {
    let v = get_u32_view(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\VisualEffects",
        "VisualFXSetting",
        V_DEFAULT,
    )
    .unwrap_or(0);
    match v {
        1 => "appearance".into(),
        2 => "performance".into(),
        3 => "custom".into(),
        _ => "auto".into(),
    }
}
fn visual_fx_set(mode: &str) {
    let v = match mode {
        "appearance" => 1u32,
        "performance" => 2u32,
        "custom" => 3u32,
        _ => 0u32,
    };
    let _ = set_dword_view(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\VisualEffects",
        "VisualFXSetting",
        v,
        V_DEFAULT,
    );
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, ANIMATIONINFO, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE,
            SPI_SETANIMATION,
        };
        let on: i32 = if mode == "performance" { 0 } else { 1 };
        let mut ai: ANIMATIONINFO = std::mem::zeroed();
        ai.cbSize = std::mem::size_of::<ANIMATIONINFO>() as u32;
        ai.iMinAnimate = on;
        let _ = SystemParametersInfoW(
            SPI_SETANIMATION,
            ai.cbSize,
            &mut ai as *mut _ as *mut _,
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        );
    }
}
fn game_mode_get() -> bool {
    get_u32_view(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\GameBar",
        "AutoGameModeEnabled",
        V_DEFAULT,
    )
    .unwrap_or(1)
        != 0
}
fn game_mode_set(on: bool) {
    let _ = set_dword_view(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\GameBar",
        "AutoGameModeEnabled",
        if on { 1 } else { 0 },
        V_DEFAULT,
    );
    let _ = set_dword_view(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\GameBar",
        "AllowAutoGameMode",
        if on { 1 } else { 0 },
        V_DEFAULT,
    );
}
fn hags_get() -> Option<bool> {
    get_u32_view(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers",
        "HwSchMode",
        V64,
    )
    .map(|v| v == 2)
}
fn hags_set(on: bool) -> Result<(), String> {
    if !admin() {
        return Err("need_admin".into());
    }
    let ok = set_dword_view(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers",
        "HwSchMode",
        if on { 2 } else { 1 },
        V64,
    );
    if ok {
        Ok(())
    } else {
        Err(tr::t("Could not write the graphics setting."))
    }
}
fn bg_apps() -> Vec<Value> {
    let apps = start_apps_cache();
    let mut map: HashMap<String, String> = HashMap::new();
    for a in &apps {
        let appid = super::util::sv(a, "AppID");
        let name = super::util::sv(a, "Name");
        if let Some((pfn, _)) = appid.split_once('!') {
            map.entry(pfn.to_string()).or_insert(name);
        }
    }
    let base = r"Software\Microsoft\Windows\CurrentVersion\BackgroundAccessApplications";
    let mut out = Vec::new();
    for sub in subkeys_view(HKEY_CURRENT_USER, base, V_DEFAULT) {
        let p = format!("{base}\\{sub}");
        let disabled_by_user = get_u32_view(HKEY_CURRENT_USER, &p, "DisabledByUser", V_DEFAULT);
        let disabled = get_u32_view(HKEY_CURRENT_USER, &p, "Disabled", V_DEFAULT);
        let v = if disabled_by_user == Some(1) || disabled == Some(1) {
            "never"
        } else if disabled_by_user == Some(0) && disabled == Some(0) {
            "always"
        } else {
            "opt"
        };
        let name = map
            .get(&sub)
            .cloned()
            .unwrap_or_else(|| sub.split('_').next().unwrap_or(&sub).to_string());
        out.push(json!({"id":sub,"n":name,"v":v}));
    }
    out.sort_by(|a, b| {
        super::util::sv(a, "n")
            .to_lowercase()
            .cmp(&super::util::sv(b, "n").to_lowercase())
    });
    out
}

pub fn perf_read() -> Value {
    let (plans, standby) = plans_list();
    let cur = overlay_get();
    let cur_name = cur.as_ref().map(overlay_name).unwrap_or("balanced");
    let plugged = crate::win::power_status().on_ac;
    json!({
        "ac": cur_name,
        "dc": cur_name,
        "plans": plans,
        "standby": standby,
        "visual": visual_fx_get(),
        "gameMode": game_mode_get(),
        "hags": hags_get(),
        "bg": bg_apps(),
        "admin": admin(),
        "plugged": plugged,
    })
}

pub fn perf_set(key: &str, value: &str) -> Result<Value, String> {
    let prev = perf_read();
    match key {
        "ac" | "dc" => {
            let g = overlay_guid(value).ok_or_else(|| "invalid mode".to_string())?;
            let plugged = crate::win::power_status().on_ac;
            let target_is_current = (key == "ac" && plugged) || (key == "dc" && !plugged);
            if target_is_current {
                let rc = overlay_set(&g);
                if rc != 0 {
                    let code = rc.to_string();
                    return Err(tr::tf(
                        "Windows didn't accept the mode (code {code})",
                        &[("code", code.clone())],
                    ));
                }
            } else {
                if !admin() {
                    return Ok(need_admin());
                }
                let name = if key == "ac" {
                    "ActiveOverlayAcPowerScheme"
                } else {
                    "ActiveOverlayDcPowerScheme"
                };
                let _ = set_sz_view(
                    HKEY_LOCAL_MACHINE,
                    r"SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes",
                    name,
                    &fmt_guid(&g),
                    V64,
                );
            }
            let mut out = perf_read();
            out["prev"] = json!({ key: prev.get(key).cloned().unwrap_or(Value::Null) });
            Ok(out)
        }
        "visual" => {
            visual_fx_set(value);
            let mut out = perf_read();
            out["prev"] = json!({"visual": prev.get("visual").cloned().unwrap_or(Value::Null)});
            Ok(out)
        }
        "gameMode" => {
            let on = value == "true" || value == "1" || value == "on";
            game_mode_set(on);
            let mut out = perf_read();
            out["prev"] = json!({"gameMode": prev.get("gameMode").cloned().unwrap_or(Value::Null)});
            Ok(out)
        }
        "hags" => {
            let on = value == "true" || value == "1" || value == "on";
            if let Err(e) = hags_set(on) {
                if e == "need_admin" {
                    return Ok(need_admin());
                }
                return Err(e);
            }
            let mut out = perf_read();
            out["prev"] = json!({"hags": prev.get("hags").cloned().unwrap_or(Value::Null)});
            Ok(out)
        }
        _ => Err(format!("unknown perf key: {key}")),
    }
}

pub fn power_plan_set(guid: &str) -> Result<Value, String> {
    let g = guid.trim();
    if g.len() != 36 || !g.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err("invalid guid".into());
    }
    let out = Command::new("powercfg.exe")
        .args(["/setactive", g])
        .creation_flags(crate::engine::util::CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stdout).to_string()
            + &String::from_utf8_lossy(&out.stderr);
        return Err(msg.trim().chars().take(200).collect());
    }
    Ok(perf_read())
}

pub fn bg_set(pfn: &str, mode: &str) -> Result<Value, String> {
    let base =
        format!(r"Software\Microsoft\Windows\CurrentVersion\BackgroundAccessApplications\{pfn}");
    match mode {
        "never" => {
            let _ = set_dword_view(HKEY_CURRENT_USER, &base, "DisabledByUser", 1, V_DEFAULT);
            let _ = set_dword_view(HKEY_CURRENT_USER, &base, "Disabled", 1, V_DEFAULT);
        }
        "always" => {
            let _ = set_dword_view(HKEY_CURRENT_USER, &base, "DisabledByUser", 0, V_DEFAULT);
            let _ = set_dword_view(HKEY_CURRENT_USER, &base, "Disabled", 0, V_DEFAULT);
        }
        "opt" => {
            let _ = delete_value_view(HKEY_CURRENT_USER, &base, "DisabledByUser", V_DEFAULT);
            let _ = delete_value_view(HKEY_CURRENT_USER, &base, "Disabled", V_DEFAULT);
        }
        _ => return Err("invalid mode".into()),
    }
    Ok(json!({"ok":true}))
}
