//! CPU temperature helper: PawnIO (the signed driver the original uses to read processor sensors through
//! LibreHardwareMonitorLib). The Rust build does not bundle the .NET library, so a live temperature is not
//! read here; what this module does provide is the real state of the PawnIO driver on this PC and the
//! winget-based "Quick install" job. UI code that needs the actual temperature falls back to Windows' own
//! thermal counters / ACPI thermal zone (see telemetry). States follow the original contract.

use super::{tr, util};
use crate::jobs::{Job, JobError};
use serde_json::{json, Value};

const WINGET_ID: &str = "namazso.PawnIO";
const PAGE: &str = "https://pawnio.eu/";
const SERVICE: &str = "PawnIO";

fn elevated() -> bool {
    crate::win::is_admin()
}

fn has_winget() -> bool {
    util::run_exe("where.exe", &["winget"], 5)
        .map(|(ok, out, _)| ok && !out.trim().is_empty())
        .unwrap_or(false)
}

/// (installed, running, version) for the PawnIO service.
fn pawnio() -> (bool, bool, Option<String>) {
    let out = util::run_exe("sc.exe", &["query", SERVICE], 5);
    let running = out
        .as_ref()
        .map(|(_, o, _)| o.contains("RUNNING"))
        .unwrap_or(false);
    // Installed: the service exists (sc query exits 0 or answers a state), or the uninstall entry exists.
    let service_exists = out
        .as_ref()
        .map(|(_, o, e)| o.contains("SERVICE_NAME") || e.contains("SERVICE_NAME"))
        .unwrap_or(false);
    let mut version = None;
    let mut installed = service_exists;
    if let Some(v) = util::reg_get_str(
        util::RegHive::Hklm,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO",
        "DisplayVersion",
    ) {
        installed = true;
        version = Some(v);
    }
    if !installed {
        if let Some(out) = util::run_ps_text(
            "if (Test-Path 'C:\\Program Files\\PawnIO\\PawnIOLib.dll') { 'yes' }",
            5,
        ) {
            if out.trim() == "yes" {
                installed = true;
            }
        }
    }
    (installed, running, version)
}

pub fn status() -> Value {
    let (installed, running, version) = pawnio();
    let el = elevated();
    let state = if !installed {
        "not_installed"
    } else if !running {
        "restart"
    } else if !el {
        "need_admin"
    } else {
        // Driver present: the .NET sensor reader is not bundled in this build; report "unavailable"
        // honestly rather than claiming a reading is on its way.
        "unavailable"
    };
    json!({
        "state": state,
        "elevated": el,
        "installed": installed,
        "running": running,
        "version": version,
        "winget": has_winget(),
        "page": PAGE,
        "dry": false,
    })
}

/// Job `lhm.install`: installs PawnIO with winget (needs administrator mode).
pub fn install(job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    if !elevated() {
        return Ok(json!({ "ok": false, "needAdmin": true }));
    }
    if !has_winget() {
        let st = status();
        return Ok(json!({
            "ok": false, "st": "error", "msg": tr::t("winget isn't available on this PC."),
            "info": Value::Null, "reboot": false, "status": st, "dry": false,
        }));
    }
    job.progress(
        Some(0.05),
        Some(&tr::t("Installing PawnIO")),
        json!({ "items": [{ "id": WINGET_ID, "name": "PawnIO", "st": "down" }] }),
        true,
    );
    let res = util::run_exe(
        "winget.exe",
        &[
            "install",
            "--id",
            WINGET_ID,
            "--exact",
            "--source",
            "winget",
            "--silent",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--disable-interactivity",
            "--no-upgrade",
        ],
        900,
    );
    let (ok, out, err) = res.unwrap_or((false, String::new(), "winget did not run".into()));
    let already = out.to_lowercase().contains("already installed")
        || out.to_lowercase().contains("no applicable update");
    let success = ok || already;
    job.progress(
        Some(1.0),
        Some(&tr::t("Installing PawnIO")),
        json!({ "items": [{ "id": WINGET_ID, "name": "PawnIO", "st": if success { "done" } else { "bad" }, "msg": if success { Value::Null } else { json!(err.chars().take(300).collect::<String>()) } }] }),
        true,
    );
    let st = status();
    let reboot = success && st["state"] == "restart";
    Ok(json!({
        "ok": success,
        "st": if success { "done" } else { "bad" },
        "msg": if success { Value::Null } else { json!(err.chars().take(300).collect::<String>()) },
        "info": Value::Null,
        "reboot": reboot,
        "status": st,
        "dry": false,
    }))
}
