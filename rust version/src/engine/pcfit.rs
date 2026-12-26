//! Settings that suit this PC: how capable the PC is, in three tiers
//! (`light` | `balanced` | `full`), ported from the original `engine/pcfit.py`.
//!
//! `assess(hints)` reads only cheap facts (processor threads and base clock, memory,
//! battery, the registry's CPU name), what `pc_info` already measured and saved (graphics
//! card and its memory, system disk type, virtual machine) and the main display. Nothing is
//! measured and nothing is written; `ms` reports how long the check took.

use serde_json::{json, Map, Value};
use std::time::Instant;

const GB: f64 = 1024.0 * 1024.0 * 1024.0;
/// A strain of the screen: megapixels drawn per 60 Hz frame above this on integrated graphics.
const SCREEN_MP: f64 = 5.0;

const VIRTUAL_GPU: &[&str] = &[
    "remote display",
    "virtual",
    "parsec",
    "indirect",
    "basic display",
    "basic render",
    "citrix",
    "vmware",
    "virtualbox",
    "hyper-v",
    "spacedesk",
    "displaylink",
    "idd ",
];

/// `'discrete'`, `'integrated'` or `'virtual'` from the adapter's name (same rules as the
/// Python `telemetry.gpu_kind`).
pub fn gpu_kind(name: &str) -> &'static str {
    let n = name.to_lowercase();
    if n.is_empty() || VIRTUAL_GPU.iter().any(|k| n.contains(k)) {
        return "virtual";
    }
    if n.contains("nvidia") {
        return "discrete";
    }
    if n.contains("intel") {
        return if intel_arc_discrete(&n) {
            "discrete"
        } else {
            "integrated"
        };
    }
    if n.contains("radeon") || n.contains("amd") {
        return if radeon_discrete(&n) {
            "discrete"
        } else {
            "integrated"
        };
    }
    "discrete"
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `arc(\(tm\))?\s+(pro\s+)?[ab]\d{3}`: Intel Arc A/B-series cards are discrete; other
/// Intel graphics (UHD, Iris, "Arc Graphics", "Arc 140V") are integrated.
fn intel_arc_discrete(n: &str) -> bool {
    let b = n.as_bytes();
    let mut from = 0usize;
    while let Some(pos) = n[from..].find("arc") {
        let mut i = from + pos + 3;
        if n[i..].starts_with("(tm)") {
            i += 4;
        }
        let ws = i;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i > ws {
            // optional "pro "
            if n[i..].starts_with("pro") {
                let mut j = i + 3;
                let ws2 = j;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j > ws2 {
                    i = j;
                }
            }
            if i < b.len() && (b[i] == b'a' || b[i] == b'b') {
                let d = &b[i + 1..];
                if d.len() >= 3 && d[..3].iter().all(u8::is_ascii_digit) {
                    return true;
                }
            }
        }
        from = from + pos + 3;
        if from >= b.len() {
            break;
        }
    }
    false
}

/// `radeon(\(tm\))?\s*(rx|pro|vii|r[579]\b|hd\s*\d{4})|firepro|instinct`.
fn radeon_discrete(n: &str) -> bool {
    if n.contains("firepro") || n.contains("instinct") {
        return true;
    }
    let b = n.as_bytes();
    let mut from = 0usize;
    while let Some(pos) = n[from..].find("radeon") {
        let mut i = from + pos + 6;
        if n[i..].starts_with("(tm)") {
            i += 4;
        }
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let tail = &n[i..];
        if tail.starts_with("rx") || tail.starts_with("pro") || tail.starts_with("vii") {
            return true;
        }
        if tail.starts_with("r5") || tail.starts_with("r7") || tail.starts_with("r9") {
            let after = b.get(i + 2).copied();
            if after.map_or(true, |c| !is_word_byte(c)) {
                return true;
            }
        }
        if tail.starts_with("hd") {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            let d = &b[j..];
            if d.len() >= 4 && d[..4].iter().all(u8::is_ascii_digit) {
                return true;
            }
        }
        from += pos + 6;
        if from >= b.len() {
            break;
        }
    }
    false
}

/// Low-power processor families: Atom, Celeron, Pentium, Athlon, Core m / Y-series, Intel
/// "m3-6Y30" style model numbers, "N100" / "Z8300" style models.
fn is_low_power(name: &str) -> bool {
    let n = name.to_lowercase();
    let tokens: Vec<&str> = n
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if matches!(*tok, "atom" | "celeron" | "pentium" | "athlon") {
            return true;
        }
        // core m / core(tm) m3
        if *tok == "core" {
            if tokens.get(idx + 1) == Some(&"m") {
                return true;
            }
            if tokens.get(idx + 1) == Some(&"tm") {
                if let Some(m) = tokens.get(idx + 2) {
                    let mb = m.as_bytes();
                    if mb.len() >= 2 && mb[0] == b'm' && mb[1].is_ascii_digit() {
                        return true;
                    }
                }
            }
        }
        // m[357]-\d (e.g. m3-6y30, m5-1030, m7-6y75)
        let tb = tok.as_bytes();
        for w in 0..tb.len().saturating_sub(3) {
            if tb[w] == b'm'
                && matches!(tb[w + 1], b'3' | b'5' | b'7')
                && tb[w + 2] == b'-'
                && tb[w + 3].is_ascii_digit()
            {
                return true;
            }
        }
        // [ntz]\d{3,4}\b, e.g. n100, n305, z8300
        if (4..=5).contains(&tb.len())
            && matches!(tb[0], b'n' | b't' | b'z')
            && tb[1..].iter().all(u8::is_ascii_digit)
        {
            return true;
        }
        // \d{4,5}y\d*\b, e.g. 1035y? (unusual; kept for parity)
        let digits = tb.iter().take_while(|c| c.is_ascii_digit()).count();
        if (4..=5).contains(&digits) {
            let rest = &tb[digits..];
            if !rest.is_empty() && rest[0] == b'y' && rest[1..].iter().all(u8::is_ascii_digit) {
                return true;
            }
        }
    }
    false
}

fn num(v: Option<&Value>) -> Option<f64> {
    let f = match v? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    if f.is_finite() && f > 0.0 {
        Some(f)
    } else {
        None
    }
}

fn row(comp: Option<&Value>, label: &str) -> Option<Value> {
    let rows = comp?.get("rows")?.as_array()?;
    for r in rows {
        if let Some(pair) = r.as_array() {
            if pair.len() == 2 && pair[0].as_str() == Some(label) {
                return Some(pair[1].clone());
            }
        }
    }
    None
}

fn comp<'a>(info: &'a Value, cid: &str) -> Option<&'a Value> {
    info.get("components")?
        .as_array()?
        .iter()
        .find(|c| c.get("id").and_then(Value::as_str) == Some(cid))
}

fn text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::Object(o)) => {
            if let Some(kw) = o.get("kw").and_then(Value::as_object) {
                for x in kw.values() {
                    if let Some(n) = x.get("num").and_then(Value::as_f64) {
                        return fmt_num(n);
                    }
                    if let Some(n) = x.as_f64() {
                        return fmt_num(n);
                    }
                }
            }
            String::new()
        }
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => fmt_num(n.as_f64().unwrap_or(0.0)),
        Some(Value::Bool(b)) => b.to_string(),
        Some(other) => other.to_string(),
    }
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

fn round_to(x: f64, places: i32) -> f64 {
    let m = 10f64.powi(places);
    (x * m).round() / m
}

/// The base clock: the one in the processor's name ("CPU @ 0.90GHz": what the maker sells
/// it as), else the one pc_info saved (Win32_Processor.MaxClockSpeed in MHz), else Windows'
/// own `~MHz` from the registry.
fn ghz_from(name: &str, info_ghz: Option<f64>, max_mhz: Option<f64>) -> Option<f64> {
    let lower = name.to_lowercase();
    if let Some(at) = lower.find('@') {
        let bytes = lower.as_bytes();
        let mut i = at + 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
            i += 1;
        }
        if i > start {
            let numtxt = &lower[start..i];
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if lower[i..].starts_with("ghz") {
                if let Ok(v) = numtxt.parse::<f64>() {
                    if v > 0.0 && v.is_finite() {
                        return Some(round_to(v, 2));
                    }
                }
            }
        }
    }
    if let Some(g) = info_ghz {
        return Some(round_to(g, 2));
    }
    max_mhz.map(|m| round_to(m / 1000.0, 2))
}

/// The graphics pc_info found: (kind, VRAM in GB, name). `kind` is `discrete` | `integrated` |
/// `soft` (a virtual/basic adapter) or None when unknown.
fn info_gpu(info: &Value) -> (Option<&'static str>, Option<f64>, String) {
    let g = comp(info, "gpu");
    let title = g.and_then(|g| g.get("title"));
    let name = text(title);
    if name.is_empty() {
        return (None, None, String::new());
    }
    let kind = gpu_kind(&name);
    if kind == "virtual" {
        return (Some("soft"), None, name);
    }
    let vram = g
        .and_then(|g| num(g.get("vram")))
        .or_else(|| parse_gb_row(g.and_then(|g| g.get("rows")), "Memory"));
    (Some(kind), vram, name)
}

/// The Rust pc_info keeps VRAM in a "Memory" row such as `"8 GB"`; parse it like `_num`.
fn parse_gb_row(rows: Option<&Value>, label: &str) -> Option<f64> {
    let rows = rows?.as_array()?;
    for r in rows {
        let pair = r.as_array()?;
        if pair.len() == 2 && pair[0].as_str() == Some(label) {
            let t = text(Some(&pair[1]));
            let digits: String = t
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            return digits.parse::<f64>().ok().filter(|v| *v > 0.0);
        }
    }
    None
}

/// `"SSD" | "HDD" | None`: the system disk's media type as pc_info saved it.
fn info_disk(info: &Value) -> Option<&'static str> {
    let t = text(row(comp(info, "ssd"), "Type").as_ref()).to_uppercase();
    let has_word = |w: &str| {
        t.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == w)
    };
    if has_word("SSD") || has_word("SCM") || t.contains("NVME") {
        return Some("SSD");
    }
    if has_word("HDD") {
        return Some("HDD");
    }
    None
}

/// The main display: (width, height, refresh rate).
fn screen() -> Option<(i64, i64, i64)> {
    let ds = crate::pc_info::displays();
    let d = ds
        .iter()
        .find(|x| x.get("primary").and_then(Value::as_bool) == Some(true))
        .or_else(|| ds.first())?;
    let w = d.get("w").and_then(Value::as_i64).filter(|v| *v > 0)?;
    let h = d.get("h").and_then(Value::as_i64).filter(|v| *v > 0)?;
    let hz_raw = d.get("hz").and_then(Value::as_f64).unwrap_or(60.0);
    let hz = if hz_raw > 1.0 && hz_raw < 1000.0 {
        hz_raw as i64
    } else {
        60
    };
    Some((w, h, hz))
}

/// This PC's own numbers, from Windows directly.
fn live() -> Map<String, Value> {
    let mut out = Map::new();
    let threads = std::thread::available_parallelism()
        .ok()
        .map(|n| n.get() as f64);
    out.insert("threads".into(), json!(threads));
    let cores = sysinfo::System::new()
        .physical_core_count()
        .map(|n| n as f64);
    out.insert("cores".into(), json!(cores));
    let mut mhz: Option<f64> = None;
    let mut cpu = String::new();
    if let Ok(k) = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
        .open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")
    {
        if let Ok(name) = k.get_value::<String, _>("ProcessorNameString") {
            cpu = name.trim().to_string();
        }
        if let Ok(v) = k.get_value::<u32, _>("~MHz") {
            if v > 0 {
                mhz = Some(v as f64);
            }
        }
    }
    out.insert("mhz".into(), json!(mhz));
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let ram = if sys.total_memory() > 0 {
        Some(round_to(sys.total_memory() as f64 / GB, 1))
    } else {
        None
    };
    out.insert("ram".into(), json!(ram));
    out.insert(
        "battery".into(),
        json!(crate::win::power_status().has_battery),
    );
    out.insert("cpu".into(), json!(cpu));
    out
}

/// The facts the tier is made from.
pub struct Facts {
    pub threads: Option<i64>,
    pub cores: Option<i64>,
    pub ghz: Option<f64>,
    pub cpu: String,
    pub ram: Option<f64>,
    pub gpu: Option<String>,
    pub vram: Option<f64>,
    pub gpu_name: String,
    pub disk: Option<String>,
    pub vm: bool,
    pub battery: bool,
    pub screen: Option<(i64, i64, i64)>,
    pub gpu_hw: Option<String>,
    pub known: bool,
}

/// Build the facts. `info` is pc_info's raw dict; `live` is `live()`'s; `screen` is the main
/// display; `render` is `Some("soft")` when the browser draws in software.
pub fn facts(
    info: &Value,
    live: Option<&Map<String, Value>>,
    screen: Option<(i64, i64, i64)>,
    render: Option<&str>,
) -> Facts {
    let mut live: Map<String, Value> = live.cloned().unwrap_or_default();
    let cpu_c = comp(info, "cpu");
    if num(live.get("threads")).is_none() {
        live.insert(
            "threads".into(),
            row(cpu_c, "Threads").unwrap_or(Value::Null),
        );
    }
    if num(live.get("cores")).is_none() {
        live.insert("cores".into(), row(cpu_c, "Cores").unwrap_or(Value::Null));
    }
    if num(live.get("ram")).is_none() {
        let title = comp(info, "ram")
            .and_then(|c| c.get("title"))
            .map(|t| text(Some(t)))
            .unwrap_or_default();
        let t = title.trim_start();
        let digits: String = t
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let val = if digits.is_empty() {
            None
        } else {
            digits.parse::<f64>().ok().filter(|v| *v > 0.0)
        };
        live.insert("ram".into(), json!(val));
    }
    if live.get("battery").map(Value::is_null).unwrap_or(true) {
        live.insert("battery".into(), json!(comp(info, "battery").is_some()));
    }
    let live_cpu = live
        .get("cpu")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = if !live_cpu.is_empty() {
        live_cpu
    } else {
        text(cpu_c.and_then(|c| c.get("title")))
    };
    let (hw, vram, gname) = info_gpu(info);
    let kind = if render == Some("soft") {
        Some("soft".to_string())
    } else {
        hw.map(str::to_string)
    };
    let threads = num(live.get("threads")).map(|v| v as i64);
    let cores = num(live.get("cores")).map(|v| v as i64);
    let ram = num(live.get("ram"));
    let battery = live
        .get("battery")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let info_ghz = num(row(cpu_c, "Base clock").as_ref());
    let max_mhz = num(live.get("mhz"));
    let ghz = ghz_from(&name, info_ghz, max_mhz);
    Facts {
        threads,
        cores: cores.or(threads),
        ghz,
        cpu: name,
        ram,
        gpu: kind,
        vram,
        gpu_name: gname,
        disk: info_disk(info).map(str::to_string),
        vm: info.get("type").and_then(Value::as_str) == Some("virtual"),
        battery,
        screen,
        gpu_hw: hw.map(str::to_string),
        known: info
            .get("components")
            .and_then(Value::as_array)
            .map(|a| !a.is_empty())
            .unwrap_or(false),
    }
}

/// The tier and the facts behind it: `{"tier", "facts": [{"id", "limit", ...}]}`.
pub fn classify(f: &Facts) -> (String, Vec<Value>) {
    let mut weak: Vec<&str> = Vec::new();
    let mut mid: Vec<&str> = Vec::new();
    let mut out: Vec<Value> = Vec::new();

    let low = is_low_power(&f.cpu);
    if let Some(th) = f.threads {
        let cpu_weak = th <= 2 || (th <= 4 && ((f.ghz.is_some_and(|g| g < 2.0)) || low));
        if cpu_weak {
            weak.push("cpu");
        } else if th < 8 || (th < 12 && f.ghz.is_some_and(|g| g < 1.8)) || low {
            mid.push("cpu");
        }
    }
    if let Some(ram) = f.ram {
        if ram < 6.0 {
            weak.push("ram");
        } else if ram < 12.0 {
            mid.push("ram");
        }
    }
    if let Some(gpu) = f.gpu.as_deref() {
        let is_mid = match gpu {
            "soft" => {
                weak.push("gpu");
                false
            }
            "integrated" => true,
            "discrete" => f.vram.is_some_and(|v| v < 2.0),
            _ => false,
        };
        if is_mid {
            mid.push("gpu");
        }
    }
    if f.disk.as_deref() == Some("HDD") {
        mid.push("disk");
    }
    if f.vm {
        mid.push("vm");
    }
    let mut screen_mid = false;
    if let Some((w, h, hz)) = f.screen {
        let mp = w as f64 * h as f64 * hz.clamp(60, 360) as f64 / 60.0 / 1e6;
        let gpu = f.gpu.as_deref();
        if (gpu == Some("integrated") || gpu == Some("soft")) && mp > SCREEN_MP {
            mid.push("screen");
            screen_mid = true;
        }
    }

    let tier = if !weak.is_empty() {
        "light"
    } else if mid.len() >= 4 {
        "light"
    } else if mid.is_empty() {
        "full"
    } else {
        "balanced"
    };
    let lim = |k: &str| -> Value {
        if weak.contains(&k) {
            json!("weak")
        } else if mid.contains(&k) {
            json!("mid")
        } else {
            Value::Null
        }
    };

    if let Some(th) = f.threads {
        out.push(json!({
            "id": "cpu", "limit": lim("cpu"),
            "cores": f.cores.unwrap_or(th), "threads": th, "ghz": f.ghz
        }));
    }
    if let Some(ram) = f.ram {
        out.push(json!({"id": "ram", "limit": lim("ram"), "gb": ram.round() as i64}));
    }
    if let Some(gpu) = f.gpu.as_deref() {
        out.push(json!({"id": "gpu", "limit": lim("gpu"), "kind": gpu, "vram": f.vram}));
    }
    if let Some(disk) = f.disk.as_deref() {
        out.push(json!({"id": "disk", "limit": lim("disk"), "kind": disk}));
    }
    if f.vm {
        out.push(json!({"id": "vm", "limit": "mid"}));
    }
    if screen_mid {
        if let Some((w, h, hz)) = f.screen {
            out.push(json!({"id": "screen", "limit": "mid", "w": w, "h": h, "hz": hz}));
        }
    }
    (tier.to_string(), out)
}

/// The hardware in a few characters: threads|ram|gpu|vram|disk|pc-or-vm. A part not known
/// yet is `?`, so the page can tell "now known" from "changed".
pub fn signature(f: &Facts) -> String {
    let known = f.known;
    let gpu = if known { f.gpu_hw.clone() } else { None };
    let vram: Value = match &gpu {
        Some(_) => {
            let v = f.vram.unwrap_or(0.0).round();
            if v == 0.0 {
                json!(0)
            } else {
                json!(v as i64)
            }
        }
        None => json!("?"),
    };
    let parts = vec![
        f.threads
            .map(|t| t.to_string())
            .unwrap_or_else(|| "?".into()),
        f.ram
            .filter(|r| *r > 0.0)
            .map(|r| format!("{}", r.round() as i64))
            .unwrap_or_else(|| "?".into()),
        gpu.unwrap_or_else(|| "?".into()),
        vram.to_string().trim_matches('"').to_string(),
        f.disk.clone().unwrap_or_else(|| "?".into()),
        if known {
            if f.vm { "vm" } else { "pc" }.to_string()
        } else {
            "?".into()
        },
    ];
    parts.join("|")
}

/// `pcfit.assess(hints)`: the tier of this PC and why.
pub fn assess(args: &[Value]) -> Value {
    let t0 = Instant::now();
    let render = args
        .first()
        .and_then(Value::as_object)
        .and_then(|h| h.get("render"))
        .and_then(Value::as_str)
        .filter(|r| *r == "soft");
    let info = crate::pc_info::cached_info().unwrap_or(Value::Null);
    let live = live();
    let f = facts(&info, Some(&live), screen(), render);
    let (tier, fact_list) = classify(&f);
    json!({
        "tier": tier,
        "sig": signature(&f),
        "facts": fact_list,
        "ms": round_to(t0.elapsed().as_secs_f64() * 1000.0, 1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    fn pc_info(cpu: &str, gpu: &str, vram: Option<f64>, disk: &str, ram: &str) -> Value {
        json!({
            "type": "desktop",
            "components": [
                {"id": "cpu", "title": cpu, "rows": [["Threads", "4"]]},
                {"id": "ram", "title": ram, "rows": []},
                {"id": "gpu", "title": gpu, "rows": [], "vram": vram},
                {"id": "ssd", "title": "SSD", "rows": [["Type", disk]]}
            ]
        })
    }

    #[test]
    fn gpu_kind_rules_match_python() {
        assert_eq!(gpu_kind("NVIDIA GeForce RTX 4070"), "discrete");
        assert_eq!(gpu_kind("Intel(R) UHD Graphics 620"), "integrated");
        assert_eq!(gpu_kind("Intel(R) Arc(TM) A770 Graphics"), "discrete");
        assert_eq!(gpu_kind("Intel(R) Arc(TM) Graphics"), "integrated");
        assert_eq!(gpu_kind("Intel(R) Arc 140V"), "integrated");
        assert_eq!(gpu_kind("AMD Radeon(TM) 780M Graphics"), "integrated");
        assert_eq!(gpu_kind("AMD Radeon RX 7900 XTX"), "discrete");
        assert_eq!(gpu_kind("AMD Radeon Pro W6800"), "discrete");
        assert_eq!(gpu_kind("AMD Radeon HD 5670"), "discrete");
        assert_eq!(gpu_kind("Microsoft Basic Render Driver"), "virtual");
        assert_eq!(gpu_kind("Parsec Virtual Display Adapter"), "virtual");
        assert_eq!(gpu_kind(""), "virtual");
    }

    #[test]
    fn low_power_families() {
        for n in [
            "Intel(R) Core(TM) m3-6Y30 CPU @ 0.90GHz",
            "Intel(R) Celeron(R) N4020 CPU @ 1.10GHz",
            "Intel(R) Pentium(R) Silver N5000 CPU @ 1.10GHz",
            "Intel(R) Atom(TM) x5-Z8300 CPU @ 1.44GHz",
            "AMD Athlon(TM) 3000U",
            "Intel(R) Core(TM) m5-6Y54 CPU @ 1.10GHz",
            "Intel(R) Core(TM) M3 CPU @ 0.90GHz",
            "Intel(R) N100",
        ] {
            assert!(is_low_power(n), "expected low power: {n}");
        }
        for n in [
            "AMD Ryzen 7 5800X 8-Core Processor",
            "Intel(R) Core(TM) i7-12700K",
            "Intel(R) Core(TM) Ultra 7 155H",
            "AMD Ryzen 5 5600X 6-Core Processor",
        ] {
            assert!(!is_low_power(n), "expected full power: {n}");
        }
    }

    #[test]
    fn ghz_from_name_then_info_then_max() {
        assert_eq!(
            ghz_from(
                "Intel(R) Core(TM) m3-6Y30 CPU @ 0.90GHz",
                Some(1.5),
                Some(2000.0)
            ),
            Some(0.9)
        );
        assert_eq!(ghz_from("Some CPU", Some(2.345), Some(2000.0)), Some(2.35));
        assert_eq!(ghz_from("Some CPU", None, Some(2900.0)), Some(2.9));
        assert_eq!(ghz_from("Some CPU", None, None), None);
    }

    #[test]
    fn reference_light_pc() {
        let info = pc_info(
            "Intel(R) Core(TM) m3-6Y30 CPU @ 0.90GHz",
            "Intel(R) HD Graphics 515",
            None,
            "SSD SATA",
            "4 GB",
        );
        let l = live(
            json!({"threads": 4, "cores": 2, "ram": 4.0, "battery": true, "cpu": "Intel(R) Core(TM) m3-6Y30 CPU @ 0.90GHz", "mhz": 900.0}),
        );
        let f = facts(&info, Some(&l), Some((1920, 1080, 60)), None);
        let (tier, list) = classify(&f);
        assert_eq!(tier, "light");
        let cpu = list.iter().find(|x| x["id"] == "cpu").unwrap();
        assert_eq!(cpu["limit"], "weak");
        assert_eq!(cpu["cores"], 2);
        assert_eq!(cpu["threads"], 4);
        assert_eq!(cpu["ghz"], 0.9);
        let ram = list.iter().find(|x| x["id"] == "ram").unwrap();
        assert_eq!(ram["limit"], "weak");
        assert_eq!(ram["gb"], 4);
        let gpu = list.iter().find(|x| x["id"] == "gpu").unwrap();
        assert_eq!(gpu["limit"], "mid");
        assert_eq!(gpu["kind"], "integrated");
        let disk = list.iter().find(|x| x["id"] == "disk").unwrap();
        assert_eq!(disk["limit"], Value::Null);
        assert_eq!(signature(&f), "4|4|integrated|0|SSD|pc");
    }

    #[test]
    fn reference_full_pc() {
        let info = pc_info(
            "AMD Ryzen 5 5600 6-Core Processor",
            "NVIDIA GeForce RTX 4070",
            Some(12.0),
            "SSD NVMe",
            "32 GB",
        );
        let l = live(
            json!({"threads": 12, "cores": 6, "ram": 32.0, "battery": false, "cpu": "AMD Ryzen 5 5600 6-Core Processor", "mhz": 3500.0}),
        );
        let f = facts(&info, Some(&l), Some((2560, 1440, 144)), None);
        let (tier, list) = classify(&f);
        assert_eq!(tier, "full");
        assert!(list.iter().all(|x| x["limit"].is_null()));
        assert_eq!(signature(&f), "12|32|discrete|12|SSD|pc");
    }

    #[test]
    fn reference_balanced_pc() {
        let info = pc_info(
            "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz",
            "Intel(R) UHD Graphics 620",
            None,
            "SSD SATA",
            "8 GB",
        );
        let l = live(
            json!({"threads": 8, "cores": 4, "ram": 8.0, "battery": true, "cpu": "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz", "mhz": 1800.0}),
        );
        let f = facts(&info, Some(&l), Some((1920, 1080, 60)), None);
        let (tier, _) = classify(&f);
        assert_eq!(tier, "balanced");
        assert_eq!(signature(&f), "8|8|integrated|0|SSD|pc");
    }

    #[test]
    fn soft_render_weakens_tier_but_not_signature() {
        let info = pc_info(
            "AMD Ryzen 5 5600 6-Core Processor",
            "NVIDIA GeForce RTX 4070",
            Some(12.0),
            "SSD NVMe",
            "32 GB",
        );
        let l = live(
            json!({"threads": 12, "cores": 6, "ram": 32.0, "battery": false, "cpu": "AMD Ryzen 5 5600 6-Core Processor", "mhz": 3500.0}),
        );
        let f = facts(&info, Some(&l), Some((2560, 1440, 144)), Some("soft"));
        let (tier, _) = classify(&f);
        assert_eq!(tier, "light");
        assert_eq!(signature(&f), "12|32|discrete|12|SSD|pc");
    }

    #[test]
    fn four_strains_make_light() {
        // 4 threads slow? no: 6 threads, 4GB none... build: cpu mid (th<8), ram mid(<12), gpu mid(integrated), disk mid(HDD) -> 4 mid => light
        let info = pc_info(
            "AMD Ryzen 5 5600 6-Core Processor",
            "Intel(R) UHD Graphics 620",
            None,
            "HDD SATA",
            "8 GB",
        );
        let l = live(
            json!({"threads": 6, "cores": 6, "ram": 8.0, "battery": false, "cpu": "AMD Ryzen 5 5600 6-Core Processor", "mhz": 3500.0}),
        );
        let f = facts(&info, Some(&l), Some((1920, 1080, 60)), None);
        let (tier, _) = classify(&f);
        assert_eq!(tier, "light");
    }

    #[test]
    fn screen_strain_on_integrated_4k() {
        let info = pc_info(
            "AMD Ryzen 7 5800X 8-Core Processor",
            "Intel(R) UHD Graphics 620",
            None,
            "SSD SATA",
            "16 GB",
        );
        let l = live(
            json!({"threads": 16, "cores": 8, "ram": 16.0, "battery": false, "cpu": "AMD Ryzen 7 5800X 8-Core Processor", "mhz": 3800.0}),
        );
        let f = facts(&info, Some(&l), Some((3840, 2160, 60)), None);
        let (tier, list) = classify(&f);
        assert_eq!(tier, "balanced");
        let sc = list.iter().find(|x| x["id"] == "screen").unwrap();
        assert_eq!(sc["limit"], "mid");
        assert_eq!(sc["w"], 3840);
    }

    #[test]
    fn unknown_parts_are_question_marks_until_pc_info_exists() {
        let l = live(
            json!({"threads": 8, "cores": 4, "ram": 16.0, "battery": false, "cpu": "AMD Ryzen 7 5800X 8-Core Processor", "mhz": 3800.0}),
        );
        let f = facts(&Value::Null, Some(&l), None, None);
        assert!(!f.known);
        assert_eq!(signature(&f), "8|16|?|?|?|?");
        // known info but integrated and no vram: remembered as 0
        let info = pc_info(
            "AMD Ryzen 7 5800X 8-Core Processor",
            "Intel(R) UHD Graphics 620",
            None,
            "SSD SATA",
            "16 GB",
        );
        let f2 = facts(&info, Some(&l), None, None);
        assert_eq!(signature(&f2), "8|16|integrated|0|SSD|pc");
    }

    #[test]
    fn disk_media_parsing() {
        let mk = |t: &str| json!({"components": [{"id": "ssd", "rows": [["Type", t]]}]});
        assert_eq!(info_disk(&mk("SSD NVMe")), Some("SSD"));
        assert_eq!(info_disk(&mk("HDD SATA")), Some("HDD"));
        assert_eq!(info_disk(&mk("Unspecified SD")), None);
        assert_eq!(info_disk(&Value::Null), None);
    }

    #[test]
    fn assess_returns_contract_shape() {
        let r = assess(&[json!({"render": "soft"})]);
        assert!(r["tier"].is_string());
        assert!(r["sig"].is_string());
        assert!(r["facts"].is_array());
        assert!(r["ms"].is_number());
    }
}
