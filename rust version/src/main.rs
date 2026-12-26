#![recursion_limit = "256"]
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod assets;
mod bridge;
mod engine;
mod jobs;
mod pc_info;
mod settings;
mod telemetry;
mod win;

use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Window, WindowBuilder};
use wry::WebViewBuilder;

pub type Proxy = tao::event_loop::EventLoopProxy<UserEvent>;

#[derive(Debug, Clone)]
pub enum UserEvent {
    Eval(String),
    Zoom(f64),
    Reply {
        id: String,
        ok: bool,
        payload: Value,
    },
    Telemetry(Value),
}

struct AppState {
    visible: AtomicBool,
    quitting: AtomicBool,
    tray_on_close: AtomicBool,
    tele: Arc<telemetry::TelemetryConfig>,
    last_keyboard: Mutex<Instant>,
}

fn hwnd_of(window: &Window) -> isize {
    use tao::platform::windows::WindowExtWindows;
    window.hwnd() as isize
}

fn arg_str(args: &[Value], i: usize) -> &str {
    args.get(i).and_then(Value::as_str).unwrap_or("")
}

fn arg_bool(args: &[Value], i: usize) -> bool {
    args.get(i).and_then(Value::as_bool).unwrap_or(false)
}

fn set_autostart(enabled: bool) -> bool {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = match hkcu.open_subkey_with_flags(
        r"Software\Microsoft\Windows\CurrentVersion\Run",
        KEY_READ | KEY_WRITE,
    ) {
        Ok(k) => k,
        Err(_) => return false,
    };
    if !enabled {
        let _ = key.delete_value("WatchTower");
        return true;
    }
    let exe = std::env::current_exe().ok();
    let Some(exe) = exe else {
        return false;
    };
    let cmd = format!("\"{}\" --tray", exe.display());
    key.set_value("WatchTower", &cmd).is_ok()
}

fn open_url(url: &str) -> bool {
    let ok = url.starts_with("http://")
        || url.starts_with("https://")
        || url.starts_with("ms-settings:");
    if !ok {
        return false;
    }
    use std::os::windows::process::CommandExt;
    std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .creation_flags(0x0800_0000)
        .spawn()
        .is_ok()
}

fn run_tool(name: &str) -> bool {
    let (prog, args): (&str, Vec<&str>) = match name {
        "taskmgr" => ("taskmgr.exe", vec![]),
        "control" => ("control.exe", vec![]),
        "settings" => ("cmd", vec!["/C", "start", "", "ms-settings:"]),
        "display" => ("cmd", vec!["/C", "start", "", "ms-settings:display"]),
        "sound" => ("cmd", vec!["/C", "start", "", "ms-settings:sound"]),
        "network" => ("cmd", vec!["/C", "start", "", "ms-settings:network"]),
        "storage" => ("cmd", vec!["/C", "start", "", "ms-settings:storagesense"]),
        "apps" => ("cmd", vec!["/C", "start", "", "ms-settings:appsfeatures"]),
        "about" => ("cmd", vec!["/C", "start", "", "ms-settings:about"]),
        "updates" => ("cmd", vec!["/C", "start", "", "ms-settings:windowsupdate"]),
        "security" => ("cmd", vec!["/C", "start", "", "windowsdefender://"]),
        "device_manager" | "devmgmt" => ("devmgmt.msc", vec![]),
        "diskmgmt" => ("diskmgmt.msc", vec![]),
        "services" => ("services.msc", vec![]),
        "eventvwr" => ("eventvwr.msc", vec![]),
        "resmon" => ("resmon.exe", vec![]),
        "perfmon" => ("perfmon.exe", vec![]),
        "msinfo32" => ("msinfo32.exe", vec![]),
        "dxdiag" => ("dxdiag.exe", vec![]),
        "cmd" => ("cmd.exe", vec![]),
        "powershell" => ("powershell.exe", vec![]),
        "regedit" => ("regedit.exe", vec![]),
        "cleanmgr" => ("cleanmgr.exe", vec![]),
        "mdsched" => ("mdsched.exe", vec![]),
        "snippingtool" => ("snippingtool.exe", vec![]),
        "calc" => ("calc.exe", vec![]),
        "notepad" => ("notepad.exe", vec![]),
        _ => return false,
    };
    use std::os::windows::process::CommandExt;
    if prog.ends_with(".msc") {
        return std::process::Command::new("mmc.exe")
            .arg(prog)
            .spawn()
            .is_ok();
    }
    let mut cmd = std::process::Command::new(prog);
    cmd.args(args);
    // Shell links through cmd /C start (settings pages, control panel) must not flash a console.
    if prog == "cmd" && cmd.get_args().next().map(|a| a == "/C").unwrap_or(false) {
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn().is_ok()
}

fn info_value() -> Value {
    let modules = json!({
        "home": true, "monitor": true, "storage": true, "benchmark": true,
        "optimizer": true, "tester": true, "autopilot": false, "drivers": true,
        "remover": true, "updater": true, "hangar": false, "privacy": true, "backups": true
    });
    let features = json!({
        "customChrome": true, "admin": true, "settings.alwaysAdmin": false,
        "autostart": true, "selfUpdate": false, "taskbarProgress": true,
        "profiles": true, "cpuTempOffer": true, "monitor.dns": true,
        "monitor.batteryReport": true, "storage.fastScan": false, "storage.restore": true,
        "health": true, "health.restorePoints": true, "weekly": true, "backups": true,
        "settings.tools": true, "power": true, "trayPanel": false, "widget": false,
        "trayFree": false, "monitor.health": true, "health.antivirus": false,
        "updater.winget": engine::updater::has_winget(), "updater.store": false, "updater.components": false,
        "updater.dev": false, "hangar.scope": false, "optimizer.services": true,
        "optimizer.registry": true, "optimizer.repair": true, "optimizer.performance": true,
        "optimizer.debloat": true, "privacy.tracking": true, "privacy.persistence": true,
        "privacy.quickScan": true, "remover.uninstall": true, "remover.quarantine": false,
        "remover.forced": false,
        "remover.watch": false, "remover.hunter": false,
        "remover.restorePoint": true, "sensors.cpuTemp": false
    });
    json!({
        "version": "4.3.0",
        "codename": "KOSMOS",
        "admin": win::is_admin(),
        "portable": false,
        "adminTask": false,
        "alwaysAdmin": false,
        "appsLight": Value::Null,
        "platform": "windows",
        "caps": {
            "os": "windows",
            "osName": "Windows",
            "modules": modules,
            "features": features
        }
    })
}

fn handle_call(
    call: bridge::Call,
    proxy: &Proxy,
    state: &Arc<AppState>,
    window: &Arc<Window>,
) -> Option<(String, bool, Value)> {
    let m = call.method.as_str();
    let args = &call.args;
    let reply = |payload: Value| Some((call.id.clone(), true, payload));
    let err = |msg: String| Some((call.id.clone(), false, json!({"error": msg})));

    match m {
        "engine" => {
            let module = arg_str(args, 0).to_string();
            let func = arg_str(args, 1).to_string();
            let eargs = args
                .get(2)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let proxy2 = proxy.clone();
            let id = call.id.clone();
            std::thread::spawn(move || {
                let result = engine::call(&module, &func, &eargs, &proxy2);
                let (ok, payload) = match result {
                    Ok(data) => (true, json!({"ok": true, "data": data})),
                    Err(e) => (true, json!({"ok": false, "error": e})),
                };
                let _ = proxy2.send_event(UserEvent::Reply { id, ok, payload });
            });
            None
        }
        "engine_job" => {
            let module = arg_str(args, 0).to_string();
            let func = arg_str(args, 1).to_string();
            let eargs = args
                .get(2)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            match engine::job(proxy, &module, &func, &eargs) {
                Ok(v) => reply(v),
                Err(e) => reply(json!({"ok": false, "error": e})),
            }
        }
        "jobs_running" => reply(jobs::running()),
        "job_cancel" => reply(json!(jobs::cancel(arg_str(args, 0)))),
        "pc_info" => {
            let id = call.id.clone();
            let proxy2 = proxy.clone();
            std::thread::spawn(move || {
                let v = pc_info::pc_info();
                let _ = proxy2.send_event(UserEvent::Reply {
                    id,
                    ok: true,
                    payload: v,
                });
            });
            None
        }
        "settings_get" => reply(Value::Object(settings::load())),
        "settings_set" => {
            let patch = args.get(0).cloned().unwrap_or(Value::Null);
            let _saved = settings::merge_patch(&patch);
            if let Some(obj) = patch.as_object() {
                if let Some(on) = obj.get("startWithWindows").and_then(Value::as_bool) {
                    let _ = set_autostart(on);
                }
                if let Some(ms) = obj.get("teleRate").and_then(Value::as_u64) {
                    state.tele.set_rate(ms);
                }
                if let Some(on) = obj.get("measurePing").and_then(Value::as_bool) {
                    state.tele.set_ping_on(on);
                }
            }
            reply(json!(true))
        }
        "reset_settings" => {
            let old = settings::load();
            settings::reset();
            let _ = set_autostart(false);
            reply(Value::Object(old))
        }
        "export_settings" => {
            let picked = rfd::FileDialog::new()
                .set_title("Export WatchTower settings")
                .set_file_name("watchtower-settings.json")
                .add_filter("JSON", &["json"])
                .save_file();
            let Some(path) = picked else {
                return reply(Value::Null);
            };
            match settings::export_to(&path) {
                Ok(_) => reply(json!(path.to_string_lossy().to_string())),
                Err(_) => reply(Value::Null),
            }
        }
        "import_settings" => {
            let picked = rfd::FileDialog::new()
                .set_title("Import WatchTower settings")
                .add_filter("JSON", &["json"])
                .pick_file();
            let Some(path) = picked else {
                return reply(Value::Null);
            };
            match std::fs::read_to_string(&path) {
                Ok(text) => match serde_json::from_str::<Value>(&text) {
                    Ok(v) if v.is_object() => {
                        let saved = settings::merge_patch(&v);
                        if let Some(on) = saved.get("startWithWindows").and_then(Value::as_bool) {
                            let _ = set_autostart(on);
                        }
                        reply(v)
                    }
                    _ => reply(json!(false)),
                },
                Err(_) => reply(json!(false)),
            }
        }
        "open_data_dir" => {
            let dir = settings::data_dir();
            let _ = std::fs::create_dir_all(&dir);
            reply(json!(win::open_folder(&dir)))
        }
        "open_url" => reply(json!(open_url(arg_str(args, 0)))),
        "run_tool" => reply(json!(run_tool(arg_str(args, 0)))),
        "info" => reply(info_value()),
        "project_stats" => reply(json!({ "files": 0, "lines": 0, "bytes": 0 })),
        "phase" => reply(json!(true)),
        "log_js_error" => {
            let msg = arg_str(args, 0);
            if !msg.is_empty() {
                eprintln!("[ui] {msg}");
            }
            reply(json!(true))
        }
        "ui_ready" => {
            state.visible.store(true, Ordering::Relaxed);
            window.set_visible(true);
            reply(json!(true))
        }
        "view_check" => reply(json!(win::refresh_client(hwnd_of(window)))),
        "set_zoom" => {
            let factor = args
                .first()
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .clamp(0.75, 2.0);
            let _ = proxy.send_event(UserEvent::Zoom(factor));
            reply(json!(true))
        }
        "set_color_mode" => reply(json!(win::set_dark_frame(
            hwnd_of(window),
            arg_bool(args, 0)
        ))),
        "notify_activity" => reply(json!(false)),
        "taskbar_progress" => reply(json!(win::taskbar_progress(
            hwnd_of(window),
            arg_str(args, 0),
            args.get(1).and_then(Value::as_f64).unwrap_or(0.0)
        ))),
        "get_tray_icon" => reply(Value::Null),
        "set_tray_ready" | "tray_menu" | "tray_panel" | "tray_close" => reply(json!(false)),
        "resume_take" => {
            let path = settings::data_dir().join("resume-ticket.json");
            let value = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .unwrap_or(Value::Null);
            let _ = std::fs::remove_file(path);
            reply(value)
        }
        "resume_clear" => {
            let path = settings::data_dir().join("resume-ticket.json");
            reply(json!(!path.exists() || std::fs::remove_file(path).is_ok()))
        }
        "widget_start" | "widget_set" | "widget_update" | "widget_show" | "widget_hide"
        | "widget_close" | "widget_set_visible" | "widget_drag_size" | "widget_drag_resize"
        | "widget_resize" | "widget_toggle" | "widget_mode" | "widget_limits" | "panel_go"
        | "panel_hide" | "desktop_drop" | "clean_now" => reply(json!(false)),
        "widget_get" | "widget_is_open" => reply(Value::Null),
        "widget_pick_folder" => {
            let path = rfd::FileDialog::new()
                .set_title("Choose widget folder")
                .pick_folder();
            reply(
                path.map(|p| json!(p.to_string_lossy().to_string()))
                    .unwrap_or(Value::Null),
            )
        }
        "dismiss" | "postpone" | "act_now" | "restart_now" | "schedule" | "cancel" | "status" => {
            let result = match m {
                "dismiss" => Ok(json!(engine::powerctl::dismiss())),
                "postpone" => Ok(engine::powerctl::postpone(
                    args.first().and_then(Value::as_f64).unwrap_or(10.0),
                )),
                "act_now" => Ok(json!(engine::powerctl::act_now())),
                "restart_now" => Ok(json!(engine::powerctl::restart_now())),
                "schedule" => engine::powerctl::schedule(
                    arg_str(args, 0),
                    arg_str(args, 1),
                    args.get(2).cloned().unwrap_or(Value::Null),
                    args.get(3).and_then(Value::as_str).unwrap_or("once"),
                ),
                "cancel" => Ok(engine::powerctl::cancel(arg_str(args, 0))),
                _ => Ok(engine::powerctl::status()),
            };
            match result {
                Ok(v) => reply(v),
                Err(e) => err(e),
            }
        }
        "tele_rate" => {
            let ms = args.get(0).and_then(Value::as_u64).unwrap_or(1000);
            state.tele.set_rate(ms);
            if let Some(lite) = args.get(1).and_then(Value::as_bool) {
                state.tele.set_lite(lite);
            }
            reply(json!(true))
        }
        "relaunch_admin" => {
            let extra = args
                .get(0)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.to_string())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let ok = win::relaunch_elevated(&extra);
            if ok {
                std::process::exit(0);
            }
            reply(json!(ok))
        }
        "touch_keyboard" => {
            let mut last = state
                .last_keyboard
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if last.elapsed() > Duration::from_millis(500) {
                *last = Instant::now();
                let _ = win::show_touch_keyboard();
            }
            reply(json!(true))
        }
        "screen_thumb" => reply(Value::Null),
        "page_free" => {
            let path = settings::data_dir().join("resume-ticket.json");
            let Some(ticket) = args.first().filter(|v| v.is_object()) else {
                return reply(json!(false));
            };
            let Ok(bytes) = serde_json::to_vec(ticket) else {
                return reply(json!(false));
            };
            if bytes.len() > 32_768 {
                return reply(json!(false));
            }
            let tmp = path.with_extension("tmp");
            let ok = std::fs::write(&tmp, bytes)
                .and_then(|_| std::fs::rename(&tmp, &path))
                .is_ok();
            reply(json!(ok))
        }
        "win_state" => reply(json!({"max": window.is_maximized(), "frameless": true})),
        "win_drag" => {
            win::drag_window(hwnd_of(window));
            reply(json!(true))
        }
        "win_resize" => {
            let ok = win::resize_window(hwnd_of(window), arg_str(args, 0));
            reply(json!(ok))
        }
        "win_toggle_max" => {
            if window.is_maximized() {
                window.set_maximized(false);
            } else {
                window.set_maximized(true);
            }
            reply(json!(true))
        }
        "win_min" => {
            window.set_minimized(true);
            reply(json!(true))
        }
        "win_close" => {
            if state.tray_on_close.load(Ordering::Relaxed) {
                window.set_visible(false);
                state.visible.store(false, Ordering::Relaxed);
            } else {
                state.quitting.store(true, Ordering::Relaxed);
                std::process::exit(0);
            }
            reply(json!(true))
        }
        "quit" => {
            state.quitting.store(true, Ordering::Relaxed);
            std::process::exit(0);
        }
        "show_main" => {
            window.set_visible(true);
            window.set_minimized(false);
            window.set_focus();
            state.visible.store(true, Ordering::Relaxed);
            reply(json!(true))
        }
        "set_autostart" => {
            let on = arg_bool(args, 0);
            let ok = set_autostart(on);
            reply(json!(ok))
        }
        "set_always_admin" => {
            let on = arg_bool(args, 0);
            if on {
                // A preference without the administrator scheduled task would be misleading.
                return reply(json!(false));
            }
            let mut patch = Map::new();
            patch.insert("alwaysAdmin".into(), json!(false));
            let _ = settings::merge_patch(&Value::Object(patch));
            reply(json!(true))
        }
        _ => {
            // Unknown API method: keep UI alive; log for diagnostics.
            eprintln!("[api] unhandled method: {m}");
            reply(Value::Null)
        }
    }
}

fn main() {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = Arc::new(
        WindowBuilder::new()
            .with_title("WatchTower")
            .with_inner_size(LogicalSize::new(1600.0, 960.0))
            .with_min_inner_size(LogicalSize::new(1024.0, 576.0))
            .with_decorations(false)
            .with_transparent(false)
            .with_visible(false)
            .build(&event_loop)
            .expect("failed to create window"),
    );

    let state = Arc::new(AppState {
        visible: AtomicBool::new(false),
        quitting: AtomicBool::new(false),
        tray_on_close: AtomicBool::new(false),
        tele: Arc::new(telemetry::TelemetryConfig::new(1000)),
        last_keyboard: Mutex::new(Instant::now() - Duration::from_secs(10)),
    });

    // Start telemetry sampler and the engine background helpers (events, power timer, weekly, health).
    telemetry::spawn_sampler(proxy.clone(), state.tele.clone());
    engine::init(proxy.clone());
    engine::powerctl::start(proxy.clone());
    engine::weekly::start_tick();
    engine::health::maybe_snapshot_async();
    if engine::profiles::restore_left_over() {
        engine::emit_event("profile", &engine::profiles::state(false, false));
    }

    let handler_proxy = proxy.clone();
    let handler_state = state.clone();
    let handler_window = window.clone();
    // Keep WebView2's browser profile out of the install folder, so the app works when installed
    // under Program Files (read-only for a non-elevated user) and upgrades never leave caches behind.
    let webview_data = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(settings::data_dir)
        .join("WatchTower")
        .join("webview");
    let _ = std::fs::create_dir_all(&webview_data);
    let mut web_context = wry::WebContext::new(Some(webview_data));

    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_transparent(false)
        .with_background_color((6, 10, 20, 255))
        .with_custom_protocol("sh".to_string(), move |_id, req| {
            assets::http_response(req.uri().to_string().as_str())
        })
        .with_initialization_script(bridge::INIT_SCRIPT)
        .with_ipc_handler(move |req: wry::http::Request<String>| {
            let body = req.body().clone();
            let Some(call) = bridge::parse_call(&body) else {
                return;
            };
            if let Some((id, ok, payload)) =
                handle_call(call, &handler_proxy, &handler_state, &handler_window)
            {
                let _ = handler_proxy.send_event(UserEvent::Reply { id, ok, payload });
            }
        })
        .with_url("sh://localhost/index.html")
        .build(&window)
        .expect("failed to create webview");

    let webview = Arc::new(Mutex::new(webview));

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::Eval(js)) => {
                if let Ok(wv) = webview.lock() {
                    let _ = wv.evaluate_script(&js);
                }
            }
            Event::UserEvent(UserEvent::Reply { id, ok, payload }) => {
                let script = bridge::resolve_script(&id, ok, &payload);
                if let Ok(wv) = webview.lock() {
                    let _ = wv.evaluate_script(&script);
                }
            }
            Event::UserEvent(UserEvent::Telemetry(sample)) => {
                let script = telemetry::push_script(&sample);
                if let Ok(wv) = webview.lock() {
                    let _ = wv.evaluate_script(&script);
                }
            }
            Event::UserEvent(UserEvent::Zoom(factor)) => {
                if let Ok(wv) = webview.lock() {
                    let _ = wv.zoom(factor);
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if state.quitting.load(Ordering::Relaxed) {
                    *control_flow = ControlFlow::Exit;
                } else {
                    // Honor tray-on-close if set, otherwise exit.
                    if state.tray_on_close.load(Ordering::Relaxed) {
                        window.set_visible(false);
                        state.visible.store(false, Ordering::Relaxed);
                    } else {
                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
            _ => {}
        }
    });
}
