//! Storage Checker engine: real disk scan, folder views, type and largest-file lists,
//! snapshot Compare, duplicate finder, Recycle Bin delete/restore.
//!
//! The original Python engine first tried an NTFS MFT fast path and otherwise walked folders.
//! This Rust port always uses the folder walker (parallel `read_dir` workers); the `info.method`
//! is `"folders"` and `alloc` is `None`, exactly like the original fallback. Everything the UI
//! shows comes from real files on disk.

use crate::jobs::{Job, JobError};
use crate::settings;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const FILE_MIN: u64 = 1024 * 1024;
const BIG_KEEP: usize = 400;
const SNAP_BIG_MIN: u64 = 300 * 1024 * 1024;
const CHANGE_MIN: i64 = 64 * 1024 * 1024;
const FA_DIR: u32 = 0x10;
const FA_REPARSE: u32 = 0x400;
const FA_CLOUD: u32 = 0x1000 | 0x40000 | 0x400000;

const SYS_NAMES: &[&str] = &[
    "pagefile.sys",
    "hiberfil.sys",
    "swapfile.sys",
    "dumpstack.log.tmp",
];

fn ext_table() -> &'static HashMap<&'static str, &'static str> {
    static TABLE: std::sync::OnceLock<HashMap<&'static str, &'static str>> =
        std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut m = HashMap::new();
        let groups: [(&str, &str); 13] = [
            ("game", "vpk pak bin bank pck upk uasset ubulk forge bundle assets resource rpf arc"),
            ("exe", "exe dll sys mui pyd ocx drv efi so node"),
            ("video", "mp4 mkv mov avi wmv webm m4v flv ts mts"),
            ("vm", "vdi vhd vhdx vmdk iso img qcow2 wim esd"),
            ("audio", "wav flac mp3 ogg m4a aac aif aiff ncw nki nkx nicnt mid wma opus"),
            ("ai", "gguf safetensors ckpt pt pth onnx"),
            ("cache", "tmp cache db dat log ldb etl evtx temp jrs chk old bak dmp lock"),
            ("plugin", "vst3 clap aax component vst"),
            ("inst", "msi cab msu msp msix appx appxbundle msixbundle"),
            ("archive", "zip 7z rar tar gz xz bz2 zst tgz"),
            ("image", "jpg jpeg png psd gif webp bmp tif tiff heic raw cr2 nef svg ico"),
            ("doc", "pdf docx doc xlsx xls pptx ppt md txt rtf odt csv epub"),
            ("code", "py js ts json pyc manifest html css cpp h c cs java go rs lua xml yml yaml ini cfg toml map jar class"),
        ];
        for (ty, list) in groups {
            for e in list.split_whitespace() {
                m.insert(e, ty);
            }
        }
        m
    })
}

fn is_sys_name(name: &str) -> bool {
    let low = name.to_lowercase();
    SYS_NAMES.contains(&low.as_str())
}

/// Extension -> category ("cache", "video", ...); virtual memory files are "system".
pub fn ftype(name: &str, ext: &str) -> String {
    if is_sys_name(name) {
        return "system".into();
    }
    if ext.is_empty() {
        return "cache".into();
    }
    ext_table().get(ext).copied().unwrap_or("other").to_string()
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn ms(secs: f64) -> i64 {
    (secs * 1000.0) as i64
}

/// Lexically absolute, cleaned path (no `\\?\` prefix so Explorer and SHFileOperation accept it).
pub fn clean_path(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    let s = out.to_string_lossy().into_owned();
    // Keep the trailing backslash on drive roots ("C:\").
    if s.len() == 2 && s.ends_with(':') {
        out.push("\\");
    }
    out
}

/// Normalize a user-entered target: "C:" alone becomes "C:\".
pub fn normalize_target(target: &str) -> PathBuf {
    let t = target.trim();
    let t = if t.is_empty() { "C:\\" } else { t };
    let t = if t.len() == 2 && t.ends_with(':') {
        format!("{t}\\")
    } else {
        t.to_string()
    };
    clean_path(Path::new(&t))
}

fn norm_key(p: &str) -> String {
    p.to_lowercase()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string()
}

// ------------------------------------------------------------------ data model

#[derive(Clone, Debug)]
pub struct FileEnt {
    pub id: u32,
    pub name: String,
    pub size: u64,
    pub mtime: f64,
    pub ext: String,
}

#[derive(Clone, Debug, Default)]
pub struct SmallGroup {
    pub bytes: u64,
    pub count: u64,
    pub cats: BTreeMap<String, u64>,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub id: u32,
    pub parent: Option<usize>,
    pub name: String,
    pub kids: Vec<usize>,
    pub files: Vec<FileEnt>,
    pub small: Option<SmallGroup>,
    pub size: u64,
    pub fc: u64,
    pub dirs: u64,
    pub mtime: f64,
    pub cats: BTreeMap<String, u64>,
    pub err: bool,
}

#[derive(Clone, Debug)]
pub struct Forgotten {
    pub parent: usize,
    pub ent: FileEnt,
}

pub struct Scan {
    pub nodes: Vec<Node>,
    pub root: usize,
    pub target: String,
    pub files: u64,
    pub bytes: u64,
    pub errors: u64,
    pub when: f64,
    pub secs: f64,
    pub disk: Value,
    pub method: &'static str,
    pub exts: BTreeMap<String, (u64, u64)>,
    pub big: Vec<(u64, u32)>,
    pub fidx: HashMap<u32, usize>,
    pub forgot: HashMap<String, Forgotten>,
}

impl Scan {
    fn path_of(&self, mut idx: usize) -> String {
        let mut parts: Vec<&str> = Vec::new();
        loop {
            let n = &self.nodes[idx];
            parts.push(&n.name);
            match n.parent {
                Some(p) => idx = p,
                None => break,
            }
        }
        parts.reverse();
        let mut out = parts[0].to_string();
        if out.ends_with(':') {
            out.push('\\');
        }
        for part in &parts[1..] {
            if !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(part);
        }
        out
    }

    fn dom(cats: &BTreeMap<String, u64>) -> String {
        let mut best = "cache";
        let mut bv: i64 = -1;
        for (ty, b) in cats {
            if (*b as i64) > bv {
                bv = *b as i64;
                best = ty;
            }
        }
        best.to_string()
    }

    fn node_json(&self, idx: usize, depth: i32, min_bytes: u64, max_kids: usize) -> Value {
        let d = &self.nodes[idx];
        let mut out = Map::new();
        out.insert("id".into(), json!(d.id));
        out.insert("name".into(), json!(d.name));
        out.insert("dir".into(), json!(true));
        out.insert("size".into(), json!(d.size));
        out.insert("fc".into(), json!(d.fc));
        out.insert("dirs".into(), json!(d.dirs));
        out.insert("mtime".into(), json!(ms(d.mtime)));
        out.insert(
            "cats".into(),
            serde_json::to_value(&d.cats).unwrap_or(json!({})),
        );
        out.insert("dom".into(), json!(Self::dom(&d.cats)));
        out.insert("err".into(), json!(d.err));
        if depth <= 0 {
            out.insert(
                "lazy".into(),
                json!(!d.kids.is_empty() || !d.files.is_empty() || d.small.is_some()),
            );
            out.insert("kids".into(), json!([]));
            return Value::Object(out);
        }

        enum Item<'a> {
            Dir(u64, usize),
            File(u64, &'a FileEnt),
            Small(u64, &'a SmallGroup),
        }
        let mut items: Vec<Item> = Vec::new();
        for &c in &d.kids {
            items.push(Item::Dir(self.nodes[c].size, c));
        }
        for f in &d.files {
            items.push(Item::File(f.size, f));
        }
        if let Some(s) = &d.small {
            items.push(Item::Small(s.bytes, s));
        }
        items.sort_by(|a, b| {
            let sa = match a {
                Item::Dir(s, _) | Item::File(s, _) | Item::Small(s, _) => *s,
            };
            let sb = match b {
                Item::Dir(s, _) | Item::File(s, _) | Item::Small(s, _) => *s,
            };
            sb.cmp(&sa)
        });

        let mut kids: Vec<Value> = Vec::new();
        let mut rest: u64 = 0;
        let mut rest_n: u64 = 0;
        let mut rest_cats: BTreeMap<String, u64> = BTreeMap::new();
        let d_mtime = ms(d.mtime);
        for item in items {
            let size = match &item {
                Item::Dir(s, _) | Item::File(s, _) | Item::Small(s, _) => *s,
            };
            if size == 0 {
                continue;
            }
            if kids.len() >= max_kids || (size < min_bytes && kids.len() >= 3) {
                rest += size;
                match &item {
                    Item::Dir(_, ci) => {
                        let c = &self.nodes[*ci];
                        rest_n += c.fc;
                        for (ty, b) in &c.cats {
                            *rest_cats.entry(ty.clone()).or_insert(0) += b;
                        }
                    }
                    Item::File(_, f) => {
                        rest_n += 1;
                        let ty = ftype(&f.name, &f.ext);
                        *rest_cats.entry(ty).or_insert(0) += f.size;
                    }
                    Item::Small(_, s) => {
                        rest_n += s.count;
                        for (ty, b) in &s.cats {
                            *rest_cats.entry(ty.clone()).or_insert(0) += b;
                        }
                    }
                }
                continue;
            }
            match &item {
                Item::Dir(_, ci) => kids.push(self.node_json(*ci, depth - 1, min_bytes, max_kids)),
                Item::File(_, f) => kids.push(json!({
                    "id": f.id, "name": f.name, "size": f.size, "mtime": ms(f.mtime),
                    "ext": f.ext, "type": ftype(&f.name, &f.ext),
                })),
                Item::Small(_, s) => {
                    let name = if s.count == 1 {
                        "1 small file".to_string()
                    } else {
                        format!("{} small files", s.count)
                    };
                    let dom = Self::dom(&s.cats);
                    kids.push(json!({
                        "id": -(d.id as i64), "name": name, "size": s.bytes, "fc": s.count,
                        "ext": "", "type": dom, "group": true, "mtime": d_mtime,
                    }));
                }
            }
        }
        if rest > 0 {
            kids.push(json!({
                "id": -(10_000_000i64 + d.id as i64), "name": "Other smaller items", "size": rest,
                "fc": rest_n, "ext": "", "type": Self::dom(&rest_cats), "group": true, "mtime": d_mtime,
            }));
        }
        out.insert("kids".into(), Value::Array(kids));
        Value::Object(out)
    }

    fn info_json(&self) -> Value {
        json!({
            "target": self.target,
            "files": self.files,
            "bytes": self.bytes,
            "dirs": self.nodes[self.root].dirs,
            "errors": self.errors,
            "when": ms(self.when),
            "secs": self.secs,
            "disk": self.disk,
            "rootId": self.nodes[self.root].id,
            "admin": crate::win::is_admin(),
            "method": self.method,
            "alloc": null,
            "hardlinks": "each",
        })
    }

    fn forget(&mut self, path: &Path) {
        let abs = clean_path(path);
        let key = abs.to_string_lossy().to_lowercase();
        let target_norm = norm_key(&self.target);
        // Only files that live inside the scan target can be in the tree.
        let abs_norm = norm_key(&key);
        if !abs_norm.starts_with(&target_norm) {
            return;
        }
        // Find the folder that directly contains this file.
        let parent = abs.parent().map(clean_path).unwrap_or_default();
        let parent_norm = norm_key(&parent.to_string_lossy());
        let fname = abs
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(p_idx) = (0..self.nodes.len())
            .find(|&i| self.nodes[i].parent.is_some() && norm_key(&self.path_of(i)) == parent_norm)
        else {
            return;
        };
        let Some(pos) = self.nodes[p_idx]
            .files
            .iter()
            .position(|f| f.name.eq_ignore_ascii_case(&fname))
        else {
            return;
        };
        let ent = self.nodes[p_idx].files.remove(pos);
        self.forgot.insert(
            abs.to_string_lossy().to_lowercase(),
            Forgotten {
                parent: p_idx,
                ent: ent.clone(),
            },
        );
        self.files = self.files.saturating_sub(1);
        self.bytes = self.bytes.saturating_sub(ent.size);
        let ty = ftype(&ent.name, &ent.ext);
        let mut cur = Some(p_idx);
        while let Some(i) = cur {
            let n = &mut self.nodes[i];
            n.size = n.size.saturating_sub(ent.size);
            n.fc = n.fc.saturating_sub(1);
            let c = n.cats.entry(ty.clone()).or_insert(0);
            *c = c.saturating_sub(ent.size);
            if *c == 0 {
                n.cats.remove(&ty);
            }
            cur = n.parent;
        }
        // A removed file may have been the newest entry in its folder: recompute the folder's mtime from what is left.
        let max_m = self.nodes[p_idx]
            .files
            .iter()
            .map(|f| f.mtime)
            .fold(0.0f64, f64::max);
        let m = max_m.max(self.nodes[p_idx].mtime.min(max_m));
        if m > 0.0 {
            let mut cur = Some(p_idx);
            while let Some(i) = cur {
                if self.nodes[i].mtime <= ent.mtime {
                    self.nodes[i].mtime = m;
                }
                cur = self.nodes[i].parent;
            }
        }
    }

    fn unforget(&mut self, path: &Path) {
        let key = path.to_string_lossy().to_lowercase();
        let Some(f) = self.forgot.remove(&key) else {
            return;
        };
        let p_idx = f.parent;
        if p_idx >= self.nodes.len() {
            return;
        }
        let ent = f.ent;
        if self.nodes[p_idx]
            .files
            .iter()
            .any(|x| x.name.eq_ignore_ascii_case(&ent.name))
        {
            return;
        }
        self.nodes[p_idx].files.push(ent.clone());
        self.nodes[p_idx].files.sort_by(|a, b| b.size.cmp(&a.size));
        self.files += 1;
        self.bytes += ent.size;
        let ty = ftype(&ent.name, &ent.ext);
        let mut cur = Some(p_idx);
        while let Some(i) = cur {
            let n = &mut self.nodes[i];
            n.size += ent.size;
            n.fc += 1;
            *n.cats.entry(ty.clone()).or_insert(0) += ent.size;
            if ent.mtime > n.mtime {
                n.mtime = ent.mtime;
            }
            cur = n.parent;
        }
    }
}

static PUBLISHED: Mutex<Option<Arc<Scan>>> = Mutex::new(None);

fn published_scan() -> Option<Arc<Scan>> {
    PUBLISHED.lock().ok().and_then(|g| g.clone())
}

fn set_published(s: Arc<Scan>) {
    if let Ok(mut g) = PUBLISHED.lock() {
        *g = Some(s);
    }
}

// ------------------------------------------------------------------ Win32 helpers

pub fn drives() -> Vec<Value> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };
    let mut out = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    let sys_root = format!(
        "{}\\",
        std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string())
    );
    let sys_low = sys_root.to_lowercase();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let root_w = crate::win::wide(&root);
        let kind = unsafe { GetDriveTypeW(root_w.as_ptr()) };
        if kind != 2 && kind != 3 {
            continue;
        }
        let mut total: u64 = 0;
        let mut free: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(root_w.as_ptr(), std::ptr::null_mut(), &mut total, &mut free)
        };
        if ok == 0 {
            continue;
        }
        let mut label_buf = [0u16; 261];
        let mut fs_buf = [0u16; 261];
        let vi = unsafe {
            GetVolumeInformationW(
                root_w.as_ptr(),
                label_buf.as_mut_ptr(),
                261,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs_buf.as_mut_ptr(),
                261,
            )
        };
        let label = if vi != 0 {
            crate::win::from_wide_until(&label_buf)
        } else {
            String::new()
        };
        let fs_name = if vi != 0 {
            crate::win::from_wide_until(&fs_buf)
        } else {
            String::new()
        };
        out.push(json!({
            "root": root, "letter": format!("{letter}:"), "label": label, "fs": fs_name,
            "total": total, "free": free, "used": total - free,
            "removable": kind == 2, "system": root.to_lowercase() == sys_low,
        }));
    }
    out
}

fn drive_root_of(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        Some(format!("{}:\\", (bytes[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

fn disk_of(target: &Path) -> Value {
    let root = drive_root_of(target).unwrap_or_else(|| "C:\\".into());
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let w = crate::win::wide(&root);
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    let ok =
        unsafe { GetDiskFreeSpaceExW(w.as_ptr(), std::ptr::null_mut(), &mut total, &mut free) };
    if ok != 0 {
        json!({ "root": root, "total": total, "free": free, "used": total - free })
    } else {
        json!({ "root": root, "total": 0, "free": 0, "used": 0 })
    }
}

fn drive_type(root: &str) -> u32 {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let w = crate::win::wide(root);
    unsafe { GetDriveTypeW(w.as_ptr()) }
}

/// SHFileOperationW delete: Recycle Bin when `undo`, permanent otherwise.
fn shell_delete(path: &Path, undo: bool) -> bool {
    use windows_sys::Win32::UI::Shell::{SHFileOperationW, SHFILEOPSTRUCTW};
    let mut from = crate::win::wide(path);
    from.push(0); // double NUL terminated list
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = 3; // FO_DELETE
    op.pFrom = from.as_ptr();
    // FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI (+ FOF_ALLOWUNDO for the Recycle Bin)
    op.fFlags = 0x0004 | 0x0010 | 0x0400 | if undo { 0x0040 } else { 0 };
    let r = unsafe { SHFileOperationW(&mut op) };
    r == 0 && op.fAnyOperationsAborted == 0 && fs::symlink_metadata(path).is_err()
}

fn size_up_to(path: &Path, limit: u64) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(md) = fs::symlink_metadata(&p) else {
            continue;
        };
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_file() {
            total += md.len();
        } else if md.is_dir() {
            if let Ok(rd) = fs::read_dir(&p) {
                for e in rd.flatten() {
                    stack.push(e.path());
                }
            }
        }
        if total > limit {
            return total;
        }
    }
    total
}

fn can_recycle(path: &Path) -> bool {
    let abs = clean_path(path);
    let Some(root) = drive_root_of(&abs) else {
        return false;
    };
    let kind = drive_type(&root);
    if kind != 3 {
        return false; // Recycle Bin only on fixed drives (removable/network have none)
    }
    // NukeOnDelete = 1 means the Recycle Bin is turned off for all drives.
    if let Ok(key) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket")
    {
        if let Ok(v) = key.get_value::<u32, _>("NukeOnDelete") {
            if v == 1 {
                return false;
            }
        }
    }
    let disk = disk_of(&abs);
    let total = disk.get("total").and_then(Value::as_u64).unwrap_or(0);
    // Windows' default bin cap is 5% of the drive (capped at 10 GB).
    let cap = ((total as f64 * 0.05) as u64)
        .min(10 * 1024 * 1024 * 1024)
        .max(1024 * 1024);
    size_up_to(&abs, cap) <= cap
}

const PROTECTED_NAMES: &[&str] = &[
    "$recycle.bin",
    "system volume information",
    "windowsapps",
    "windows defender",
    "windows defender advanced threat protection",
    "windows nt",
    "windows mail",
    "windows media player",
    "windows photo viewer",
    "windows sidebar",
    "windows security",
    "internet explorer",
    "recovery",
    "boot",
    "perflogs",
    "$winreagent",
    "config.msi",
    "microsoft",
    "package cache",
    "packages",
];

/// Why `path` must not be deleted (None when deletion is allowed). Mirrors the Python `_protected`
/// rules: our own data, Windows/Program Files, other users, drive roots, virtual memory files,
/// profile shell folders and the shared ProgramData / AppData / recycle trees.
pub fn protected_reason(path: &Path) -> Option<String> {
    let abs = clean_path(path);
    let s = abs.to_string_lossy().into_owned();
    let low = s.to_lowercase();
    let no_tail = low.trim_end_matches('\\').to_string();
    let parts: Vec<&str> = no_tail.split('\\').filter(|x| !x.is_empty()).collect();
    if parts.is_empty() {
        return Some("It's the root of a drive.".into());
    }
    // Drive root (C:\).
    if parts.len() == 1 && parts[0].ends_with(':') {
        return Some("It's the root of a drive.".into());
    }
    let fname = parts.last().copied().unwrap_or("");
    if SYS_NAMES.contains(&fname) {
        return Some("It's a Windows file (virtual memory or hibernation).".into());
    }
    let sys_drive = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".into())
        .to_lowercase();
    let win_dir = std::env::var("SystemRoot")
        .unwrap_or_else(|_| "C:\\Windows".into())
        .to_lowercase();
    let win_dir = win_dir.trim_end_matches('\\').to_string();
    let pd = std::env::var("ProgramData")
        .unwrap_or_else(|_| "C:\\ProgramData".into())
        .to_lowercase();
    let pd = pd.trim_end_matches('\\').to_string();
    let pf = std::env::var("ProgramFiles")
        .unwrap_or_else(|_| "C:\\Program Files".into())
        .to_lowercase();
    let pf86 = std::env::var("ProgramFiles(x86)")
        .unwrap_or_else(|_| "C:\\Program Files (x86)".into())
        .to_lowercase();
    let pf64 = std::env::var("ProgramW6432")
        .unwrap_or_else(|_| pf.clone())
        .to_lowercase();
    let profile = std::env::var("USERPROFILE")
        .unwrap_or_else(|_| "C:\\Users\\user".into())
        .to_lowercase();
    let profile = profile.trim_end_matches('\\').to_string();
    let local = std::env::var("LOCALAPPDATA")
        .unwrap_or_default()
        .to_lowercase();
    let roam = std::env::var("APPDATA").unwrap_or_default().to_lowercase();
    let data_dir = settings::data_dir().to_string_lossy().to_lowercase();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_string_lossy().to_lowercase()))
        .unwrap_or_default();

    let within = |child: &str, parent: &str| -> bool {
        if parent.is_empty() {
            return false;
        }
        let p = parent.trim_end_matches('\\');
        child == p || child.starts_with(&format!("{p}\\"))
    };
    let parent_of = |p: &str| -> String {
        let p = p.trim_end_matches('\\');
        match p.rfind('\\') {
            Some(i) => p[..i].to_string(),
            None => String::new(),
        }
    };

    // Never touch folders Windows or WatchTower itself depend on.
    if within(&no_tail, &win_dir)
        || within(&no_tail, &data_dir)
        || within(&no_tail, &exe_dir)
        || within(&no_tail, &format!("{pd}\\microsoft"))
        || within(&no_tail, &format!("{pd}\\watchtower"))
    {
        return Some("It's inside a folder WatchTower never touches.".into());
    }
    if low.starts_with("c:\\$recycle.bin") || low.starts_with("c:\\system volume information") {
        return Some("It's inside a folder WatchTower never touches.".into());
    }
    // Windows shell folders in the profile and the profile itself.
    let shell_dirs: Vec<String> = [
        "desktop",
        "documents",
        "downloads",
        "music",
        "pictures",
        "videos",
        "saved games",
        "onedrive",
        "appdata",
        "appdata\\local",
        "appdata\\roaming",
        "appdata\\local\\temp",
        "contacts",
        "favorites",
        "links",
        "searches",
        "start menu",
    ]
    .iter()
    .map(|n| format!("{profile}\\{n}"))
    .collect();
    if no_tail == profile || shell_dirs.iter().any(|d| within(&no_tail, d)) {
        return Some("It's one of the main folders of your profile.".into());
    }
    // Another user's profile.
    let users_root = parent_of(&profile);
    if within(&no_tail, &users_root) && !within(&no_tail, &profile) {
        return Some("It belongs to another user.".into());
    }
    // Program files anywhere.
    let is_prog = [pf.clone(), pf86.clone(), pf64.clone()].iter().any(|p| {
        no_tail == p.trim_end_matches('\\') || parent_of(&no_tail) == p.trim_end_matches('\\')
    });
    if is_prog || within(&no_tail, &pf) || within(&no_tail, &pf86) || within(&no_tail, &pf64) {
        return Some("It's a program folder: uninstall it from Program Remover.".into());
    }
    for d in drives() {
        let root = d["root"].as_str().unwrap_or("").to_lowercase();
        let root = root.trim_end_matches('\\');
        for n in [
            "program files",
            "program files (x86)",
            "$recycle.bin",
            "system volume information",
        ] {
            let p = format!("{root}\\{n}");
            if no_tail == p || within(&no_tail, &p) {
                return Some(if n.starts_with("program") {
                    "It's a program folder: uninstall it from Program Remover.".into()
                } else {
                    "It's inside a folder WatchTower never touches.".into()
                });
            }
        }
    }
    // Shared app-data system trees.
    if within(&no_tail, &format!("{local}\\microsoft"))
        || within(&no_tail, &format!("{roam}\\microsoft"))
        || within(&no_tail, &format!("{local}\\packages"))
        || within(&no_tail, &format!("{local}\\windows"))
        || within(&no_tail, &format!("{pd}"))
    {
        // ProgramData exceptions: Start Menu programs are handled by the remover, not here.
        if !(within(&no_tail, &format!("{pd}\\microsoft"))
            || within(&no_tail, &format!("{pd}\\package cache"))
            || within(&no_tail, &format!("{pd}\\packages")))
        {
            // ProgramData\WatchTower already handled; other ProgramData trees are allowed to be cleaned.
            if !within(&no_tail, &pd) {
                return Some("It's inside a folder WatchTower never touches.".into());
            }
        } else {
            return Some("It's inside a folder WatchTower never touches.".into());
        }
    }
    let _ = (sys_drive, PROTECTED_NAMES);
    None
}

fn norm_flag(p: &Path) -> String {
    clean_path(p).to_string_lossy().to_lowercase()
}

fn same_path(a: &Path, b: &Path) -> bool {
    norm_flag(a).trim_end_matches('\\') == norm_flag(b).trim_end_matches('\\')
}

// ------------------------------------------------------------------ snapshots

fn snap_dir() -> PathBuf {
    settings::data_dir().join("storage")
}

fn snap_file(target: &Path) -> PathBuf {
    let norm = norm_flag(target);
    let mut h = Sha256::new();
    h.update(norm.as_bytes());
    let digest = h.finalize();
    let hex: String = digest.iter().take(5).map(|b| format!("{b:02x}")).collect();
    let mut base: String = norm
        .trim_end_matches('\\')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    base = base.trim_matches('-').chars().take(40).collect();
    if base.is_empty() {
        base = "root".into();
    }
    snap_dir().join(format!("{base}-{hex}.json"))
}

fn read_snap(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => Some(v),
        _ => None,
    }
}

fn floor_for(size: u64) -> u64 {
    ((size as f64 * 0.0005) as u64).max(50 * 1024 * 1024)
}

fn save_snapshot(s: &Scan) {
    let f = snap_file(Path::new(&s.target));
    let old = read_snap(&f).unwrap_or_else(|| json!({}));
    let floor = floor_for(s.nodes[s.root].size);
    let mut dirs = Map::new();
    let mut stack: Vec<(usize, usize)> = vec![(s.root, 0)];
    while let Some((idx, depth)) = stack.pop() {
        let d = &s.nodes[idx];
        if d.size < floor || depth > 7 {
            continue;
        }
        dirs.insert(s.path_of(idx), json!([d.size, d.fc]));
        for &c in &d.kids {
            stack.push((c, depth + 1));
        }
    }
    // Heavy folders of the previous snapshot keep their place even when they fell below the floor.
    let last_old = old.get("last").cloned().unwrap_or(Value::Null);
    if last_old.get("v").and_then(Value::as_u64) == Some(2)
        && last_old
            .get("target")
            .and_then(Value::as_str)
            .map(|t| norm_key(t) == norm_key(&s.target))
            .unwrap_or(false)
    {
        let lf = last_old
            .get("floor")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                floor_for(last_old.get("size").and_then(Value::as_u64).unwrap_or(0))
            });
        if let Some(old_dirs) = last_old.get("dirs").and_then(Value::as_object) {
            let lookup: HashMap<String, usize> = (0..s.nodes.len())
                .map(|i| (norm_key(&s.path_of(i)), i))
                .collect();
            for (p, v) in old_dirs {
                if dirs.contains_key(p) {
                    continue;
                }
                let old_size = v.get(0).and_then(Value::as_u64).unwrap_or(0);
                if old_size >= lf {
                    if let Some(&i) = lookup.get(&norm_key(p)) {
                        dirs.insert(p.clone(), json!([s.nodes[i].size, s.nodes[i].fc]));
                    }
                }
            }
        }
    }
    let mut bigs: Vec<Value> = Vec::new();
    for (size, fid) in &s.big {
        if *size >= SNAP_BIG_MIN {
            if let Some(&ni) = s.fidx.get(fid) {
                if let Some(ent) = s.nodes[ni].files.iter().find(|e| e.id == *fid) {
                    let mut p = s.path_of(ni);
                    if !p.ends_with('\\') {
                        p.push('\\');
                    }
                    p.push_str(&ent.name);
                    bigs.push(json!([p, size, ent.mtime as i64]));
                }
            }
        }
    }
    let snap = json!({
        "v": 2, "target": s.target, "when": s.when, "size": s.nodes[s.root].size,
        "files": s.files, "dirs": dirs, "big": bigs, "floor": floor, "carry": 1,
    });
    let prev = old.get("last").cloned().unwrap_or(Value::Null);
    let mut hist: Vec<Value> = old
        .get("history")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    hist.push(json!([s.when, s.nodes[s.root].size]));
    if hist.len() > 24 {
        let drop = hist.len() - 24;
        hist.drain(0..drop);
    }
    let doc = json!({ "last": snap, "prev": prev, "history": hist });
    let _ = settings::write_json_atomic(&f, &doc);
}

fn compare_with(s: &Scan) -> Value {
    let data = match read_snap(&snap_file(Path::new(&s.target))) {
        Some(d) => d,
        None => return json!({ "prev": null }),
    };
    let Some(cur) = data.get("last").filter(|v| v.is_object()) else {
        return json!({ "prev": null });
    };
    let prev = data.get("prev").cloned().unwrap_or(Value::Null);
    let hist = data.get("history").cloned().unwrap_or(json!([]));
    if prev.is_null() || prev.get("v").and_then(Value::as_u64) != Some(2) {
        return json!({ "prev": null, "history": hist });
    }
    let a = prev
        .get("dirs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let b = cur
        .get("dirs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let fa = prev
        .get("floor")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| floor_for(prev.get("size").and_then(Value::as_u64).unwrap_or(0)));
    let fb = cur
        .get("floor")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| floor_for(cur.get("size").and_then(Value::as_u64).unwrap_or(0)));
    let cur_target = cur.get("target").and_then(Value::as_str).unwrap_or("");
    let root = norm_key(cur_target);
    let carry = cur.get("carry").and_then(Value::as_u64).unwrap_or(0) != 0;
    let mut keys: Vec<String> = Vec::new();
    for k in a.keys() {
        keys.push(k.clone());
    }
    for k in b.keys() {
        if !a.contains_key(k) {
            keys.push(k.clone());
        }
    }
    // (path, delta bytes, delta files Option<i64>)
    let mut changes: Vec<(String, i64, Option<i64>)> = Vec::new();
    for p in keys {
        if norm_key(&p) == root {
            continue;
        }
        let av = a.get(&p).and_then(Value::as_array);
        let bv = b.get(&p).and_then(Value::as_array);
        let (dd, df): (i64, Option<i64>) = if let Some(av) = av {
            let sa = av.get(0).and_then(Value::as_u64).unwrap_or(0) as i64;
            let fa_n = av.get(1).and_then(Value::as_u64).unwrap_or(0) as i64;
            if let Some(bv) = bv {
                let sb = bv.get(0).and_then(Value::as_u64).unwrap_or(0) as i64;
                let fb_n = bv.get(1).and_then(Value::as_u64).unwrap_or(0) as i64;
                (sb - sa, Some(fb_n - fa_n))
            } else if carry && sa >= fa as i64 {
                (-sa, Some(-fa_n))
            } else {
                let dd = fb as i64 - sa;
                if dd >= 0 {
                    continue;
                }
                (dd, None)
            }
        } else if let Some(bv) = bv {
            let sb = bv.get(0).and_then(Value::as_u64).unwrap_or(0) as i64;
            let dd = sb - fa as i64;
            if dd <= 0 {
                continue;
            }
            (dd, None)
        } else {
            continue;
        };
        if dd.abs() >= CHANGE_MIN {
            changes.push((p, dd, df));
        }
    }
    changes.sort_by(|x, y| y.1.abs().cmp(&x.1.abs()));
    let mut picked: Vec<(String, i64, Option<i64>)> = Vec::new();
    let starts = |child: &str, parent: &str| -> bool {
        let p = format!("{}\\", parent.to_lowercase().trim_end_matches('\\'));
        child.to_lowercase().starts_with(&p)
    };
    for (p, dd, df) in changes {
        if picked
            .iter()
            .any(|(q, qd, _)| starts(q, &p) && qd.abs() >= (dd.abs() as f64 * 0.8) as i64)
        {
            continue;
        }
        picked.retain(|(q, qd, _)| !(starts(&p, q) && (dd.abs() as f64 * 0.8) as i64 <= qd.abs()));
        picked.push((p, dd, df));
        if picked.len() >= 14 {
            break;
        }
    }
    picked.sort_by(|x, y| y.1.abs().cmp(&x.1.abs()));
    let prev_when = prev.get("when").and_then(Value::as_f64).unwrap_or(0.0);
    let cur_when = cur.get("when").and_then(Value::as_f64).unwrap_or(0.0);
    let mut newbig: Vec<Value> = cur
        .get("big")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|x| x.get(2).and_then(Value::as_f64).unwrap_or(0.0) > prev_when)
        .collect();
    newbig.sort_by(|x, y| {
        y.get(1)
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .partial_cmp(&x.get(1).and_then(Value::as_f64).unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    newbig.truncate(12);
    let changes_json: Vec<Value> = picked
        .iter()
        .map(|(p, dd, df)| json!([p, dd, df]))
        .collect();
    json!({
        "prev": ms(prev_when),
        "now": ms(cur_when),
        "delta": cur.get("size").and_then(Value::as_i64).unwrap_or(0) - prev.get("size").and_then(Value::as_i64).unwrap_or(0),
        "dfiles": cur.get("files").and_then(Value::as_i64).unwrap_or(0) - prev.get("files").and_then(Value::as_i64).unwrap_or(0),
        "changes": changes_json,
        "newbig": newbig,
        "history": hist,
    })
}

// ------------------------------------------------------------------ scan workers

struct DirScan {
    kids: Vec<String>,
    files: Vec<FileEnt>,
    small: Option<SmallGroup>,
    nf: u64,
    nb: u64,
    newest: f64,
    err: bool,
}

fn scan_one_dir(path: &Path) -> DirScan {
    let mut out = DirScan {
        kids: Vec::new(),
        files: Vec::new(),
        small: None,
        nf: 0,
        nb: 0,
        newest: 0.0,
        err: false,
    };
    let rd = match fs::read_dir(path) {
        Ok(r) => r,
        Err(_) => {
            out.err = true;
            return out;
        }
    };
    let mut small_x: BTreeMap<String, u64> = BTreeMap::new();
    let mut small_count = 0u64;
    for ent in rd {
        let Ok(ent) = ent else {
            continue;
        };
        let name = ent.file_name().to_string_lossy().into_owned();
        if name == "." || name == ".." {
            continue;
        }
        let Ok(md) = ent.metadata() else {
            out.err = true;
            continue;
        };
        let attrs = md.file_attributes();
        let ft = md.file_type();
        if md.is_dir() {
            // Links/junctions are not followed (nothing counted twice); other reparse folders (OneDrive) are.
            if ft.is_symlink() {
                continue;
            }
            let _ = (FA_DIR, FA_REPARSE);
            out.kids.push(name);
            continue;
        }
        if ft.is_symlink() {
            continue;
        }
        if attrs & FA_CLOUD != 0 {
            continue; // OneDrive placeholder: not stored on this disk
        }
        let size = md.file_size();
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        out.nf += 1;
        out.nb += size;
        if mtime > out.newest {
            out.newest = mtime;
        }
        let dot = name.rfind('.');
        let ext = match dot {
            Some(i) if i > 0 => name[i + 1..].to_lowercase(),
            _ => String::new(),
        };
        let reserved = (ext == "sys" || ext == "tmp") && is_sys_name(&name);
        let xk = if reserved {
            name.to_lowercase()
        } else {
            ext.clone()
        };
        let slot = small_x.entry(xk).or_insert(0);
        *slot += size;
        if size >= FILE_MIN {
            // id assigned later by the shared state; 0 marks "pending".
            out.files.push(FileEnt {
                id: 0,
                name,
                size,
                mtime,
                ext,
            });
        } else {
            small_count += 1;
        }
    }
    let _ = small_count;
    if out.nf > out.files.len() as u64 || small_count > 0 {
        // Recompute the small group from what was not added to `files` (>= FILE_MIN files are not in small_x).
        let threshold_files: u64 = out.files.iter().map(|f| f.size).sum();
        let total_all: u64 = out.nb;
        let small_bytes = total_all.saturating_sub(threshold_files);
        if small_bytes > 0 {
            // Attribute small bytes to their categories using small_x proportions (exact counts are kept below).
            let mut cats: BTreeMap<String, u64> = BTreeMap::new();
            let mut remaining = small_bytes;
            for (k, v) in &small_x {
                // small_x also includes the >= FILE_MIN files under their extension; subtract those.
                let big_in_ext: u64 = out
                    .files
                    .iter()
                    .filter(|f| {
                        let ext = f.ext.clone();
                        let res = (ext == "sys" || ext == "tmp") && is_sys_name(&f.name);
                        let key = if res { f.name.to_lowercase() } else { ext };
                        &key == k
                    })
                    .map(|f| f.size)
                    .sum();
                let small_v = v.saturating_sub(big_in_ext).min(remaining);
                if small_v > 0 {
                    let ty = if k == "\0" {
                        "system".to_string()
                    } else {
                        ftype(k, k)
                    };
                    *cats.entry(ty).or_insert(0) += small_v;
                    remaining -= small_v;
                }
            }
            if remaining > 0 {
                *cats.entry("other".into()).or_insert(0) += remaining;
            }
            out.small = Some(SmallGroup {
                bytes: small_bytes,
                count: out.nf - out.files.len() as u64,
                cats,
            });
        }
    }
    out
}

struct Shared {
    nodes: Vec<Node>,
    queue: Vec<(usize, PathBuf)>,
    pending: usize,
    done: bool,
    stop: bool,
    files: u64,
    bytes: u64,
    cur: String,
    exts: BTreeMap<String, (u64, u64)>,
    big: BinaryHeap<Reverse<(u64, u32)>>,
    next_id: u32,
    errors: u64,
}

fn do_scan(job: &mut Job, target: &Path, stop_flag: &AtomicBool) -> Result<Arc<Scan>, JobError> {
    let _ = stop_flag;
    let t0 = Instant::now();
    let target_s = target.to_string_lossy().into_owned();
    if !target.is_dir() {
        return Err(JobError::Failed(format!(
            "That folder is not on this PC: {target_s}"
        )));
    }
    let whole_drive =
        target_s.len() == 3 && target_s.as_bytes()[1] == b':' && target_s.ends_with('\\');
    let disk = disk_of(target);
    let expect = if whole_drive {
        disk.get("used").and_then(Value::as_u64).unwrap_or(0)
    } else {
        0
    };

    // Like the Python engine, the root node is named after the full target ("C:" for a whole
    // drive) so that `path_of` reconstructs absolute paths for every node.
    let root_name = if whole_drive {
        target_s[..2].to_string()
    } else {
        target_s.trim_end_matches('\\').to_string()
    };
    let root = Node {
        id: 1,
        parent: None,
        name: root_name,
        kids: Vec::new(),
        files: Vec::new(),
        small: None,
        size: 0,
        fc: 0,
        dirs: 0,
        mtime: 0.0,
        cats: BTreeMap::new(),
        err: false,
    };
    let shared = Arc::new((
        Mutex::new(Shared {
            nodes: vec![root],
            queue: vec![(0, target.to_path_buf())],
            pending: 1,
            done: false,
            stop: false,
            files: 0,
            bytes: 0,
            cur: target_s.clone(),
            exts: BTreeMap::new(),
            big: BinaryHeap::new(),
            next_id: 2,
            errors: 0,
        }),
        Condvar::new(),
    ));

    let nthreads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8);
    let mut handles = Vec::new();
    for _ in 0..nthreads {
        let sh = shared.clone();
        if let Ok(h) = std::thread::Builder::new()
            .name("storage-scan".into())
            .spawn(move || {
                let (lock, cvar) = &*sh;
                loop {
                    let item = {
                        let mut g = lock.lock().unwrap();
                        loop {
                            if g.stop || g.done {
                                return;
                            }
                            if let Some(x) = g.queue.pop() {
                                break Some(x);
                            }
                            g = cvar.wait(g).unwrap();
                        }
                    };
                    let Some((idx, path)) = item else { return };
                    let res = scan_one_dir(&path);
                    let mut g = lock.lock().unwrap();
                    g.pending = g.pending.saturating_sub(1);
                    if g.stop {
                        cvar.notify_all();
                        return;
                    }
                    if res.err {
                        g.nodes[idx].err = true;
                        g.errors += 1;
                    }
                    let parent_path = path.to_string_lossy().into_owned();

                    // Reserve ids: files first, then one id per child folder.
                    let mut files = res.files;
                    for f in &mut files {
                        let id = g_next(&mut g.next_id);
                        f.id = id;
                    }
                    let base_ids: Vec<u32> = (0..res.kids.len())
                        .map(|_| g_next(&mut g.next_id))
                        .collect();

                    // Aggregate per-extension totals and keep the biggest files seen so far.
                    for f in &files {
                        let ext = f.ext.clone();
                        let reserved = (ext == "sys" || ext == "tmp") && is_sys_name(&f.name);
                        let key = if reserved { f.name.to_lowercase() } else { ext };
                        let ent = g.exts.entry(key).or_insert((0, 0));
                        ent.0 += f.size;
                        ent.1 += 1;
                        if g.big.len() < BIG_KEEP {
                            g.big.push(Reverse((f.size, f.id)));
                        } else if let Some(Reverse((smallest, _))) = g.big.peek() {
                            if f.size > *smallest {
                                g.big.pop();
                                g.big.push(Reverse((f.size, f.id)));
                            }
                        }
                    }

                    let mut new_nodes: Vec<(usize, String)> = Vec::new();
                    for (name, id) in res.kids.into_iter().zip(base_ids) {
                        let ci = g.nodes.len();
                        g.nodes.push(Node {
                            id,
                            parent: Some(idx),
                            name: name.clone(),
                            kids: Vec::new(),
                            files: Vec::new(),
                            small: None,
                            size: 0,
                            fc: 0,
                            dirs: 0,
                            mtime: 0.0,
                            cats: BTreeMap::new(),
                            err: false,
                        });
                        new_nodes.push((ci, name));
                    }
                    {
                        let n = &mut g.nodes[idx];
                        n.files = files;
                        n.small = res.small;
                        n.size = res.nb;
                        n.fc = res.nf;
                        n.mtime = res.newest;
                        n.kids = new_nodes.iter().map(|(ci, _)| *ci).collect();
                    }
                    g.files += res.nf;
                    g.bytes += res.nb;
                    g.cur = parent_path.clone();
                    g.pending += new_nodes.len();
                    for (ci, name) in new_nodes {
                        let mut p = PathBuf::from(&parent_path);
                        p.push(&name);
                        g.queue.push((ci, p));
                    }
                    if g.pending == 0 {
                        g.done = true;
                    }
                    cvar.notify_all();
                    if g.done {
                        return;
                    }
                }
            })
        {
            handles.push(h);
        }
    }
    if handles.is_empty() {
        return Err(JobError::Failed(
            "Could not start the folder scan threads.".into(),
        ));
    }

    // Wait for the workers while reporting progress every ~120 ms and honoring cancellation.
    let mut cancelled = false;
    loop {
        let mut g = shared.0.lock().unwrap();
        if g.done {
            break;
        }
        if job.cancelled() {
            g.stop = true;
            shared.1.notify_all();
            cancelled = true;
            break;
        }
        let elapsed = t0.elapsed().as_secs_f64();
        let frac = if expect > 0 {
            (g.bytes as f64 / expect as f64).clamp(0.0, 0.99)
        } else {
            (0.95 * (1.0 - 1.0 / (1.0 + elapsed / 20.0))).min(0.95)
        };
        let files = g.files;
        let bytes = g.bytes;
        let cur = g.cur.clone();
        let (g2, _) = shared
            .1
            .wait_timeout(g, std::time::Duration::from_millis(120))
            .unwrap();
        drop(g2);
        job.progress(
            Some(frac),
            Some(&cur),
            json!({
                "files": files, "bytes": bytes, "rate": (files as f64 / elapsed.max(0.1)).round(),
                "secs": (elapsed * 10.0).round() / 10.0, "exact": whole_drive, "method": "folders", "unit": "files",
            }),
            false,
        );
    }
    for h in handles {
        let _ = h.join();
    }
    if cancelled {
        return Err(JobError::Cancelled);
    }

    // Assemble the final tree. Nodes were created parent-before-child, so a reverse pass
    // aggregates sizes, counts, newest mtime and category totals bottom-up.
    let mut g = shared.0.lock().unwrap();
    let Shared {
        nodes,
        exts,
        big,
        errors,
        ..
    } = &mut *g;
    let n = nodes.len();
    for i in (0..n).rev() {
        let kids = nodes[i].kids.clone();
        let mut cats: BTreeMap<String, u64> = BTreeMap::new();
        for f in &nodes[i].files {
            let ty = ftype(&f.name, &f.ext);
            *cats.entry(ty).or_insert(0) += f.size;
        }
        if let Some(s) = &nodes[i].small {
            for (ty, b) in &s.cats {
                *cats.entry(ty.clone()).or_insert(0) += *b;
            }
        }
        let mut size = nodes[i].size;
        let mut fc = nodes[i].fc;
        let mut dirs = 0u64;
        let mut mtime = nodes[i].mtime;
        for &k in &kids {
            let c = &nodes[k];
            dirs += 1 + c.dirs;
            size += c.size;
            fc += c.fc;
            if c.mtime > mtime {
                mtime = c.mtime;
            }
            for (ty, b) in &c.cats {
                *cats.entry(ty.clone()).or_insert(0) += *b;
            }
        }
        let node = &mut nodes[i];
        node.size = size;
        node.fc = fc;
        node.dirs = dirs;
        node.mtime = mtime;
        node.cats = cats;
    }
    // Sort children/files by size (largest first), as the UI expects, and index file ids.
    let mut fidx: HashMap<u32, usize> = HashMap::new();
    for i in 0..n {
        let mut kids = nodes[i].kids.clone();
        kids.sort_by(|&a, &b| nodes[b].size.cmp(&nodes[a].size));
        nodes[i].kids = kids;
        let mut files = std::mem::take(&mut nodes[i].files);
        files.sort_by(|a, b| b.size.cmp(&a.size));
        nodes[i].files = files;
    }
    for i in 0..n {
        for &k in &nodes[i].kids {
            fidx.insert(nodes[k].id, k);
        }
        for e in &nodes[i].files {
            fidx.insert(e.id, i);
        }
    }
    let when = now_secs();
    let mut big_vec: Vec<(u64, u32)> = big.drain().map(|Reverse(x)| x).collect();
    big_vec.sort_by(|a, b| b.cmp(a));
    let scan = Scan {
        nodes: nodes.clone(),
        root: 0,
        target: target_s.clone(),
        files: nodes[0].fc,
        bytes: nodes[0].size,
        errors: *errors,
        when,
        secs: t0.elapsed().as_secs_f64(),
        disk: disk.clone(),
        method: "folders",
        exts: exts.clone(),
        big: big_vec,
        fidx,
        forgot: HashMap::new(),
    };
    drop(g);
    Ok(Arc::new(scan))
}

fn g_next(counter: &mut u32) -> u32 {
    let v = *counter;
    *counter += 1;
    v
}

// ------------------------------------------------------------------ public API (called by engine::call)

pub fn pick_folder() -> Value {
    match rfd::FileDialog::new()
        .set_title("Choose the folder you want to scan")
        .pick_folder()
    {
        Some(p) => json!(p.to_string_lossy()),
        None => Value::Null,
    }
}

pub fn scan_job(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let target = args.first().and_then(Value::as_str).unwrap_or("C:\\");
    let target = normalize_target(target);
    let stop = AtomicBool::new(false);
    let s = do_scan(job, &target, &stop)?;
    job.progress(Some(0.995), Some(&s.target), json!({}), true);
    set_published(s.clone());
    save_snapshot(&s);
    Ok(json!({
        "root": s.node_json(s.root, 3, ((s.nodes[s.root].size as f64) * 0.0012).max(1.0) as u64, 70),
        "info": s.info_json(),
    }))
}

pub fn published() -> Value {
    match published_scan() {
        Some(s) => json!({
            "root": s.node_json(s.root, 3, ((s.nodes[s.root].size as f64) * 0.0012).max(1.0) as u64, 70),
            "info": s.info_json(),
        }),
        None => Value::Null,
    }
}

pub fn view(args: &[Value]) -> Result<Value, String> {
    let s = published_scan().ok_or_else(|| "There is no scan yet".to_string())?;
    let node_id = args.first().and_then(Value::as_u64);
    let depth = args.get(1).and_then(Value::as_i64).unwrap_or(3) as i32;
    let max_kids = args.get(2).and_then(Value::as_u64).unwrap_or(70) as usize;
    let idx = match node_id {
        None => s.root,
        Some(id) => s
            .nodes
            .iter()
            .position(|n| n.id as u64 == id)
            .ok_or_else(|| "That folder is no longer in the scan".to_string())?,
    };
    let min_bytes = (((s.nodes[idx].size as f64) * 0.0012) as u64).max(1);
    Ok(s.node_json(idx, depth, min_bytes, max_kids))
}

pub fn info() -> Result<Value, String> {
    let s = published_scan().ok_or_else(|| "There is no scan yet".to_string())?;
    Ok(s.info_json())
}

pub fn types() -> Result<Value, String> {
    let s = published_scan().ok_or_else(|| "There is no scan yet".to_string())?;
    let mut by: BTreeMap<String, (u64, u64, Vec<(String, u64)>)> = BTreeMap::new();
    for (ext, (size, count)) in &s.exts {
        let ty = ftype(ext, ext);
        let e = by.entry(ty).or_insert((0, 0, Vec::new()));
        e.0 += size;
        e.1 += count;
        e.2.push((
            if ext.is_empty() {
                "(no extension)".to_string()
            } else {
                ext.clone()
            },
            *size,
        ));
    }
    let mut out: Vec<Value> = by
        .into_iter()
        .map(|(ty, (size, count, mut exts))| {
            exts.sort_by(|a, b| b.1.cmp(&a.1));
            exts.truncate(6);
            json!({
                "type": ty, "size": size, "count": count,
                "exts": exts.into_iter().map(|(e, sz)| json!([e, sz])).collect::<Vec<_>>(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.get("size")
            .and_then(Value::as_u64)
            .cmp(&a.get("size").and_then(Value::as_u64))
    });
    Ok(Value::Array(out))
}

pub fn largest(args: &[Value]) -> Result<Value, String> {
    let s = published_scan().ok_or_else(|| "There is no scan yet".to_string())?;
    let n = args.first().and_then(Value::as_u64).unwrap_or(200) as usize;
    let mut out = Vec::new();
    let mut sorted = s.big.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    for (size, fid) in sorted.into_iter().take(n) {
        let Some(&ni) = s.fidx.get(&fid) else {
            continue;
        };
        let Some(ent) = s.nodes[ni].files.iter().find(|e| e.id == fid) else {
            continue;
        };
        out.push(json!({
            "id": fid, "name": ent.name, "size": size, "mtime": ms(ent.mtime), "ext": ent.ext,
            "type": ftype(&ent.name, &ent.ext), "dir": s.path_of(ni), "dirId": s.nodes[ni].id,
        }));
    }
    Ok(Value::Array(out))
}

pub fn last_scan(args: &[Value]) -> Value {
    let target = args.first().and_then(Value::as_str).unwrap_or("C:\\");
    let target = normalize_target(target);
    let Some(data) = read_snap(&snap_file(&target)) else {
        return Value::Null;
    };
    let Some(last) = data.get("last") else {
        return Value::Null;
    };
    let when = last.get("when").and_then(Value::as_f64).unwrap_or(0.0);
    if when <= 0.0 {
        return Value::Null;
    }
    let last_target = last.get("target").and_then(Value::as_str).unwrap_or("");
    if norm_key(last_target) != norm_key(&target.to_string_lossy()) {
        return Value::Null;
    }
    json!({
        "target": last_target, "when": ms(when),
        "size": last.get("size").and_then(Value::as_u64).unwrap_or(0),
        "files": last.get("files").and_then(Value::as_u64).unwrap_or(0),
    })
}

pub fn compare() -> Result<Value, String> {
    let s = published_scan().ok_or_else(|| "There is no scan yet".to_string())?;
    Ok(compare_with(&s))
}

pub fn reveal(args: &[Value]) -> Value {
    let p = args.first().and_then(Value::as_str).unwrap_or("");
    let abs = clean_path(Path::new(p));
    if abs.exists() {
        if crate::win::reveal_in_explorer(&abs) {
            return json!(true);
        }
        return json!(false);
    }
    if let Some(parent) = abs.parent() {
        if parent.is_dir() && crate::win::open_folder(parent) {
            return json!(true);
        }
    }
    json!(false)
}

pub fn can_delete(args: &[Value]) -> Value {
    let p = args.first().and_then(Value::as_str).unwrap_or("");
    match protected_reason(Path::new(p)) {
        None => json!({ "ok": true, "why": null }),
        Some(why) => json!({ "ok": false, "why": why }),
    }
}

fn clone_scan(s: &Scan) -> Scan {
    Scan {
        nodes: s.nodes.clone(),
        root: s.root,
        target: s.target.clone(),
        files: s.files,
        bytes: s.bytes,
        errors: s.errors,
        when: s.when,
        secs: s.secs,
        disk: s.disk.clone(),
        method: s.method,
        exts: s.exts.clone(),
        big: s.big.clone(),
        fidx: s.fidx.clone(),
        forgot: s.forgot.clone(),
    }
}

fn with_scan_mut<F: FnOnce(&mut Scan)>(f: F) {
    if let Ok(mut g) = PUBLISHED.lock() {
        let Some(arc) = g.as_ref() else { return };
        let mut cloned = clone_scan(arc);
        f(&mut cloned);
        *g = Some(Arc::new(cloned));
    }
}

pub fn trash(args: &[Value]) -> Value {
    let Some(path) = args.first().and_then(Value::as_str) else {
        return json!({ "ok": false, "error": "No path was given." });
    };
    let permanent = args.get(1).and_then(Value::as_bool).unwrap_or(false);
    let abs = clean_path(Path::new(path));
    // Run the delete outside the published-scan lock.
    if let Some(why) = protected_reason(&abs) {
        return json!({ "ok": false, "error": why });
    }
    let Ok(md) = fs::symlink_metadata(&abs) else {
        return json!({ "ok": false, "error": "It no longer exists." });
    };
    let size = if md.is_file() { md.len() } else { 0 };
    if !permanent && !can_recycle(&abs) {
        return json!({
            "ok": false, "noBin": true,
            "error": "It can't go to the Recycle Bin (the drive has none, or it's too big for it), so it was not deleted.",
        });
    }
    if !shell_delete(&abs, !permanent) {
        let msg = if permanent {
            "Windows couldn't delete it (is it open, or does it need admin permissions?)."
        } else {
            "Windows couldn't move it to the Recycle Bin (is it open, or does it need admin permissions?)."
        };
        return json!({ "ok": false, "error": msg });
    }
    with_scan_mut(|s| s.forget(&abs));
    json!({ "ok": true, "size": size, "permanent": permanent })
}

/// Move an app-owned recovery file to the Recycle Bin after verifying its canonical parent.
pub fn trash_within(path: &Path, root: &Path) -> Value {
    let Ok(root) = fs::canonicalize(root) else {
        return json!({"ok":false,"error":"Backup folder is unavailable."});
    };
    let Ok(abs) = fs::canonicalize(path) else {
        return json!({"ok":false,"error":"Backup no longer exists."});
    };
    if abs == root || !abs.starts_with(&root) {
        return json!({"ok":false,"error":"Backup is outside the owned backup folder."});
    }
    let Ok(md) = fs::symlink_metadata(&abs) else {
        return json!({"ok":false,"error":"Backup no longer exists."});
    };
    if !can_recycle(&abs) {
        return json!({"ok":false,"noBin":true,"error":"It cannot be moved to the Recycle Bin; nothing was deleted."});
    }
    if !shell_delete(&abs, true) {
        return json!({"ok":false,"error":"Windows could not move the backup to the Recycle Bin."});
    }
    json!({"ok":true,"size":if md.is_file(){md.len()}else{0},"permanent":false})
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn hash_file_cancellable(
    job: &mut Job,
    path: &Path,
    done: &mut u64,
    total: u64,
    groups: usize,
) -> Result<Option<String>, JobError> {
    use std::io::Read;
    let Ok(mut f) = fs::File::open(path) else {
        return Ok(None);
    };
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    loop {
        if job.cancelled() {
            return Err(JobError::Cancelled);
        }
        let n = match f.read(&mut buf) {
            Ok(n) => n,
            Err(_) => return Ok(None),
        };
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        *done += n as u64;
        let pct = if total > 0 {
            (*done as f64 / total as f64).min(0.999)
        } else {
            0.0
        };
        job.progress(
            Some(pct),
            Some(&path.to_string_lossy()),
            json!({ "groups": groups }),
            false,
        );
    }
    Ok(Some(
        h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    ))
}

fn dup_skipped(path: &str) -> bool {
    let low = path.to_lowercase().replace('/', "\\");
    let skip = [
        "\\windows\\",
        "\\$recycle.bin\\",
        "\\system volume information\\",
        "\\windowsapps\\",
        "\\winsxs\\",
        "\\program files\\",
        "\\program files (x86)\\",
        "\\programdata\\",
        "\\appdata\\",
        "\\$windows.~bt\\",
        "\\$windows.~ws\\",
        "\\windows.old\\",
    ];
    skip.iter().any(|s| low.contains(s))
}

pub fn duplicates_job(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let min_mb = args.first().and_then(Value::as_f64).unwrap_or(1.0);
    let s = published_scan().ok_or_else(|| JobError::Failed("There is no scan yet".into()))?;
    let min_b = ((min_mb * 1024.0 * 1024.0) as u64).max(1);
    let mut by_size: HashMap<u64, Vec<(String, FileEnt)>> = HashMap::new();
    let mut skipped = 0u64;
    for (ni, node) in s.nodes.iter().enumerate() {
        let dir = s.path_of(ni);
        for f in &node.files {
            if f.size < min_b {
                continue;
            }
            let p = if dir.ends_with('\\') {
                format!("{dir}{}", f.name)
            } else {
                format!("{dir}\\{}", f.name)
            };
            if dup_skipped(&p) {
                skipped += 1;
                continue;
            }
            by_size.entry(f.size).or_default().push((p, f.clone()));
        }
    }
    let mut cands: Vec<(u64, Vec<(String, FileEnt)>)> =
        by_size.into_iter().filter(|(_, v)| v.len() > 1).collect();
    // Biggest total waste first (size * (copies - 1)).
    cands.sort_by(|a, b| {
        let wa = a.0 * (a.1.len() as u64 - 1);
        let wb = b.0 * (b.1.len() as u64 - 1);
        wb.cmp(&wa).then(b.0.cmp(&a.0))
    });
    let total: u64 = cands
        .iter()
        .map(|(sz, v)| sz * (v.len() as u64 - 1))
        .sum::<u64>()
        .max(1);
    let mut done = 0u64;
    let mut groups: Vec<Value> = Vec::new();
    let mut wasted: u64 = 0;
    let mut hash_cache: HashMap<String, Option<String>> = HashMap::new();
    for (sz, list) in cands {
        let mut sub: HashMap<String, Vec<(String, FileEnt)>> = HashMap::new();
        for (p, ent) in list {
            let h = if let Some(c) = hash_cache.get(&p) {
                c.clone()
            } else {
                let h = hash_file_cancellable(job, Path::new(&p), &mut done, total, groups.len())?;
                hash_cache.insert(p.clone(), h.clone());
                h
            };
            if let Some(h) = h {
                sub.entry(h).or_default().push((p, ent));
            }
        }
        for (_, mut lst) in sub {
            if lst.len() < 2 {
                continue;
            }
            // Oldest copy first, then by path: names the group, stable from scan to scan.
            lst.sort_by(|a, b| {
                a.1.mtime
                    .partial_cmp(&b.1.mtime)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
            });
            let e0 = &lst[0].1;
            let copies: Vec<Value> = lst
                .iter()
                .map(|(p, e)| {
                    let dir = Path::new(p)
                        .parent()
                        .map(|d| d.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    json!({ "path": p, "dir": dir, "mtime": ms(e.mtime) })
                })
                .collect();
            wasted += sz * (lst.len() as u64 - 1);
            groups.push(json!({
                "name": e0.name, "size": sz, "ext": e0.ext, "type": ftype(&e0.name, &e0.ext),
                "copies": copies,
            }));
        }
        job.progress(
            Some((done as f64 / total as f64).min(0.999)),
            None,
            json!({ "groups": groups.len() }),
            false,
        );
        if groups.len() >= 300 {
            break;
        }
    }
    groups.sort_by(|a, b| {
        let wa = a["size"].as_u64().unwrap_or(0)
            * (a["copies"].as_array().map(|c| c.len()).unwrap_or(1) as u64 - 1);
        let wb = b["size"].as_u64().unwrap_or(0)
            * (b["copies"].as_array().map(|c| c.len()).unwrap_or(1) as u64 - 1);
        wb.cmp(&wa)
    });
    groups.truncate(200);
    job.progress(Some(1.0), None, json!({ "groups": groups.len() }), true);
    Ok(json!({ "groups": groups, "wasted": wasted, "skippedPrograms": skipped }))
}

// ------------------------------------------------------------------ Recycle Bin restore

fn bin_root(drive: &str) -> PathBuf {
    PathBuf::from(format!("{drive}\\$Recycle.Bin"))
}

fn parse_i_file(path: &Path) -> Option<(String, u64)> {
    let raw = fs::read(path).ok()?;
    if raw.len() < 28 {
        return None;
    }
    let ver = u64::from_le_bytes(raw[0..8].try_into().ok()?);
    let when = u64::from_le_bytes(raw[16..24].try_into().ok()?);
    let orig = if ver == 2 {
        let ln = u32::from_le_bytes(raw[24..28].try_into().ok()?) as usize;
        let end = 28usize.checked_add(ln.checked_mul(2)?)?;
        if raw.len() < end {
            return None;
        }
        let units: Vec<u16> = raw[28..end]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        let end = 24usize.checked_add(520)?;
        if raw.len() < end {
            return None;
        }
        let units: Vec<u16> = raw[24..end]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        String::from_utf16_lossy(&units)
    };
    Some((orig, when))
}

fn bin_find(path: &Path) -> Option<(u64, PathBuf, PathBuf)> {
    let abs = clean_path(path);
    let root = drive_root_of(&abs)?;
    let rb = bin_root(root.trim_end_matches('\\'));
    let mut best: Option<(u64, PathBuf, PathBuf)> = None;
    let rd = fs::read_dir(&rb).ok()?;
    let want = norm_flag(&abs);
    for sid in rd.flatten() {
        let Ok(names) = fs::read_dir(sid.path()) else {
            continue;
        };
        for n in names.flatten() {
            let name = n.file_name().to_string_lossy().into_owned();
            if !name.starts_with("$I") {
                continue;
            }
            let Ok(raw) = fs::read(n.path()) else {
                continue;
            };
            if raw.len() < 28 {
                continue;
            }
            let _ = &raw;
            let Some((orig, when)) = parse_i_file(&n.path()) else {
                continue;
            };
            if norm_flag(Path::new(&orig)) == want {
                let r_name = format!("$R{}", &name[2..]);
                let r_path = sid.path().join(r_name);
                if best.as_ref().map(|b| when > b.0).unwrap_or(true) {
                    best = Some((when, r_path, n.path()));
                }
            }
        }
    }
    best
}

pub fn restore(args: &[Value]) -> Value {
    let Some(path) = args.first().and_then(Value::as_str) else {
        return json!({ "ok": false, "error": "No path was given." });
    };
    let abs = clean_path(Path::new(path));
    let Some((_, r_path, i_path)) = bin_find(&abs) else {
        return json!({
            "ok": false,
            "error": "It's not in the Recycle Bin. You can look for it in the Windows Recycle Bin.",
        });
    };
    if fs::symlink_metadata(&abs).is_ok() {
        return json!({ "ok": false, "error": "There's already another file with that name in its place." });
    }
    if let Some(parent) = abs.parent() {
        if fs::create_dir_all(parent).is_err() {
            return json!({ "ok": false, "error": "Couldn't restore it from here: open it from the Windows Recycle Bin." });
        }
    }
    if fs::rename(&r_path, &abs).is_err() {
        // Fall back to a copy + delete (some Recycle Bin entries live behind a different security descriptor).
        if fs::copy(&r_path, &abs).is_err() {
            return json!({ "ok": false, "error": "Couldn't restore it from here: open it from the Windows Recycle Bin." });
        }
        let _ = fs::remove_file(&r_path);
    }
    let _ = fs::remove_file(&i_path);
    with_scan_mut(|s| s.unforget(&abs));
    json!({ "ok": true })
}

/// Trash one duplicate copy after checking the kept copy still exists with the same content.
pub fn trash_copy(args: &[Value]) -> Value {
    let path = args.first().and_then(Value::as_str).unwrap_or("");
    let keep = args.get(1).and_then(Value::as_str).unwrap_or("");
    let permanent = args.get(2).and_then(Value::as_bool).unwrap_or(false);
    let abs = clean_path(Path::new(path));
    let keep_abs = clean_path(Path::new(keep));
    if same_path(&abs, &keep_abs) {
        return json!({
            "ok": false, "keepGone": true,
            "error": "That copy is the same file as the one you keep, so it was not deleted.",
        });
    }
    if let Some(why) = protected_reason(&abs) {
        return json!({ "ok": false, "error": why });
    }
    let (Ok(md_k), Ok(md_p)) = (fs::symlink_metadata(&keep_abs), fs::symlink_metadata(&abs)) else {
        return json!({ "ok": false, "keepGone": true, "error": "The copy you keep is no longer there: nothing was deleted." });
    };
    if md_k.is_dir() || md_p.is_dir() || md_k.len() != md_p.len() {
        return json!({ "ok": false, "changed": true, "keepGone": md_k.is_dir(), "error": "The files are no longer identical copies: nothing was deleted." });
    }
    let (hk, hp) = match (sha256_file(&keep_abs), sha256_file(&abs)) {
        (Ok(a), Ok(b)) => (a, b),
        _ => {
            return json!({ "ok": false, "error": "The copies couldn't be read: nothing was deleted." })
        }
    };
    if hk != hp {
        return json!({ "ok": false, "changed": true, "error": "This copy is no longer a duplicate of the one you keep: nothing was deleted." });
    }
    trash_copy_owned(&abs, permanent)
}

/// `trash_copy` uses owned arguments; kept separate so the public `trash` slice API stays simple.
pub fn trash_copy_owned(path: &Path, permanent: bool) -> Value {
    let args = [json!(path.to_string_lossy()), json!(permanent)];
    trash(&args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_cover_common_extensions() {
        assert_eq!(ftype("movie.mkv", "mkv"), "video");
        assert_eq!(ftype("pagefile.sys", "sys"), "system");
        assert_eq!(ftype("hiberfil.sys", "sys"), "system");
        assert_eq!(ftype("readme", ""), "cache");
        assert_eq!(ftype("archive.xyz", "xyz"), "other");
    }

    #[test]
    fn clean_path_keeps_drive_root() {
        assert_eq!(clean_path(Path::new("C:\\")).to_string_lossy(), "C:\\");
        assert_eq!(normalize_target("C:").to_string_lossy(), "C:\\");
        assert_eq!(normalize_target("").to_string_lossy(), "C:\\");
    }

    #[test]
    fn protected_rules_block_windows_and_drive_root() {
        assert!(protected_reason(Path::new("C:\\")).is_some());
        let win = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        assert!(protected_reason(&Path::new(&win).join("System32")).is_some());
        assert!(protected_reason(Path::new("C:\\pagefile.sys")).is_some());
        assert!(protected_reason(Path::new("C:\\$Recycle.Bin")).is_some());
    }

    #[test]
    fn temp_folder_and_protected_paths_are_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("leftover.bin");
        std::fs::write(&f, b"hello").unwrap();
        // Windows' Temp folder is one of the protected shell folders, as in the Python safety rules.
        assert!(protected_reason(&f).is_some());
        // A plain folder of our own is not protected.
        assert!(protected_reason(Path::new("D:\\WatchTower-Test-Data\\leftover.bin")).is_none());
    }

    #[test]
    fn geo_and_compare_helpers_are_deterministic() {
        assert_eq!(floor_for(0), 50 * 1024 * 1024);
        // 0.05% of 1 TiB (truncated to whole bytes): the docstring's "50 MB or 0.05%" formula.
        assert_eq!(floor_for(1024 * 1024 * 1024 * 1024), 549_755_813);
        assert_eq!(norm_key("C:\\Users\\"), "c:\\users");
    }
}
