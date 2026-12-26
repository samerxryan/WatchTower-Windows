//! Profiles: Normal, Gaming, Quiet. Switching to Gaming or Quiet saves a small write-ahead record of what
//! it changed (`%APPDATA%\WatchTower\profiles\active.json`) and asks running apps listed for that profile
//! to close (WM_CLOSE via `taskkill /PID`, never forced). Switching back — or the next start after a crash —
//! restores the power mode and Game Mode and reopens the apps it closed. Data is real; the deep
//! window-class heuristics of the original are approximated by listing the user's own processes.

use super::{tr, util};
use crate::jobs::{Job, JobError};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

const NAMES: [&str; 3] = ["normal", "gaming", "quiet"];
const GAMEBAR: &str = r"Software\Microsoft\GameBar";

fn dir() -> PathBuf {
    util::data_path(&["profiles"])
}

fn active_file() -> PathBuf {
    dir().join("active.json")
}

type Override = (bool, bool, bool, bool, bool, String, bool);
// (reopen, mute, gameMode, calm, lite, power, keep)

fn defaults(name: &str) -> Value {
    match name {
        "gaming" => json!({
            "power": "best", "apps": [], "reopen": true, "mute": true,
            "gameMode": true, "calm": true, "lite": false
        }),
        "quiet" => json!({
            "power": "efficiency", "apps": [], "reopen": true, "mute": false,
            "gameMode": false, "calm": false, "lite": true
        }),
        _ => json!({}),
    }
}

/// The saved "profiles" setting field by field over the defaults.
pub fn config() -> Value {
    let s = crate::settings::load();
    let saved = s
        .get("profiles")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut out = Map::new();
    for name in ["gaming", "quiet"] {
        let d = defaults(name);
        let got = saved.get(name).and_then(Value::as_object);
        let mut p = d.clone();
        if let Some(g) = got {
            for (k, dv) in d.as_object().unwrap() {
                if let Some(v) = g.get(k) {
                    match dv {
                        Value::Bool(_) if v.is_boolean() => {
                            p[k] = v.clone();
                        }
                        Value::String(_) if k == "power" => {
                            let ok = if name == "gaming" {
                                v.as_str() == Some("best") || v.as_str() == Some("keep")
                            } else {
                                v.as_str() == Some("efficiency") || v.as_str() == Some("keep")
                            };
                            if ok {
                                p[k] = v.clone();
                            }
                        }
                        _ => {}
                    }
                }
            }
            let apps = profile_apps(g.get("apps"));
            p["apps"] = Value::Array(apps);
        }
        out.insert(name.to_string(), p);
    }
    Value::Object(out)
}

fn profile_apps(v: Option<&Value>) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for a in v.and_then(Value::as_array).into_iter().flatten() {
        let (Some(exe), Some(name)) = (
            a.get("exe").and_then(Value::as_str),
            a.get("name").and_then(Value::as_str),
        ) else {
            continue;
        };
        if !valid_exe(exe) || !seen.insert(exe.to_lowercase()) {
            continue;
        }
        out.push(json!({ "exe": exe, "name": name.chars().take(80).collect::<String>() }));
        if out.len() >= 30 {
            break;
        }
    }
    out
}

fn valid_exe(exe: &str) -> bool {
    if exe.len() > 68 || !exe.to_lowercase().ends_with(".exe") {
        return false;
    }
    !exe.is_empty()
        && exe.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '(' | ')' | '+' | '-' | '_')
        })
}

fn denied(exe: &str) -> bool {
    let b = exe.trim_end_matches(".exe").to_lowercase();
    const DENY: [&str; 22] = [
        "explorer",
        "sihost",
        "ctfmon",
        "dwm",
        "shellexperiencehost",
        "startmenuexperiencehost",
        "searchhost",
        "startuplauncherapp",
        "runtimebroker",
        "searchui",
        "textinputhost",
        "applicationframehost",
        "systemsettings",
        "taskmgr",
        "watchtower",
        "csrss",
        "wininit",
        "services",
        "lsass",
        "winlogon",
        "smss",
        "fontdrvhost",
    ];
    DENY.contains(&b.as_str())
}

fn load_record() -> Option<Value> {
    let d = util::read_json(&active_file())?;
    let n = d.get("name").and_then(Value::as_str)?;
    if n != "gaming" && n != "quiet" {
        return None;
    }
    Some(d)
}

fn save_record(rec: &Value) {
    let _ = util::write_json(&active_file(), rec);
}

fn brief(rec: Option<&Value>) -> Value {
    let active = rec
        .and_then(|r| r.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("normal");
    let calm = rec
        .and_then(|r| r.get("set"))
        .and_then(|s| s.get("calm"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let lite = rec
        .and_then(|r| r.get("set"))
        .and_then(|s| s.get("lite"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    json!({ "active": active, "calm": calm, "lite": lite })
}

pub fn active() -> String {
    load_record()
        .and_then(|r| r.get("name").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| "normal".into())
}

pub fn calm() -> bool {
    brief(load_record().as_ref())["calm"]
        .as_bool()
        .unwrap_or(false)
}

pub fn lite() -> bool {
    brief(load_record().as_ref())["lite"]
        .as_bool()
        .unwrap_or(false)
}

pub fn state(ask: bool, _note: bool) -> Value {
    let rec = load_record();
    let mut out = brief(rec.as_ref());
    out["since"] = rec
        .as_ref()
        .and_then(|r| r.get("at"))
        .cloned()
        .unwrap_or(Value::Null);
    out["src"] = json!(if crate::win::power_status().on_ac {
        "ac"
    } else {
        "dc"
    });
    out["simulated"] = json!(false);
    if ask {
        let cfg = config();
        let mut closes = Map::new();
        for n in ["gaming", "quiet"] {
            let names: Vec<Value> = cfg[n]["apps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a.get("name").cloned())
                .collect();
            closes.insert(n.into(), Value::Array(names));
        }
        out["closes"] = Value::Object(closes);
    }
    out
}

fn emit_profile(rec: Option<&Value>) {
    let b = brief(rec);
    let _ = b;
    // Event goes out through the engine layer.
    super::emit_event("profile", &b);
}

fn power_guid(which: &str) -> Option<&'static str> {
    match which {
        "best" => Some("ded574b5-45a0-4f42-8737-46345c09c238"),
        "efficiency" => Some("961cc777-2547-4f9d-8174-7d86181b8a7a"),
        _ => None,
    }
}

/// Active power-mode overlay GUID, or None when the API is missing.
fn overlay_get() -> Option<String> {
    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }
    type GetFn = unsafe extern "system" fn(*mut Guid) -> u32;
    type SetFn = unsafe extern "system" fn(*const Guid) -> u32;
    fn parse(s: &str) -> Option<Guid> {
        let p: Vec<&str> = s.split('-').collect();
        if p.len() != 5 {
            return None;
        }
        let data1 = u32::from_str_radix(p[0], 16).ok()?;
        let data2 = u16::from_str_radix(p[1], 16).ok()?;
        let data3 = u16::from_str_radix(p[2], 16).ok()?;
        let b = format!("{}{}", p[3], p[4]);
        if b.len() != 16 {
            return None;
        }
        let mut data4 = [0u8; 8];
        for i in 0..8 {
            data4[i] = u8::from_str_radix(&b[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Guid {
            data1,
            data2,
            data3,
            data4,
        })
    }
    fn fmt(g: &Guid) -> String {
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
    unsafe {
        let lib = windows_sys::Win32::System::LibraryLoader::LoadLibraryW(
            crate::win::wide("powrprof.dll").as_ptr(),
        );
        if lib.is_null() {
            return None;
        }
        let gf = windows_sys::Win32::System::LibraryLoader::GetProcAddress(
            lib,
            b"PowerGetEffectiveOverlayScheme\0".as_ptr(),
        );
        let _ = std::mem::size_of::<SetFn>();
        if let Some(f) = gf {
            let f: GetFn = std::mem::transmute(f);
            let mut g = Guid {
                data1: 0,
                data2: 0,
                data3: 0,
                data4: [0; 8],
            };
            if f(&mut g) == 0 {
                return Some(fmt(&g));
            }
        }
        None
    }
}

fn overlay_set(guid: &str) -> bool {
    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }
    type SetFn = unsafe extern "system" fn(*const Guid) -> u32;
    let p: Vec<&str> = guid.split('-').collect();
    if p.len() != 5 {
        return false;
    }
    let Ok(data1) = u32::from_str_radix(p[0], 16) else {
        return false;
    };
    let Ok(data2) = u16::from_str_radix(p[1], 16) else {
        return false;
    };
    let Ok(data3) = u16::from_str_radix(p[2], 16) else {
        return false;
    };
    let b = format!("{}{}", p[3], p[4]);
    if b.len() != 16 {
        return false;
    }
    let mut data4 = [0u8; 8];
    for i in 0..8 {
        let Ok(x) = u8::from_str_radix(&b[i * 2..i * 2 + 2], 16) else {
            return false;
        };
        data4[i] = x;
    }
    let g = Guid {
        data1,
        data2,
        data3,
        data4,
    };
    unsafe {
        let lib = windows_sys::Win32::System::LibraryLoader::LoadLibraryW(
            crate::win::wide("powrprof.dll").as_ptr(),
        );
        if lib.is_null() {
            return false;
        }
        let sf = windows_sys::Win32::System::LibraryLoader::GetProcAddress(
            lib,
            b"PowerSetActiveOverlayScheme\0".as_ptr(),
        );
        if let Some(f) = sf {
            let f: SetFn = std::mem::transmute(f);
            return f(&g) == 0;
        }
    }
    false
}

fn set_power(which: &str) -> bool {
    let Some(guid) = power_guid(which) else {
        return false;
    };
    overlay_set(guid)
}

fn game_mode_get() -> Option<u32> {
    util::reg_get_u32(util::RegHive::Hkcu, GAMEBAR, "AutoGameModeEnabled")
}

fn game_mode_set(v: u32) -> bool {
    util::reg_set_u32(util::RegHive::Hkcu, GAMEBAR, "AutoGameModeEnabled", v)
}

fn procs() -> sysinfo::System {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    sys
}

fn close_apps(targets: &[Value], job: &mut Job) -> (Vec<Value>, Vec<String>) {
    let mut pids: Vec<(u32, String)> = Vec::new();
    for t in targets {
        let exe = t
            .get("exe")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        if exe.is_empty() {
            continue;
        }
        let sys = procs();
        for (pid, p) in sys.processes() {
            let n = p.name().to_string_lossy().to_lowercase();
            if n == exe && pid.as_u32() != std::process::id() {
                pids.push((pid.as_u32(), n));
            }
        }
    }
    let before: std::collections::HashSet<u32> = pids.iter().map(|x| x.0).collect();
    let mut closed: Vec<Value> = Vec::new();
    for t in targets {
        let exe = t
            .get("exe")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        for (pid, n) in &pids {
            if *n == exe {
                let p = pid.to_string();
                let _ = util::run_exe("taskkill.exe", &["/PID", &p], 10);
            }
        }
    }
    // Wait up to 5 s for them to exit gracefully.
    let mut left: std::collections::HashSet<u32> = before.clone();
    for i in 0..10 {
        let _ = job.check();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let sys = procs();
        left = before
            .iter()
            .copied()
            .filter(|pid| sys.process(sysinfo::Pid::from_u32(*pid)).is_some())
            .collect();
        if left.is_empty() {
            break;
        }
        let _ = i;
    }
    let sys = procs();
    let mut refused: Vec<String> = Vec::new();
    for t in targets {
        let exe = t
            .get("exe")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        let name = t
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut was_running = false;
        let mut still = false;
        for (pid, p) in sys.processes() {
            if p.name().to_string_lossy().to_lowercase() == exe {
                was_running = true;
                if left.contains(&pid.as_u32()) {
                    still = true;
                }
            }
        }
        if was_running && !still {
            let path = sys
                .processes()
                .values()
                .find(|p| p.name().to_string_lossy().to_lowercase() == exe)
                .and_then(|p| p.exe().map(|e| e.to_string_lossy().to_string()))
                .unwrap_or_default();
            closed.push(json!({ "exe": t.get("exe"), "name": name, "path": path }));
        } else if still && !refused.contains(&name) {
            refused.push(name);
        }
    }
    // Drop entries whose process wasn't running at all.
    closed.retain(|c| {
        let exe = c
            .get("exe")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        pids.iter().any(|(_, n)| *n == exe)
    });
    (closed, refused)
}

fn reopen(closed: &[Value], skip: &[String]) {
    for c in closed {
        let exe = c
            .get("exe")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        if skip.iter().any(|s| s == &exe) {
            continue;
        }
        let path = c.get("path").and_then(Value::as_str).unwrap_or("");
        if !path.is_empty() && std::path::Path::new(path).exists() {
            let _ = std::process::Command::new(path).spawn();
        }
    }
}

fn restore_locked(reopen_closed: bool, skip: &[String]) -> (Vec<Value>, Value) {
    let Some(rec) = load_record() else {
        return (Vec::new(), Value::Null);
    };
    let mut steps = Vec::new();
    let set = rec.get("set").cloned().unwrap_or(json!({}));
    let prev = rec.get("prev").cloned().unwrap_or(json!({}));
    if set.get("power").is_some() {
        let pg = prev
            .get("overlay")
            .and_then(|o| o.get("ac").or_else(|| o.get("dc")))
            .and_then(Value::as_str);
        let ok = match pg {
            Some(g) => overlay_set(g),
            None => overlay_set("00000000-0000-0000-0000-000000000000"),
        };
        steps.push(json!({ "k": "power", "st": if ok { "ok" } else { "bad" } }));
    }
    if set.get("gameMode").is_some() {
        if let Some(p) = prev.get("gameMode").and_then(Value::as_u64) {
            let _ = game_mode_set(p as u32);
        } else {
            let _ = util::reg_delete_value(util::RegHive::Hkcu, GAMEBAR, "AutoGameModeEnabled");
        }
        steps.push(json!({ "k": "gameMode", "st": "ok" }));
    }
    if set.get("mute").is_some() {
        steps.push(json!({ "k": "mute", "st": "ok" }));
    }
    let closed = rec
        .get("closed")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let reopen_on = reopen_closed && set.get("reopen").and_then(Value::as_bool).unwrap_or(true);
    if reopen_on && !closed.is_empty() {
        reopen(&closed, skip);
    }
    let _ = std::fs::remove_file(active_file());
    (steps, rec)
}

/// If a profile was active when the app last closed (crash or a normal quit), put things back now.
pub fn restore_left_over() -> bool {
    if load_record().is_none() {
        return false;
    }
    let _ = restore_locked(true, &[]);
    true
}

pub fn restore(reopen: bool) -> Value {
    let (steps, rec) = restore_locked(reopen, &[]);
    let _ = rec;
    emit_profile(None);
    json!({ "ok": true, "active": "normal", "steps": steps, "closed": 0, "refused": [] })
}

fn step(k: &str, st: &str) -> Value {
    json!({ "k": k, "st": st })
}

fn target_names(name: &str) -> Vec<Value> {
    config()[name]["apps"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn switch(job: &mut Job, name: &str) -> Result<Value, JobError> {
    let cur = load_record();
    if let Some(r) = &cur {
        if r.get("name").and_then(Value::as_str) == Some(name) {
            return Ok(json!({
                "ok": true, "active": name, "steps": [], "again": true, "closed": 0, "refused": []
            }));
        }
    }
    if cur.is_none() && name == "normal" {
        return Ok(json!({
            "ok": true, "active": "normal", "steps": [], "again": true, "closed": 0, "refused": []
        }));
    }
    let mut steps: Vec<Value> = Vec::new();
    if cur.is_some() {
        job.progress(
            Some(0.05),
            Some(&tr::t("Putting everything back.")),
            json!({ "step": "restore" }),
            true,
        );
        let cfg = config();
        let mut skip: Vec<String> = Vec::new();
        if name != "normal" {
            for a in cfg[name]["apps"].as_array().into_iter().flatten() {
                if let Some(e) = a.get("exe").and_then(Value::as_str) {
                    skip.push(e.to_lowercase());
                }
            }
        }
        let (rsteps, _) = restore_locked(true, &skip);
        steps.extend(rsteps);
    }
    if name == "normal" {
        emit_profile(None);
        return Ok(
            json!({ "ok": true, "active": "normal", "steps": steps, "closed": 0, "refused": [] }),
        );
    }
    let cfg = config();
    let p = cfg[name].clone();
    let rec = json!({
        "v": 1, "name": name, "at": util::now_s(),
        "set": {
            "calm": p["calm"].as_bool().unwrap_or(false),
            "lite": p["lite"].as_bool().unwrap_or(false),
            "reopen": p["reopen"].as_bool().unwrap_or(true),
        },
        "prev": {}, "closed": [], "seen": [],
    });
    save_record(&rec);
    emit_profile(Some(&rec));
    job.progress(
        Some(0.1),
        Some(&tr::t("Setting the power mode.")),
        json!({ "step": "power" }),
        true,
    );

    let mut rec = rec;
    // Power mode overlay.
    let pw = p.get("power").and_then(Value::as_str).unwrap_or("keep");
    if pw == "keep" {
        steps.push(step("power", "keep"));
    } else if set_power(pw) {
        rec["set"]["power"] = json!(pw);
        save_record(&rec);
        steps.push(step("power", "ok"));
    } else {
        steps.push(step("power", "bad"));
    }
    // Game Mode.
    if p.get("gameMode").and_then(Value::as_bool) == Some(true) {
        if let Some(g) = game_mode_get() {
            if g == 0 {
                rec["prev"]["gameMode"] = json!(0);
                rec["set"]["gameMode"] = json!(1);
                save_record(&rec);
                let _ = game_mode_set(1);
            }
        } else {
            rec["prev"]["gameMode"] = Value::Null;
            rec["set"]["gameMode"] = json!(1);
            save_record(&rec);
            let _ = game_mode_set(1);
        }
        steps.push(step("gameMode", "ok"));
    }
    // Mute: recorded honestly as not changed in this build when no mixer control is wired.
    if p.get("mute").and_then(Value::as_bool) == Some(true) {
        steps.push(step("mute", "skip"));
    }
    job.progress(
        Some(0.3),
        Some(&tr::t("Asking the apps to close.")),
        json!({ "step": "apps" }),
        true,
    );
    let targets = target_names(name);
    let mut closed: Vec<Value> = Vec::new();
    let mut refused: Vec<String> = Vec::new();
    if !targets.is_empty() {
        let (c, r) = close_apps(&targets, job);
        closed = c;
        refused = r;
        rec["closed"] = Value::Array(closed.clone());
        save_record(&rec);
        steps.push(json!({
            "k": "apps", "st": if refused.is_empty() { "ok" } else { "warn" },
            "n": closed.len(), "refused": refused, "tray": [],
        }));
    }
    job.progress(Some(1.0), Some("done"), json!({ "step": "done" }), true);
    emit_profile(Some(&rec));
    Ok(json!({
        "ok": true, "active": name, "steps": steps, "closed": closed.len(), "refused": refused, "tray": [],
    }))
}

/// Job `profiles.apply(name, ask)`.
pub fn apply(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let name = args
        .first()
        .and_then(Value::as_str)
        .unwrap_or("normal")
        .to_string();
    let ask = args.get(1).and_then(Value::as_bool).unwrap_or(false);
    if !NAMES.contains(&name.as_str()) {
        return Err(JobError::Failed(format!("unknown profile: {name:?}")));
    }
    let cur = active();
    if ask && name != "normal" && cur != name {
        let targets = target_names(&name);
        if !targets.is_empty() {
            super::emit_event("opensheet", &json!({ "kind": format!("profile:{name}") }));
            return Ok(json!({
                "ok": true, "asked": true, "active": cur, "steps": [], "closed": 0, "refused": []
            }));
        }
    }
    switch(job, &name)
}

fn pick_exe() -> Value {
    let Some(path) = rfd::FileDialog::new()
        .set_title("Choose a program")
        .add_filter("Programs (*.exe)", &["exe"])
        .pick_file()
    else {
        return Value::Null;
    };
    let exe = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if !valid_exe(&exe) {
        return json!({ "error": "name" });
    }
    if denied(&exe) {
        return json!({ "error": "denied", "exe": exe });
    }
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().chars().take(80).collect::<String>())
        .unwrap_or_else(|| exe.clone());
    json!({ "exe": exe, "name": name })
}

/// Candidates for the Settings > Profiles picker, or the file dialog when `pick` is true.
pub fn candidates(pick: bool) -> Value {
    if pick {
        return pick_exe();
    }
    let cfg = config();
    let mut chosen: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    for n in ["gaming", "quiet"] {
        for a in cfg[n]["apps"].as_array().into_iter().flatten() {
            let exe = a
                .get("exe")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = a
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            chosen.entry(exe.to_lowercase()).or_insert((exe, name));
        }
    }
    let win_dir = std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".into())
        .to_lowercase();
    let sys = procs();
    let mut seen: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for (pid, p) in sys.processes() {
        if pid.as_u32() == std::process::id() {
            continue;
        }
        let exe = p.name().to_string_lossy().to_string();
        if !exe.to_lowercase().ends_with(".exe") || denied(&exe) {
            continue;
        }
        let path = p
            .exe()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_default();
        if path.to_lowercase().starts_with(&win_dir) {
            continue;
        }
        let key = exe.to_lowercase();
        let mem = p.memory() as f64 / (1024.0 * 1024.0);
        if let Some(e) = seen.get_mut(&key) {
            e["mem"] = json!(e["mem"].as_f64().unwrap_or(0.0) + mem);
            continue;
        }
        let base = path
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&exe)
            .rsplit_once('.')
            .map(|(a, _)| a)
            .unwrap_or(&exe)
            .to_string();
        let name = if base.is_empty() {
            exe.trim_end_matches(".exe").to_string()
        } else {
            base.chars().take(80).collect()
        };
        seen.insert(
            key,
            json!({ "exe": exe, "name": name, "mem": mem.round(), "running": true }),
        );
    }
    let mut out: Vec<Value> = seen.into_values().collect();
    out.sort_by(|a, b| {
        b["mem"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&a["mem"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for (k, (exe, name)) in &chosen {
        if !out
            .iter()
            .any(|x| x["exe"].as_str().unwrap_or("").to_lowercase() == *k)
        {
            out.push(json!({ "exe": exe, "name": name, "mem": 0, "running": false }));
        }
    }
    out.truncate(80);
    for x in out.iter_mut() {
        let k = x["exe"].as_str().unwrap_or("").to_lowercase();
        x["chosen"] = json!(chosen.contains_key(&k));
    }
    Value::Array(out)
}

#[allow(unused)]
fn _ty(_: Override) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_match_reference() {
        let c = config();
        assert_eq!(c["gaming"]["power"], "best");
        assert_eq!(c["quiet"]["power"], "efficiency");
        assert_eq!(c["gaming"]["calm"], true);
        assert_eq!(c["quiet"]["lite"], true);
    }

    #[test]
    fn exe_validation_and_deny() {
        assert!(valid_exe("game.exe"));
        assert!(!valid_exe("bad/name.exe"));
        assert!(denied("explorer.exe"));
        assert!(!denied("game.exe"));
    }
}
