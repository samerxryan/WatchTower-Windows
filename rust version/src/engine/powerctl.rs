//! Shutting down, restarting and sleeping the PC: the scheduled action ("Shut down or restart at a time"),
//! the countdown sheet, Postpone / Cancel / Do it now, and the restart-needed notice. State lives in
//! `%APPDATA%\WatchTower\power\state.json`, matching the original `powerctl.py`.
//!
//! Rules kept from the original: nothing happens without an explicit yes except an action the user scheduled,
//! and even that shows a countdown (WARN seconds before) with Postpone and Cancel. A time that passed while
//! the PC slept is never run late. The action itself never forces programs closed (`shutdown /s /t 0`).

use super::{tr, util};
use crate::Proxy;
use chrono::Datelike;
use serde_json::{json, Value};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const WARN: i64 = 300;
const LATE: f64 = 120.0;
const MIN_COUNT: f64 = 60.0;
const WHATS: [&str; 3] = ["off", "restart", "sleep"];

#[derive(Default)]
struct Inner {
    plan: Option<Value>,
    count: Option<Value>,
    needed: Option<Value>,
    notice: Option<Value>,
    loaded: bool,
    proxy: Option<Proxy>,
}

fn inner() -> &'static Mutex<Inner> {
    static I: OnceLock<Mutex<Inner>> = OnceLock::new();
    I.get_or_init(|| Mutex::new(Inner::default()))
}

fn wake() -> &'static Condvar {
    static C: OnceLock<Condvar> = OnceLock::new();
    C.get_or_init(Condvar::new)
}

fn state_path() -> std::path::PathBuf {
    util::data_path(&["power", "state.json"])
}

fn load_locked(g: &mut Inner) {
    if g.loaded {
        return;
    }
    g.loaded = true;
    let Some(d) = util::read_json(&state_path()) else {
        return;
    };
    let ok = |x: Option<&Value>| -> Option<Value> {
        let v = x?;
        let what = v.get("what").and_then(Value::as_str).unwrap_or("");
        if WHATS.contains(&what) && v.get("at").and_then(Value::as_f64).is_some() {
            Some(v.clone())
        } else {
            None
        }
    };
    g.plan = ok(d.get("plan"));
    g.count = ok(d.get("count"));
}

fn save_locked(g: &Inner) {
    let v = json!({ "plan": g.plan, "count": g.count });
    let _ = util::write_json(&state_path(), &v);
}

pub fn emit(proxy: &Proxy, name: &str, data: &Value) {
    let script = crate::bridge::emit_script(name, data);
    let _ = proxy.send_event(crate::UserEvent::Eval(script));
}

fn emit_all(kind: &str, extra: Value) {
    let g = inner().lock().unwrap_or_else(|e| e.into_inner());
    let Some(proxy) = g.proxy.clone() else {
        return;
    };
    let mut d = json!({ "kind": kind });
    if let (Some(a), Some(b)) = (d.as_object_mut(), extra.as_object()) {
        for (k, v) in b {
            a.insert(k.clone(), v.clone());
        }
    }
    emit(&proxy, "powerctl", &d);
}

fn public_locked(g: &Inner) -> Value {
    let count = g.count.as_ref().map(|c| {
        let mut o = serde_json::Map::new();
        for k in ["what", "at", "source", "name", "postpone", "plan", "busy"] {
            o.insert(k.into(), c.get(k).cloned().unwrap_or(Value::Null));
        }
        Value::Object(o)
    });
    json!({
        "plan": g.plan,
        "count": count,
        "installing": false,
        "needed": g.needed,
        "notice": g.notice,
        "now": util::now_s(),
        "warn": WARN,
    })
}

fn changed_locked(g: &mut Inner) {
    save_locked(g);
    let p = public_locked(g);
    drop(g);
    emit_all("state", p);
    wake().notify_all();
}

fn hm_next(hm: &str, after: f64) -> Option<f64> {
    let (h, m) = hm.split_once(':')?;
    let h: i64 = h.parse().ok()?;
    let m: i64 = m.parse().ok()?;
    if !(0..24).contains(&h) || !(0..60).contains(&m) {
        return None;
    }
    let local = chrono::Local::now();
    let day = chrono::NaiveDate::from_ymd_opt(local.year(), local.month(), local.day())?;
    let naive = day.and_hms_opt(h as u32, m as u32, 0)?;
    let mut t = naive
        .and_local_timezone(chrono::Local)
        .earliest()?
        .timestamp() as f64;
    if t <= after {
        t += 86400.0;
    }
    Some(t)
}

fn valid_hm(v: &str) -> bool {
    match v.split_once(':') {
        Some((h, m)) => {
            m.len() == 2
                && h.parse::<i64>()
                    .map(|x| (0..24).contains(&x))
                    .unwrap_or(false)
                && m.parse::<i64>()
                    .map(|x| (0..60).contains(&x))
                    .unwrap_or(false)
        }
        None => false,
    }
}

fn hm_of(at: f64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(at as i64, 0)
        .single()
        .map(|d| d.format("%H:%M").to_string())
        .unwrap_or_default()
}

pub fn status() -> Value {
    let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
    load_locked(&mut g);
    public_locked(&g)
}

pub fn schedule(what: &str, mode: &str, value: Value, repeat: &str) -> Result<Value, String> {
    if !WHATS.contains(&what) {
        return Err("what".into());
    }
    let now = util::now_s();
    let (at, hm, repeat) = if mode == "in" {
        let mins = value
            .as_f64()
            .or_else(|| value.as_str().and_then(|s| s.parse::<f64>().ok()))
            .ok_or("value")?;
        if !(1.0..=1440.0).contains(&mins) {
            return Err("value".into());
        }
        (now + mins * 60.0, None, "once".to_string())
    } else if mode == "at" {
        let s = value.as_str().unwrap_or("");
        if !valid_hm(s) {
            return Err("value".into());
        }
        let at = hm_next(s, now + 30.0).ok_or("value")?;
        (
            at,
            Some(s.to_string()),
            if repeat == "daily" {
                "daily".to_string()
            } else {
                "once".to_string()
            },
        )
    } else {
        return Err("mode".into());
    };
    {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        load_locked(&mut g);
        if g.count
            .as_ref()
            .and_then(|c| c.get("plan"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            g.count = None;
        }
        g.plan = Some(json!({
            "id": util::new_bid(),
            "what": what,
            "at": at.round() as i64,
            "repeat": repeat,
            "time": hm,
            "made": now.round() as i64,
        }));
        changed_locked(&mut g);
    }
    Ok(status())
}

fn next_of_plan_locked(g: &mut Inner, after: f64) {
    let Some(plan) = g.plan.clone() else { return };
    if plan.get("repeat").and_then(Value::as_str) == Some("daily") {
        let time = plan.get("time").and_then(Value::as_str).unwrap_or("");
        if valid_hm(time) {
            if let Some(at) = hm_next(time, after + 60.0) {
                let mut p = plan;
                p["at"] = json!(at.round() as i64);
                if let Some(o) = p.as_object_mut() {
                    o.remove("handed");
                }
                g.plan = Some(p);
                return;
            }
        }
    }
    g.plan = None;
}

pub fn cancel(which: &str) -> Value {
    {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        load_locked(&mut g);
        let c = g.count.clone();
        if which == "plan" {
            if c.and_then(|c| c.get("plan").and_then(Value::as_bool)) == Some(true) {
                g.count = None;
            }
            g.plan = None;
        } else if let Some(c) = c {
            g.count = None;
            if c.get("plan").and_then(Value::as_bool) == Some(true) {
                let at = c.get("at").and_then(Value::as_f64).unwrap_or(0.0);
                next_of_plan_locked(&mut g, at);
            }
        }
        changed_locked(&mut g);
    }
    emit_all("clear", json!({}));
    wake().notify_all();
    status()
}

pub fn postpone(minutes: f64) -> Value {
    {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        load_locked(&mut g);
        let Some(c) = g.count.clone() else {
            return public_locked(&g);
        };
        if c.get("postpone").and_then(Value::as_bool) == Some(false) {
            return public_locked(&g);
        }
        let mins = if minutes == 0.0 { 10.0 } else { minutes };
        let at = (util::now_s() + mins.clamp(1.0, 120.0) * 60.0).round() as i64;
        let mut nc = c.clone();
        nc["at"] = json!(at);
        nc["shown"] = json!(false);
        nc["busy"] = json!(false);
        g.count = Some(nc);
        if c.get("plan").and_then(Value::as_bool) == Some(true) {
            if let Some(p) = g.plan.as_mut() {
                p["at"] = json!(at);
            }
        }
        changed_locked(&mut g);
    }
    emit_all("clear", json!({}));
    wake().notify_all();
    status()
}

fn execute(what: &str) -> bool {
    if what == "sleep" {
        return suspend();
    }
    let args: &[&str] = if what == "off" {
        &["/s", "/t", "0"]
    } else {
        &["/r", "/t", "0"]
    };
    util::run_ok("shutdown.exe", args, 30)
}

fn suspend() -> bool {
    #[link(name = "powrprof")]
    extern "system" {
        fn SetSuspendState(hibernate: u8, force: u8, disable_wake: u8) -> u8;
    }
    unsafe { SetSuspendState(0, 0, 0) != 0 }
}

/// Run the countdown's action now ("Do it now").
pub fn act_now() -> bool {
    let c = {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        load_locked(&mut g);
        g.count.clone()
    };
    let Some(c) = c else { return false };
    run_count(c, true);
    true
}

fn run_count(c: Value, forced: bool) {
    let what = c
        .get("what")
        .and_then(Value::as_str)
        .unwrap_or("off")
        .to_string();
    {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        if g.count.as_ref() != Some(&c) {
            if !forced {
                return;
            }
        }
        g.count = None;
        if c.get("plan").and_then(Value::as_bool) == Some(true) {
            next_of_plan_locked(&mut g, util::now_s());
        }
        changed_locked(&mut g);
    }
    emit_all("clear", json!({}));
    let _ = execute(&what);
}

pub fn restart_now() -> bool {
    {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        g.needed = None;
    }
    execute("restart")
}

pub fn dismiss() -> bool {
    let st = {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        g.needed = None;
        g.notice = None;
        public_locked(&g)
    };
    emit_all("state", st);
    true
}

/// Schedule a countdown of at least a minute (a routine's power step, the driver page's Restart in 1 minute...).
pub fn request(
    what: &str,
    seconds: f64,
    source: &str,
    name: &str,
    postpone: bool,
) -> Result<f64, String> {
    if !WHATS.contains(&what) {
        return Err("what".into());
    }
    let at = (util::now_s() + seconds.max(MIN_COUNT).round()) as i64;
    {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        load_locked(&mut g);
        g.count = Some(json!({
            "what": what, "at": at, "source": source, "name": name.chars().take(120).collect::<String>(),
            "postpone": postpone, "plan": false, "tries": 0, "shown": true,
        }));
        changed_locked(&mut g);
    }
    start_count();
    wake().notify_all();
    Ok(at as f64)
}

/// Something installed needs a restart to finish: the windows show [Restart now] [Later].
pub fn restart_needed(source: &str) {
    {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        g.needed = Some(json!({ "source": source, "at": util::now_s() }));
    }
    emit_all("needed", json!({ "source": source }));
    wake().notify_all();
}

fn show_sheet(kind: &str) {
    let proxy = inner()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .proxy
        .clone();
    if let Some(p) = proxy {
        emit(&p, "opensheet", &json!({ "kind": kind }));
    }
}

fn start_count() {
    let Some(c) = inner()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .count
        .clone()
    else {
        return;
    };
    let mut ev = json!({ "kind": "count" });
    for k in ["what", "at", "source", "name", "postpone", "plan"] {
        ev[k] = c.get(k).cloned().unwrap_or(Value::Null);
    }
    {
        let g = inner().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = g.proxy.clone() {
            emit(&p, "powerctl", &ev);
        }
    }
    show_sheet("power");
    let _ = tr::t("The PC will shut down in {n} min. Open WatchTower to postpone or cancel it.");
}

fn due_locked(g: &Inner) -> (Option<f64>, Option<&'static str>) {
    let now = util::now_s();
    if let Some(c) = &g.count {
        let at = c.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        let shown = c.get("shown").and_then(Value::as_bool).unwrap_or(true);
        if !shown {
            return (Some(at - WARN as f64 - now), Some("show"));
        }
        return (Some(at - now), Some("run"));
    }
    if let Some(p) = &g.plan {
        let at = p.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        return (Some(at - WARN as f64 - now), Some("warn"));
    }
    (None, None)
}

fn step() -> Option<f64> {
    let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
    load_locked(&mut g);
    let (wait, kind) = due_locked(&g);
    let kind = kind?;
    let now = util::now_s();
    let x = if kind == "warn" {
        g.plan.clone().unwrap_or(Value::Null)
    } else {
        g.count.clone().unwrap_or(Value::Null)
    };
    let at = x.get("at").and_then(Value::as_f64).unwrap_or(0.0);
    if now - at > LATE {
        // PC slept / app was closed through it: never run late.
        if kind != "warn" {
            g.count = None;
        }
        if kind == "warn" || x.get("plan").and_then(Value::as_bool) == Some(true) {
            next_of_plan_locked(&mut g, now);
        }
        changed_locked(&mut g);
        let what = x
            .get("what")
            .and_then(Value::as_str)
            .unwrap_or("off")
            .to_string();
        drop(g);
        emit_all("clear", json!({}));
        emit_all("missed", json!({ "what": what, "at": at }));
        return Some(0.0);
    }
    let wait = wait.unwrap_or(0.0);
    if wait > 0.0 {
        return Some(wait.min(30.0));
    }
    if kind == "run" {
        let c = g.count.clone();
        drop(g);
        if let Some(c) = c {
            run_count(c, false);
        }
        return Some(0.0);
    }
    // 'show' or 'warn': start (or reveal) the countdown.
    if kind == "warn" {
        let Some(p) = g.plan.clone() else { return None };
        g.count = Some(json!({
            "what": p.get("what"), "at": p.get("at"), "source": "plan", "name": "",
            "postpone": true, "plan": true, "tries": 0, "shown": true,
        }));
        changed_locked(&mut g);
    } else if let Some(c) = g.count.as_mut() {
        c["shown"] = json!(true);
        changed_locked(&mut g);
    }
    drop(g);
    start_count();
    Some(0.0)
}

fn timer_loop() {
    loop {
        let wait = step();
        if let Some(w) = wait {
            if w > 0.0 {
                let g = inner().lock().unwrap_or_else(|e| e.into_inner());
                let _ = wake().wait_timeout(g, Duration::from_secs_f64(w.max(0.05)));
            }
        } else {
            let g = inner().lock().unwrap_or_else(|e| e.into_inner());
            let _ = wake().wait_timeout(g, Duration::from_secs(30));
        }
        let _ = Instant::now();
    }
}

/// Called at startup: keep the proxy for emitting events and start the timer thread (existing state is
/// picked up again: a countdown that was running when the app closed shows again).
pub fn start(proxy: Proxy) {
    {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        load_locked(&mut g);
        g.proxy = Some(proxy);
        if let Some(c) = g.count.as_mut() {
            c["shown"] = json!(false);
        }
        save_locked(&g);
    }
    std::thread::Builder::new()
        .name("powerctl".into())
        .spawn(timer_loop)
        .ok();
    wake().notify_all();
}

/// True while a scheduled action or countdown waits.
pub fn pending() -> bool {
    let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
    load_locked(&mut g);
    g.plan.is_some() || g.count.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hm_validation_and_next() {
        assert!(valid_hm("23:05"));
        assert!(!valid_hm("24:00"));
        assert!(!valid_hm("9:5"));
        let t = hm_next("23:59", util::now_s()).unwrap();
        assert!(t > util::now_s());
        assert_eq!(hm_of(t), "23:59");
    }

    #[test]
    fn schedule_rejects_bad_input() {
        assert!(schedule("shutdown", "in", json!(5), "once").is_err());
        assert!(schedule("off", "in", json!(0), "once").is_err());
        assert!(schedule("off", "in", json!(2000), "once").is_err());
        assert!(schedule("off", "at", json!("bad"), "once").is_err());
        assert!(schedule("off", "sometime", json!(5), "once").is_err());
    }
}
