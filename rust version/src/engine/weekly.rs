//! Weekly report: once a week (after the first five days, on the configured day from 18:00) WatchTower writes
//! a short report of what the engine logged in the settings' `activity` list (freed GB, apps/drivers updated,
//! programs removed, problems fixed) plus the Health over time alert. Reports live in
//! `%APPDATA%\WatchTower\weekly\state.json`. Nothing is invented: a week with nothing to say makes no report.

use super::{health, tr, util};
use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const DUE_HOUR: u32 = 18;
const FIRST_WAIT: f64 = 5.0 * 86400.0;
const KEEP: usize = 8;
const MIN_GB: f64 = 0.05;

fn state_file() -> PathBuf {
    util::data_path(&["weekly", "state.json"])
}

fn settings() -> Value {
    Value::Object(crate::settings::load())
}

fn enabled(s: &Value) -> bool {
    s.get("weeklyReport")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// 0 = Monday ... 6 = Sunday, as Python's `weekday()`.
fn weekly_day(s: &Value) -> u32 {
    s.get("weeklyDay")
        .and_then(Value::as_u64)
        .unwrap_or(6)
        .min(6) as u32
}

fn load_state() -> Value {
    util::read_json(&state_file()).unwrap_or_else(|| json!({}))
}

fn save_state(st: &Value) {
    let _ = util::write_json(&state_file(), st);
}

fn reports(st: &Value) -> Vec<Value> {
    st.get("reports")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn num(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// The ISO-week slot: the most recent `day` at 18:00 (local) that is due at or before `now`.
fn slot(now: f64, day: u32) -> (String, f64, f64) {
    let local = Local
        .timestamp_opt(now as i64, 0)
        .single()
        .unwrap_or_else(Local::now);
    let today = local.date_naive();
    let cur_wd = today.weekday().num_days_from_monday();
    let mut diff = (cur_wd + 7 - day.min(6)) % 7;
    let mut due_date = today - Duration::days(diff as i64);
    let due_local = due_date
        .and_hms_opt(DUE_HOUR, 0, 0)
        .and_then(|naive| Local.from_local_datetime(&naive).single())
        .map(|d| d.timestamp() as f64)
        .unwrap_or(now);
    if due_local > now {
        diff += 7;
        due_date = today - Duration::days(diff as i64);
    }
    let due = due_date
        .and_hms_opt(DUE_HOUR, 0, 0)
        .and_then(|naive| Local.from_local_datetime(&naive).single())
        .map(|d| d.timestamp() as f64)
        .unwrap_or(now - 7.0 * 86400.0);
    let iso = due_date.iso_week();
    (
        format!("{}-W{:02}", iso.year(), iso.week()),
        due,
        due - 7.0 * 86400.0,
    )
}

fn iso_date(ts: f64) -> String {
    Local
        .timestamp_opt(ts as i64, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Counts from the settings' `activity` list between `start` and `end` (epoch seconds; stored in ms).
fn activity_counts(activity: Option<&Value>, start: f64, end: f64) -> (f64, i64, i64, i64, i64) {
    let mut b = 0.0f64;
    let (mut upd, mut drv, mut rm, mut fixed) = (0i64, 0i64, 0i64, 0i64);
    for e in activity.and_then(Value::as_array).into_iter().flatten() {
        let at = num(e.get("at")) / 1000.0;
        if at < start || at >= end {
            continue;
        }
        let Some(x) = e.get("x").and_then(Value::as_object) else {
            continue;
        };
        let k = x.get("k").and_then(Value::as_str).unwrap_or("");
        match k {
            "freed" => b += num(x.get("b")),
            "upd" => upd += num(x.get("n")) as i64,
            "drv" => drv += num(x.get("n")) as i64,
            "rm" => rm += num(x.get("n")) as i64,
            "fixed" => fixed += num(x.get("n")) as i64,
            _ => {}
        }
    }
    (b, upd, drv, rm, fixed)
}

fn build(
    s: &Value,
    start: f64,
    end: f64,
    now: f64,
    ident: &str,
    day: NaiveDate,
    first: NaiveDate,
) -> Option<Value> {
    let (bytes, upd, drv, rm, fixed) = activity_counts(s.get("activity"), start, end);
    let gb = bytes / (1024.0 * 1024.0 * 1024.0);
    let mut lines: Vec<Value> = Vec::new();
    if gb >= MIN_GB {
        lines.push(json!({ "k": "freed", "v": ((gb * 10.0).round() / 10.0).max(0.1) }));
    }
    if upd + drv > 0 {
        lines.push(json!({ "k": "upd", "v": { "apps": upd, "drv": drv } }));
    }
    if rm > 0 {
        lines.push(json!({ "k": "rm", "v": rm }));
    }
    if fixed > 0 {
        lines.push(json!({ "k": "fixed", "v": fixed }));
    }

    // Health headline: only a real alert from Health over time becomes a warning line + tip.
    let alert = health::alert();
    let level = alert.get("level").and_then(Value::as_str).unwrap_or("ok");
    let health_bad = (level == "warn" || level == "bad") && !alert.is_null();
    let health = if health_bad {
        json!({ "level": level, "text": alert.get("text").cloned().unwrap_or(Value::Null) })
    } else {
        json!({ "level": "ok", "text": Value::Null })
    };
    let tip = if health_bad {
        let mut v = serde_json::Map::new();
        for k in ["id", "level", "chip", "text"] {
            if let Some(x) = alert.get(k) {
                if !x.is_null() {
                    v.insert(k.into(), x.clone());
                }
            }
        }
        json!({ "k": "alert", "v": Value::Object(v) })
    } else {
        Value::Null
    };
    if lines.is_empty() && !health_bad && tip.is_null() {
        return None;
    }
    Some(json!({
        "id": ident,
        "from": first.format("%Y-%m-%d").to_string(),
        "to": day.format("%Y-%m-%d").to_string(),
        "at": now as i64,
        "seen": false,
        "lines": lines,
        "health": health,
        "tip": tip,
    }))
}

/// The last report, or null.
pub fn latest() -> Value {
    reports(&load_state())
        .into_iter()
        .next()
        .unwrap_or(Value::Null)
}

/// Mark a report as seen. `id` None means the latest. False when there is no such report.
pub fn dismiss(id: Option<&str>) -> bool {
    let mut st = load_state();
    let mut rs = reports(&st);
    let Some(hit) = rs
        .iter_mut()
        .find(|r| id.is_none() || r.get("id").and_then(Value::as_str) == id)
    else {
        return false;
    };
    if hit.get("seen").and_then(Value::as_bool) != Some(true) {
        hit["seen"] = json!(true);
        st["reports"] = Value::Array(rs);
        save_state(&st);
    }
    true
}

/// This week so far (since the last report was due), built like the real one; null when nothing to say.
pub fn preview() -> Value {
    let s = settings();
    let now = util::now_s();
    let (_id, due, _start) = slot(now, weekly_day(&s));
    let st = load_state();
    let last_end = num(st.get("lastEnd"));
    let start = due.max(last_end);
    let today = Local::now().date_naive();
    let first = Local
        .timestamp_opt(start as i64, 0)
        .single()
        .map(|d| d.date_naive())
        .unwrap_or(today);
    build(&s, start, now, now, "preview", today, first).unwrap_or(Value::Null)
}

static TICK_STARTED: AtomicBool = AtomicBool::new(false);

/// Background check (started once at app start): writes the report when a week is due and announces it.
pub fn start_tick() {
    if TICK_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    static TICK_LOCK: Mutex<()> = Mutex::new(());
    std::thread::Builder::new()
        .name("weekly".into())
        .spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            let _g = TICK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let _ = tick();
        })
        .ok();
}

/// One look: is a report due? Returns the report made, or null.
pub fn tick() -> Value {
    let s = settings();
    if !enabled(&s) {
        return Value::Null;
    }
    let now = util::now_s();
    let (id, due, start) = slot(now, weekly_day(&s));
    let mut st = load_state();
    if !st.get("since").and_then(Value::as_f64).is_some() {
        st["since"] = json!(now);
        save_state(&st);
    }
    let since = num(st.get("since"));
    let last_end = num(st.get("lastEnd"));
    if last_end >= due || now - since < FIRST_WAIT {
        return Value::Null;
    }
    let last_id = st
        .get("last")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let ident = if last_id == id {
        let d = Local
            .timestamp_opt(due as i64, 0)
            .single()
            .map(|d| d.weekday().number_from_monday())
            .unwrap_or(1);
        format!("{id}-{d}")
    } else {
        id.clone()
    };
    let day = Local
        .timestamp_opt(due as i64, 0)
        .single()
        .map(|d| d.date_naive())
        .unwrap_or_else(|| Local::now().date_naive());
    let first = Local
        .timestamp_opt(start.max(last_end) as i64, 0)
        .single()
        .map(|d| d.date_naive())
        .unwrap_or(day);
    let rep = build(&s, start.max(last_end), due, now, &ident, day, first);
    st["last"] = json!(ident);
    st["lastEnd"] = json!(due as i64);
    if let Some(rep) = &rep {
        st["lastTip"] = rep
            .get("tip")
            .and_then(|t| t.get("k"))
            .cloned()
            .unwrap_or(Value::Null);
        let mut rs = vec![rep.clone()];
        rs.extend(
            reports(&st)
                .into_iter()
                .filter(|r| r.get("id").and_then(Value::as_str) != Some(ident.as_str())),
        );
        rs.truncate(KEEP);
        st["reports"] = Value::Array(rs);
    }
    save_state(&st);
    if let Some(rep) = &rep {
        super::emit_event(
            "weekly",
            &json!({ "kind": "ready", "id": rep.get("id"), "toast": true }),
        );
        let _ = tr::t("Your week with WatchTower");
    }
    rep.unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_counts_only_structured_entries_in_range() {
        let act = json!([
            {"at": 1_000_000i64, "x": {"k": "freed", "b": 1073741824i64}},
            {"at": 2_000_000i64, "x": {"k": "upd", "n": 2}},
            {"at": 3_000_000i64, "x": {"k": "drv", "n": 1}},
            {"at": 4_000_000i64, "x": {"k": "rm", "n": 3}},
            {"at": 5_000_000i64, "text": "plain old entry"},
            {"at": 9_000_000i64, "x": {"k": "rm", "n": 9}},
        ]);
        let (b, upd, drv, rm, fixed) = activity_counts(Some(&act), 0.0, 6000.0);
        assert!((b - 1073741824.0).abs() < 1.0);
        assert_eq!((upd, drv, rm, fixed), (2, 1, 3, 0));
    }

    #[test]
    fn slot_is_due_at_or_before_now() {
        let now = util::now_s();
        let (id, due, start) = slot(now, 6);
        assert!(due <= now);
        assert!((due - start - 7.0 * 86400.0).abs() < 1.0);
        assert!(id.contains("-W"));
    }
}
