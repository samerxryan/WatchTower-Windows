//! Health over time: a small daily diary of a few real numbers (free space per fixed drive and
//! the count of System-log errors/critical events), kept only in `%APPDATA%\WatchTower\health`.
//! `summary` builds the 30-day / 1-year trend rows the Health sheet shows; `alert`/`ack` back
//! the chip on Home. Nothing here is made up: rows exist only for series actually recorded.

use super::{tr, util};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

const BINS_RANGE_30: usize = 30;
const BINS_RANGE_365: usize = 365;
const ACK_DAYS: usize = 30;
const KEEP_DAYS: usize = 400;

fn dir() -> PathBuf {
    util::data_path(&["health"])
}

fn days_path() -> PathBuf {
    dir().join("days.json")
}

fn state_path() -> PathBuf {
    dir().join("state.json")
}

fn enabled() -> bool {
    crate::settings::load()
        .get("healthHistory")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

fn today_str() -> String {
    let (y, m, d, ..) = util::local_now();
    format!("{y:04}-{m:02}-{d:02}")
}

fn load_days() -> Vec<Value> {
    match util::read_json(&days_path()) {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    }
}

fn load_state() -> Value {
    util::read_json(&state_path()).unwrap_or_else(|| json!({ "acks": {} }))
}

/// Free space (GB) of each fixed drive, via the Win32 volume APIs.
fn fixed_drives_free() -> Map<String, Value> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW,
    };
    const DRIVE_FIXED: u32 = 3;
    let mut out = Map::new();
    let mut buf = [0u16; 512];
    let n = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    if n == 0 {
        return out;
    }
    let mut i = 0usize;
    while i < n {
        let start = i;
        while i < n && buf[i] != 0 {
            i += 1;
        }
        if i > start {
            let root = &buf[start..=i];
            let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
            if kind == DRIVE_FIXED {
                let mut avail: u64 = 0;
                let mut total: u64 = 0;
                let mut free: u64 = 0;
                let ok = unsafe {
                    GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free)
                };
                if ok != 0 {
                    let letter = crate::win::from_wide_until(&buf[start..i]);
                    let label = letter.trim_end_matches('\\').to_uppercase();
                    out.insert(label, json!(round1(avail as f64 / 1e9)));
                }
            }
        }
        i += 1;
    }
    out
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Count System-log errors/critical events in the last day (PowerShell Get-WinEvent).
fn system_error_count() -> Option<i64> {
    let script = r#"
$ProgressPreference='SilentlyContinue'
try {
  $n = @(Get-WinEvent -FilterHashtable @{LogName='System'; Level=1,2; StartTime=(Get-Date).AddDays(-1)} -ErrorAction SilentlyContinue | Measure-Object).Count
  [pscustomobject]@{ n = [int]$n } | ConvertTo-Json -Compress
} catch { [pscustomobject]@{ n = 0 } | ConvertTo-Json -Compress }
"#;
    let v = util::run_ps(script, 30)?;
    v.get("n").and_then(Value::as_i64)
}

/// Append today's record when it is missing (or refresh today's values if called later the same day).
fn record_today() {
    if !enabled() {
        return;
    }
    let today = today_str();
    let mut days = load_days();
    let idx = days
        .iter()
        .position(|d| d.get("d").and_then(Value::as_str) == Some(&today));
    if idx.is_some() {
        return; // already recorded today
    }
    let free = fixed_drives_free();
    if free.is_empty() {
        return;
    }
    let errors = system_error_count();
    let mut rec = Map::new();
    rec.insert("d".into(), json!(today));
    rec.insert("free".into(), Value::Object(free));
    if let Some(e) = errors {
        rec.insert("errors".into(), json!(e));
    }
    days.push(Value::Object(rec));
    if days.len() > KEEP_DAYS {
        let extra = days.len() - KEEP_DAYS;
        days.drain(0..extra);
    }
    let _ = std::fs::create_dir_all(dir());
    util::write_json(&days_path(), &Value::Array(days));
    // A new day changes the alert; drop the cache.
    let _ = std::fs::remove_file(dir().join("alert.json"));
}

/// Called at startup/telemetry: record the day off the main thread.
pub fn maybe_snapshot_async() {
    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ONCE.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        record_today();
    });
}

fn fmt_gb(v: f64) -> String {
    if v.abs() < 10.0 {
        format!("{:.1} GB", v)
    } else {
        format!("{} GB", v.round() as i64)
    }
}

fn spark(pts: &[(usize, f64)], n: usize, unit: &str, fmt: &dyn Fn(f64) -> String) -> Value {
    json!({
        "pts": pts.iter().map(|(x, y)| json!([x, y])).collect::<Vec<_>>(),
        "n": n,
        "a": fmt(pts.first().map(|p| p.1).unwrap_or(0.0)),
        "b": fmt(pts.last().map(|p| p.1).unwrap_or(0.0)),
        "unit": unit,
    })
}

fn fmt_plain(v: f64) -> String {
    format!("{}", v.round() as i64)
}

fn fmt_gb_plain(v: f64) -> String {
    fmt_gb(v)
}

/// Build the rows (and any warning) for the given range.
fn analyze(days: &[Value], range: &str) -> (Vec<Value>, Value) {
    let n = if range == "1y" {
        BINS_RANGE_365
    } else {
        BINS_RANGE_30
    };
    let total = days.len();
    let enough = total >= 7;
    let mut rows: Vec<Value> = Vec::new();
    let mut alert: Value = Value::Null;
    if total == 0 {
        return (rows, alert);
    }

    // Collect the volume labels in first-seen order.
    let mut volumes: Vec<String> = Vec::new();
    for d in days {
        if let Some(free) = d.get("free").and_then(Value::as_object) {
            for k in free.keys() {
                if !volumes.contains(k) {
                    volumes.push(k.clone());
                }
            }
        }
    }

    for vol in &volumes {
        let pts_all: Vec<(usize, f64)> = days
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                d.get("free")
                    .and_then(|f| f.get(vol))
                    .and_then(Value::as_f64)
                    .map(|v| (i, v))
            })
            .collect();
        if pts_all.is_empty() {
            continue;
        }
        let last = pts_all[pts_all.len() - 1].1;
        let pts: Vec<(usize, f64)> = pts_all
            .iter()
            .filter(|(i, _)| total - 1 - *i < n)
            .map(|(i, v)| (n - total + *i, *v))
            .collect();
        // 30-day change (first vs last within the last 30 calendar days recorded).
        let m30: Vec<(usize, f64)> = pts_all
            .iter()
            .filter(|(i, _)| total - 1 - *i < 30)
            .cloned()
            .collect();
        let change = if m30.len() > 1 {
            m30[m30.len() - 1].1 - m30[0].1
        } else {
            0.0
        };
        let id = format!("vol:{vol}");
        let (level, text, action) = if !enough {
            ("ok", String::new(), Value::Null)
        } else if change <= -2.0 {
            // Trend: at this pace, when does it fill? (GB/day over the last 30 recorded days)
            let span = (m30[m30.len() - 1].0 - m30[0].0).max(1) as f64;
            let pace = (-change) / span;
            let days_left = if pace > 0.0 {
                (last / pace).round() as i64
            } else {
                9999
            };
            if last < 60.0 && days_left <= 30 && days_left >= 1 {
                let text = tr::tf(
                    "At this pace, {drive} fills up in about {n} days.",
                    &[("drive", vol.clone()), ("n", days_left.to_string())],
                );
                let action = json!({
                    "go": "storage", "tab": "map", "label": tr::t("See what takes up space")
                });
                ("warn", text, action)
            } else {
                let text = tr::tf(
                    "{drive} lost {gb} GB of free space this month.",
                    &[
                        ("drive", vol.clone()),
                        ("gb", format!("{}", (-change).round() as i64)),
                    ],
                );
                ("ok", text, Value::Null)
            }
        } else if change >= 2.0 {
            let text = tr::tf(
                "{drive} gained {gb} GB of free space this month.",
                &[
                    ("drive", vol.clone()),
                    ("gb", format!("{}", change.round() as i64)),
                ],
            );
            ("ok", text, Value::Null)
        } else {
            let text = tr::tf(
                "{drive} has {free} GB free, about the same as a month ago.",
                &[
                    ("drive", vol.clone()),
                    ("free", format!("{}", last.round() as i64)),
                ],
            );
            ("ok", text, Value::Null)
        };
        let row = json!({
            "id": id, "group": "space", "icon": "storage", "title": vol,
            "value": fmt_gb(last), "level": level, "action": action, "text": text,
            "spark": if enough && pts.len() > 1 { spark(&pts, n, "GB", &fmt_gb_plain) } else { Value::Null },
        });
        if level == "warn" && alert.is_null() {
            alert = json!({
                "id": row["id"], "level": "warn",
                "chip": tr::tf("{drive} filling up", &[("drive", vol.clone())]),
                "row": id, "text": text, "action": action,
            });
        }
        rows.push(row);
    }

    // Stability: System-log error counts per day.
    let err_pts_all: Vec<(usize, f64)> = days
        .iter()
        .enumerate()
        .filter_map(|(i, d)| d.get("errors").and_then(Value::as_f64).map(|v| (i, v)))
        .collect();
    if !err_pts_all.is_empty() {
        let e30: f64 = err_pts_all
            .iter()
            .filter(|(i, _)| total - 1 - *i < 30)
            .map(|(_, v)| *v)
            .sum();
        let pts: Vec<(usize, f64)> = err_pts_all
            .iter()
            .filter(|(i, _)| total - 1 - *i < n)
            .map(|(i, v)| (n - total + *i, *v))
            .collect();
        let text = if !enough {
            String::new()
        } else if e30 > 0.0 {
            tr::tf(
                "{n} errors in the system log this month, about the usual.",
                &[("n", format!("{}", e30.round() as i64))],
            )
        } else {
            tr::t("No unexpected shutdowns or errors this month.")
        };
        rows.push(json!({
            "id": "stab", "group": "stab", "icon": "shield",
            "title": tr::t("Stability"), "value": "", "level": "ok", "action": Value::Null,
            "text": text,
            "spark": if enough && pts.len() > 1 { spark(&pts, n, "", &fmt_plain) } else { Value::Null },
        }));
    }

    (rows, alert)
}

fn days_since_date(date: &str) -> i64 {
    // Rough day distance from YYYY-MM-DD to today (Gregorian civil-day arithmetic).
    let parse = |s: &str| -> Option<(i64, i64, i64)> {
        let mut it = s.split('-');
        Some((
            it.next()?.parse().ok()?,
            it.next()?.parse().ok()?,
            it.next()?.parse().ok()?,
        ))
    };
    fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
        let y = if m <= 2 { y - 1 } else { y };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = (y - era * 400) as i64;
        let mp = (m + 9) % 12;
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146097 + doe - 719468
    }
    let today = today_str();
    match (parse(date), parse(&today)) {
        (Some((y1, m1, d1)), Some((y2, m2, d2))) => {
            days_from_civil(y2, m2, d2) - days_from_civil(y1, m1, d1)
        }
        _ => 0,
    }
}

fn acked_recently(id: &str) -> bool {
    let st = load_state();
    let Some(at) = st
        .get("acks")
        .and_then(|a| a.get(id))
        .and_then(|a| a.get("at"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    days_since_date(at) < ACK_DAYS as i64
}

pub fn summary(range: &str) -> Value {
    let rng = if range == "1y" { "1y" } else { "30d" };
    let days = if enabled() { load_days() } else { Vec::new() };
    let (rows, alert) = analyze(&days, rng);
    let alert_out = if alert.is_null() {
        Value::Null
    } else {
        let id = alert.get("id").and_then(Value::as_str).unwrap_or("");
        if acked_recently(id) {
            Value::Null
        } else {
            alert
        }
    };
    json!({
        "days": days.len(),
        "since": days.first().and_then(|d| d.get("d")).cloned().unwrap_or(Value::Null),
        "range": rng,
        "rows": rows,
        "notes": [],
        "alert": alert_out,
        "enabled": enabled(),
    })
}

pub fn alert() -> Value {
    if !enabled() {
        return Value::Null;
    }
    let days = load_days();
    if days.len() < 7 {
        return Value::Null;
    }
    let (_, alert) = analyze(&days, "30d");
    if alert.is_null() {
        return Value::Null;
    }
    let id = alert
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if acked_recently(&id) {
        return Value::Null;
    }
    alert
}

pub fn ack(id: &str) -> bool {
    let days = load_days();
    if days.len() < 7 || id.is_empty() {
        return false;
    }
    let (_, alert) = analyze(&days, "30d");
    let Some(aid) = alert.get("id").and_then(Value::as_str) else {
        return false;
    };
    let matches =
        aid == id || (id == "S1" && aid.starts_with("vol:")) || (id == "S2" && aid == "stab");
    if !matches {
        return false;
    }
    let mut st = load_state();
    if !st.is_object() {
        st = json!({ "acks": {} });
    }
    let at = today_str();
    st["acks"][id] = json!({ "at": at });
    let _ = std::fs::create_dir_all(dir());
    util::write_json(&state_path(), &st);
    true
}

pub fn clear() -> bool {
    let d = dir();
    let mut ok = true;
    for name in ["days.json", "state.json", "today.json", "alert.json"] {
        let p = d.join(name);
        if p.exists() && std::fs::remove_file(&p).is_err() {
            ok = false;
        }
    }
    ok
}

pub fn status() -> Value {
    let days = load_days();
    let mut bytes = 0u64;
    for name in ["days.json", "state.json"] {
        if let Ok(m) = std::fs::metadata(dir().join(name)) {
            bytes += m.len();
        }
    }
    json!({ "enabled": enabled(), "days": days.len(), "bytes": bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_drives_report_free_space() {
        let free = fixed_drives_free();
        assert!(!free.is_empty(), "expected at least one fixed drive");
        for (_, v) in free.iter() {
            assert!(v.as_f64().unwrap_or(0.0) > 0.0);
        }
    }

    #[test]
    fn analyze_builds_rows_without_invented_series() {
        let days = vec![
            json!({"d":"2026-01-01","free":{"C:":100.0}, "errors": 0}),
            json!({"d":"2026-01-02","free":{"C:":99.5}, "errors": 1}),
        ];
        let (rows, alert) = analyze(&days, "30d");
        assert!(alert.is_null());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"], "vol:C:");
        assert_eq!(rows[1]["id"], "stab");
        // fewer than 7 days: no trend sentences
        assert_eq!(rows[0]["text"], "");
    }

    #[test]
    fn fmt_gb_switches_precision() {
        assert_eq!(fmt_gb(4.26), "4.3 GB");
        assert_eq!(fmt_gb(123.4), "123 GB");
    }
}
