//! Engine layer: the real work behind `engine(module, func, args)` and `engine_job(...)`.
//!
//! Each submodule exposes plain functions that take JSON arguments and return JSON values;
//! jobs take `&mut Job` and stream progress before returning a result. Long jobs run on
//! worker threads (see `jobs.rs`) and never block the UI thread. Anything this backend does not
//! implement answers with an honest error instead of made-up data.

pub mod backups;
pub mod benchmark;
pub mod debloat;
pub mod drivers;
pub mod health;
pub mod lhm;
pub mod monitor;
pub mod optimizer;
pub mod pcfit;
pub mod powerctl;
pub mod privacy;
pub mod profiles;
pub mod remover;
pub mod storage;
pub mod system;
pub mod tr;
pub mod updater;
pub mod util;
pub mod weekly;

use crate::jobs::{self, Job, JobError};
use crate::Proxy;
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

static PROXY: OnceLock<Mutex<Option<Proxy>>> = OnceLock::new();

/// Remember the event-loop proxy so engine code on any thread can push `SH.emit(name, data)` events.
pub fn init(proxy: Proxy) {
    if let Ok(mut g) = PROXY.get_or_init(|| Mutex::new(None)).lock() {
        *g = Some(proxy);
    }
}

/// Push an event to the page: `SH.emit(name, data)`.
pub fn emit_event(name: &str, data: &Value) {
    let Some(m) = PROXY.get() else { return };
    let p = m.lock().ok().and_then(|g| g.clone());
    if let Some(p) = p {
        let script = crate::bridge::emit_script(name, data);
        let _ = p.send_event(crate::UserEvent::Eval(script));
    }
}

/// Dispatch a synchronous engine call. Unknown modules/functions return an honest error.
pub fn call(module: &str, func: &str, args: &[Value], _proxy: &Proxy) -> Result<Value, String> {
    match (module, func) {
        // --- system / health / pcfit
        ("system", "pc_info_fresh") => Ok(crate::pc_info::pc_info_fresh()),
        ("system", "health") => Ok(crate::pc_info::health_summary()),
        ("system", "displays") => Ok(Value::Array(crate::pc_info::displays())),
        ("system", "counts") => Ok(system::counts()),
        ("system", "screen_thumb") => Ok(system::screen_thumb(
            args.first().and_then(Value::as_i64).unwrap_or(0),
            args.get(1).and_then(Value::as_i64).unwrap_or(480),
        )),
        ("health", "summary") => Ok(health::summary(
            args.first().and_then(Value::as_str).unwrap_or("30d"),
        )),
        ("health", "alert") => Ok(health::alert()),
        ("health", "ack") => Ok(json!(health::ack(
            args.first().and_then(Value::as_str).unwrap_or("")
        ))),
        ("health", "clear") => Ok(json!(health::clear())),
        ("health", "status") => Ok(health::status()),
        ("pcfit", "assess") => Ok(crate::engine::pcfit::assess(args)),

        // --- optimizer (super optimizer)
        ("optimizer", "perf_read") => Ok(optimizer::perf_read()),
        ("optimizer", "perf_set") => optimizer::perf_set(
            args.first().and_then(Value::as_str).unwrap_or(""),
            args.get(1).and_then(Value::as_str).unwrap_or(""),
        ),
        ("optimizer", "startup_set") => {
            let ids: Vec<String> = args
                .first()
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let enabled = args.get(1).and_then(Value::as_bool).unwrap_or(false);
            optimizer::startup_set(&ids, enabled)
        }
        ("optimizer", "services_list") => Ok(optimizer::services_list()),
        ("optimizer", "services_apply") => Ok(optimizer::services_apply(
            args.first().unwrap_or(&Value::Null),
        )),
        ("optimizer", "services_undo") => {
            optimizer::services_undo(args.first().and_then(Value::as_str).unwrap_or(""))
        }
        ("optimizer", "registry_undo") => {
            optimizer::registry_undo(args.first().and_then(Value::as_str).unwrap_or(""))
        }
        ("optimizer", "open_location") => Ok(json!(optimizer::open_location(
            args.first().and_then(Value::as_str).unwrap_or("")
        ))),
        ("optimizer", "open_startup_page") => Ok(optimizer::open_startup_page()),
        ("optimizer", "boot_info") => Ok(optimizer::boot_info()),
        ("optimizer", "bg_set") => optimizer::bg_set(
            args.first().and_then(Value::as_str).unwrap_or(""),
            args.get(1).and_then(Value::as_str).unwrap_or(""),
        ),
        ("optimizer", "power_plan_set") => {
            optimizer::power_plan_set(args.first().and_then(Value::as_str).unwrap_or(""))
        }
        ("optimizer", "startup_icons") => {
            let srcs = args
                .first()
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            Ok(optimizer::startup_icons(&srcs))
        }
        ("optimizer", "registry_backups_exist") => Ok(json!(optimizer::registry_backups_exist())),

        // --- debloat
        ("debloat", "tweaks_list") => Ok(debloat::tweaks_list()),
        ("debloat", "tweak_undo") => {
            debloat::tweak_undo(args.first().and_then(Value::as_str).unwrap_or(""))
        }
        ("debloat", "history") => Ok(debloat::history()),
        ("debloat", "open_store") => {
            debloat::open_store(args.first().and_then(Value::as_str).unwrap_or(""))
        }

        // --- privacy and security
        ("privacy", "cached") => Ok(privacy::cached()),
        ("privacy", "tracking_read") => Ok(privacy::tracking_read()),
        ("privacy", "tracking_set") => {
            let ids: Vec<String> = match args.first() {
                Some(Value::Array(a)) => a
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                Some(Value::String(s)) => vec![s.clone()],
                _ => vec![],
            };
            privacy::tracking_set(&ids, args.get(1).and_then(Value::as_bool).unwrap_or(false))
        }
        ("privacy", "history") => Ok(privacy::history(
            args.first().and_then(Value::as_u64).unwrap_or(30) as usize,
        )),
        ("privacy", "undo") => privacy::undo(args.first().and_then(Value::as_str).unwrap_or("")),
        ("privacy", "fix") => privacy::fix(
            args.first().and_then(Value::as_str).unwrap_or(""),
            args.get(1).unwrap_or(&Value::Null),
        ),
        ("privacy", "permissions") => Ok(privacy::permissions()),
        ("privacy", "perm_live") => Ok(privacy::perm_live()),
        ("privacy", "network") => privacy::network(),
        ("privacy", "open_location") => Ok(json!(privacy::open_location(
            args.first().and_then(Value::as_str).unwrap_or("")
        ))),
        ("privacy", "open_uri") => Ok(json!(privacy::open_uri(
            args.first().and_then(Value::as_str).unwrap_or("")
        ))),
        ("privacy", "persist_set") => privacy::persist_set(
            args.first().and_then(Value::as_str).unwrap_or(""),
            args.get(1).and_then(Value::as_bool).unwrap_or(false),
            args.get(2)
                .and_then(Value::as_str)
                .unwrap_or("Startup item"),
        ),
        ("privacy", "trust_list") => Ok(privacy::trust_list()),
        ("privacy", "trust_ident") => {
            privacy::trust_ident(args.first().and_then(Value::as_str).unwrap_or(""))
        }
        ("privacy", "trust_add") => privacy::trust_add(
            args.first().and_then(Value::as_str).unwrap_or(""),
            args.get(1).unwrap_or(&Value::Null),
        ),
        ("privacy", "trust_remove") => {
            privacy::trust_remove(args.first().and_then(Value::as_str).unwrap_or(""))
        }
        ("privacy", "trust_restore") => {
            privacy::trust_restore(args.first().unwrap_or(&Value::Null))
        }
        ("privacy", "refresh_idents") => privacy::refresh_idents(),
        ("privacy", "icons") => Ok(privacy::icons(
            args.first()
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        )),

        // --- installed device drivers
        ("drivers", "is_admin") => Ok(json!(drivers::is_admin())),
        ("drivers", "list_drivers") => {
            drivers::list_drivers(args.first().and_then(Value::as_bool).unwrap_or(false))
        }
        ("drivers", "problems") => drivers::problems(),
        ("drivers", "driver_versions") => {
            drivers::driver_versions(args.first().and_then(Value::as_str).unwrap_or(""))
        }
        ("drivers", "default_backup_dir") => Ok(json!(drivers::default_backup_dir())),
        ("drivers", "backups") => Ok(drivers::backups()),
        ("drivers", "history") => drivers::history(),
        ("drivers", "last_search") => Ok(drivers::last_search()),
        ("drivers", "store_packages") => Ok(drivers::store_packages(
            args.first().and_then(Value::as_bool).unwrap_or(false),
        )),
        ("drivers", "pick_folder") => {
            Ok(drivers::pick_folder(args.first().and_then(Value::as_str))
                .map(|s| json!(s))
                .unwrap_or(Value::Null))
        }
        ("drivers", "open_folder") => Ok(json!(drivers::open_folder(
            args.first().and_then(Value::as_str).unwrap_or("")
        ))),
        ("drivers", "restart") => {
            drivers::restart(args.first().and_then(Value::as_f64).unwrap_or(60.0))
        }
        ("drivers", "cancel_restart") => Ok(json!(drivers::cancel_restart())),

        // --- installed program inventory
        ("remover", "init") => Ok(remover::init()),
        ("remover", "programs") => remover::programs(),
        ("remover", "details") => {
            remover::details(args.first().and_then(Value::as_str).unwrap_or(""))
        }
        ("remover", "open_path") => Ok(json!(remover::open_path(
            args.first().and_then(Value::as_str).unwrap_or("")
        ))),
        ("remover", "export_programs") => remover::export_programs(),
        ("remover", "search_web") => {
            let name = args.first().and_then(Value::as_str).unwrap_or("");
            if name.is_empty() || name.len() > 256 {
                Err("Invalid program name".into())
            } else {
                let query: String = name
                    .bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() {
                            (b as char).to_string()
                        } else {
                            format!("%{b:02X}")
                        }
                    })
                    .collect();
                Ok(json!(crate::open_url(&format!(
                    "https://www.google.com/search?q={query}"
                ))))
            }
        }

        // --- System Protection and WatchTower backup management
        ("backups", "is_admin") => Ok(json!(backups::is_admin())),
        ("backups", "open_path") => Ok(json!(backups::open_path(
            args.first().and_then(Value::as_str).unwrap_or("")
        ))),
        ("backups", "reason_text") => Ok(json!(backups::reason_text(
            args.first().and_then(Value::as_str).unwrap_or("failed")
        ))),

        // --- update checks and actions
        ("updater", "status") => Ok(updater::status()),
        ("updater", "open_system_updates") => Ok(json!(updater::open_system_updates())),
        ("updater", "open_log") => Ok(json!(updater::open_log(
            args.first().and_then(Value::as_str).unwrap_or(""),
            args.get(1).and_then(Value::as_bool).unwrap_or(false)
        ))),
        ("updater", "close_held") => updater::close_held(
            args.first().and_then(Value::as_str).unwrap_or(""),
            args.get(1).unwrap_or(&Value::Null),
        ),
        ("updater", "notes") => updater::notes(args.first().and_then(Value::as_str).unwrap_or("")),
        ("updater", "icon_for") => Ok(updater::icon_for(
            args.first().and_then(Value::as_str).unwrap_or(""),
        )),
        ("updater", "pin") => updater::pin(args.first().and_then(Value::as_str).unwrap_or("")),
        ("updater", "unpin") => updater::unpin(args.first().and_then(Value::as_str).unwrap_or("")),
        ("updater", "set_pause") => {
            updater::set_pause(args.first().and_then(Value::as_u64).unwrap_or(0) as u32)
        }
        ("updater", "store_auto") => Ok(updater::store_auto()),
        ("updater", "set_store_auto") => {
            updater::set_store_auto(args.first().and_then(Value::as_bool).unwrap_or(false))
        }

        // --- weekly report
        ("weekly", "latest") => Ok(weekly::latest()),
        ("weekly", "preview") => Ok(weekly::preview()),
        ("weekly", "dismiss") => Ok(json!(weekly::dismiss(args.first().and_then(Value::as_str)))),

        // --- power control
        ("powerctl", "status") => Ok(powerctl::status()),
        ("powerctl", "schedule") => powerctl::schedule(
            args.first().and_then(Value::as_str).unwrap_or(""),
            args.get(1).and_then(Value::as_str).unwrap_or("at"),
            args.get(2).cloned().unwrap_or(Value::Null),
            args.get(3).and_then(Value::as_str).unwrap_or("once"),
        ),
        ("powerctl", "cancel") => Ok(powerctl::cancel(
            args.first().and_then(Value::as_str).unwrap_or("count"),
        )),
        ("powerctl", "postpone") => Ok(powerctl::postpone(
            args.first().and_then(|v| v.as_f64()).unwrap_or(10.0),
        )),
        ("powerctl", "act_now") => Ok(json!(powerctl::act_now())),
        ("powerctl", "restart_now") => Ok(json!(powerctl::restart_now())),
        ("powerctl", "dismiss") => Ok(json!(powerctl::dismiss())),

        // --- profile switching
        ("profiles", "state") => Ok(profiles::state(
            args.first().and_then(Value::as_bool).unwrap_or(false),
            args.get(1).and_then(Value::as_bool).unwrap_or(false),
        )),
        ("profiles", "candidates") => Ok(profiles::candidates(
            args.first().and_then(Value::as_bool).unwrap_or(false),
        )),
        ("profiles", "restore") => Ok(profiles::restore(
            args.first().and_then(Value::as_bool).unwrap_or(true),
        )),

        // --- CPU temperature driver helper
        ("lhm", "status") => Ok(lhm::status()),

        // --- live monitor
        ("monitor", "processes") => {
            let known: Vec<String> = args
                .first()
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_lowercase()))
                        .collect()
                })
                .unwrap_or_default();
            Ok(monitor::processes(&known))
        }
        ("monitor", "prepare") => Ok(json!(monitor::prepare())),
        ("monitor", "icons") => {
            let specs = args
                .first()
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let budget = args.get(1).and_then(Value::as_f64).unwrap_or(1.5);
            Ok(monitor::icons(&specs, budget))
        }
        ("monitor", "end_process") => Ok(monitor::end_process(
            args.first().and_then(Value::as_str).unwrap_or(""),
        )),
        ("monitor", "open_location") => Ok(json!(monitor::open_location(
            args.first().and_then(Value::as_str).unwrap_or(""),
        ))),
        ("monitor", "memory_info") => Ok(monitor::memory_info()),
        ("monitor", "gpu_info") => Ok(monitor::gpu_info()),
        ("monitor", "disks") => Ok(monitor::disks()),
        ("monitor", "network") => Ok(monitor::network()),
        ("monitor", "public_ip") => Ok(monitor::public_ip()),
        ("monitor", "dns_test") => Ok(monitor::dns_test(args.first().and_then(Value::as_str))),
        ("monitor", "set_dns") => Ok(monitor::set_dns(
            args.first().and_then(Value::as_str).unwrap_or(""),
            args.get(1).and_then(Value::as_str).unwrap_or(""),
        )),
        ("monitor", "dns_undo") => Ok(monitor::dns_undo(
            args.first().and_then(Value::as_str).unwrap_or(""),
        )),
        ("monitor", "battery_report") => Ok(monitor::battery_report()),
        ("monitor", "health") => Ok(monitor::health()),

        // --- storage checker
        ("storage", "info") => storage::info(),
        ("storage", "types") => storage::types(),
        ("storage", "largest") => storage::largest(args),
        ("storage", "last_scan") => Ok(storage::last_scan(args)),
        ("storage", "compare") => storage::compare(),
        ("storage", "published") => Ok(storage::published()),
        ("storage", "view") => storage::view(args),
        ("storage", "reveal") => Ok(storage::reveal(args)),
        ("storage", "can_delete") => Ok(storage::can_delete(args)),
        ("storage", "trash") => Ok(storage::trash(args)),
        ("storage", "trash_copy") => Ok(storage::trash_copy(args)),
        ("storage", "restore") => Ok(storage::restore(args)),
        ("storage", "pick_folder") => Ok(storage::pick_folder()),
        ("storage", "drives") => Ok(Value::Array(storage::drives())),

        // --- benchmark
        ("benchmark", "drives") => Ok(Value::Array(benchmark::drives())),
        ("benchmark", "score_gpu") => Ok(benchmark::score_gpu_call(args)),
        ("benchmark", "overall") => Ok(benchmark::overall_call(args)),
        ("benchmark", "history") => Ok(benchmark::history()),
        ("benchmark", "save_run") => benchmark::save_run(args.first().unwrap_or(&Value::Null)),
        ("benchmark", "delete_run") => {
            let id = args.first().and_then(Value::as_str).unwrap_or("");
            Ok(benchmark::delete_run(id))
        }
        ("benchmark", "clear_history") => Ok(benchmark::clear_history()),

        _ => Err(format!(
            "{module}.{func} is not implemented in the Rust backend yet"
        )),
    }
}

/// Start a background job. Returns the job id (the worker's messages arrive via `SH.emit('job')`).
pub fn job(proxy: &Proxy, module: &str, func: &str, args: &[Value]) -> Result<Value, String> {
    let name = format!("{module}.{func}");
    let args: Vec<Value> = args.to_vec();

    macro_rules! start {
        ($runner:expr) => {{
            let runner = $runner;
            let id = jobs::spawn(proxy.clone(), &name, move |job: &mut Job| runner(job, &args));
            Ok(json!({ "ok": true, "id": id }))
        }};
    }

    match (module, func) {
        ("storage", "scan") => start!(storage::scan_job),
        ("storage", "duplicates") => start!(storage::duplicates_job),
        ("benchmark", "cpu") => start!(benchmark::cpu),
        ("benchmark", "memory") => start!(benchmark::memory),
        ("benchmark", "disk") => start!(benchmark::disk),
        ("benchmark", "network") => start!(benchmark::network),
        ("benchmark", "stress_cpu") => start!(benchmark::stress_cpu),
        ("profiles", "apply") => start!(profiles::apply),
        ("lhm", "install") => start!(lhm::install),

        // --- optimizer jobs
        ("optimizer", "clean_scan") => start!(|job: &mut Job, a: &[Value]| optimizer::clean_scan(
            job,
            a.first().unwrap_or(&Value::Null)
        )),
        ("optimizer", "clean") => start!(|job: &mut Job, a: &[Value]| {
            let ids: Vec<String> = a
                .first()
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let opts = a.get(1).unwrap_or(&Value::Null);
            optimizer::clean(job, &ids, opts)
        }),
        ("optimizer", "startup_list") => {
            start!(|job: &mut Job, _a: &[Value]| optimizer::startup_list(job))
        }
        ("optimizer", "registry_scan") => {
            start!(|job: &mut Job, _a: &[Value]| optimizer::registry_scan(job))
        }
        ("optimizer", "registry_fix") => start!(|job: &mut Job, a: &[Value]| {
            let ids: Vec<String> = a
                .first()
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            optimizer::registry_fix(job, &ids)
        }),
        ("optimizer", "repair") => start!(|job: &mut Job, a: &[Value]| {
            let rid = a.first().and_then(Value::as_str).unwrap_or("");
            let unattended = a.get(1).and_then(Value::as_bool).unwrap_or(false);
            optimizer::repair(job, rid, unattended)
        }),
        ("optimizer", "restore_point") => {
            start!(|job: &mut Job, a: &[Value]| optimizer::restore_point(
                job,
                a.first().and_then(Value::as_str).unwrap_or("WatchTower")
            ))
        }
        ("optimizer", "services_undo_job") => {
            start!(|job: &mut Job, a: &[Value]| optimizer::services_undo_job(
                job,
                a.first().and_then(Value::as_str).unwrap_or("")
            ))
        }
        ("optimizer", "registry_undo_job") => {
            start!(|job: &mut Job, a: &[Value]| optimizer::registry_undo_job(
                job,
                a.first().and_then(Value::as_str).unwrap_or("")
            ))
        }

        // --- debloat jobs
        ("debloat", "apps_scan") => start!(|job: &mut Job, _a: &[Value]| debloat::apps_scan(job)),
        ("debloat", "apply") => start!(|job: &mut Job, a: &[Value]| debloat::apply(
            job,
            a.first().unwrap_or(&Value::Null)
        )),
        ("debloat", "reinstall") => start!(|job: &mut Job, a: &[Value]| debloat::reinstall(
            job,
            a.first().and_then(Value::as_str).unwrap_or("")
        )),
        ("debloat", "undo_all") => start!(|job: &mut Job, _a: &[Value]| debloat::undo_all(job)),

        // --- privacy and security jobs
        ("privacy", "protection") => start!(privacy::protection),
        ("privacy", "persistence") => start!(privacy::persistence),
        ("privacy", "perm_details") => start!(privacy::perm_details),
        ("privacy", "quick_scan") => start!(privacy::quick_scan),

        // --- installed device drivers
        ("drivers", "search") => start!(drivers::search),
        ("drivers", "install") => start!(drivers::install),
        ("drivers", "export") => start!(drivers::export),
        ("drivers", "restore_backup") => start!(drivers::restore_backup),
        ("drivers", "delete_backup") => start!(drivers::delete_backup),
        ("drivers", "set_enabled") => start!(drivers::set_enabled),
        ("drivers", "remove_device") => start!(drivers::remove_device),
        ("drivers", "rollback") => start!(drivers::rollback),
        ("drivers", "delete_packages") => start!(drivers::delete_packages),

        // --- remover actions that require a safe uninstall/quarantine lifecycle
        ("remover", "uninstall") => start!(remover::uninstall),
        ("remover", "batch_uninstall") => start!(remover::batch_uninstall),
        ("remover", "remove") => Err(
            "Remover quarantine is unavailable: file move/restore tracking is not implemented"
                .into(),
        ),
        ("remover", "background") => Err("Remover background scan is unavailable".into()),
        ("remover", "scan") => Err("Remover leftover scan is unavailable".into()),
        ("remover", "quarantine_restore") => {
            Err("Remover quarantine restore is unavailable".into())
        }

        // --- backups jobs
        ("backups", "status") => start!(backups::status),
        ("backups", "create_point") => start!(backups::create_point),
        ("backups", "protect") => start!(backups::protect),
        ("backups", "delete_point") => start!(backups::delete_point),
        ("backups", "own_backups") => start!(backups::own_backups),
        ("backups", "delete_own") => start!(backups::delete_own),
        ("updater", "scan_apps") => start!(updater::scan_apps),
        ("updater", "scan_windows") => start!(updater::scan_windows),
        ("updater", "scan_dev") => start!(updater::scan_dev),
        ("updater", "install") => start!(updater::install),

        _ => Err(format!(
            "{module}.{func} is not implemented in the Rust backend yet"
        )),
    }
}

#[allow(dead_code)]
fn _assert_job_error_is_send(_: JobError) {}
