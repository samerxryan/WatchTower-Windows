//! Safe installed-program discovery for the Windows remover UI.
//!
//! Uninstall commands are registry-provided executable input. Until they can be launched with a
//! well-defined process/job lifecycle, this module exposes inventory and inspection only.
use crate::engine::util;
use crate::jobs::{Job, JobError};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use winreg::enums::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
};
use winreg::RegKey;

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

pub fn init() -> Value {
    json!({"settings":{"quarantine_days":14},"capabilities":{"uninstall":true,"quarantine":false},"reason":"Normal and supported quiet uninstall are available. Forced cleanup and quarantine are unavailable."})
}

fn val(key: &RegKey, name: &str) -> String {
    key.get_value::<String, _>(name)
        .unwrap_or_default()
        .trim()
        .to_string()
}

pub fn programs() -> Result<Value, String> {
    let roots = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE];
    let views = [KEY_WOW64_64KEY, KEY_WOW64_32KEY];
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for root in roots {
        for view in views {
            let Ok(parent) =
                RegKey::predef(root).open_subkey_with_flags(UNINSTALL, KEY_READ | view)
            else {
                continue;
            };
            for name in parent.enum_keys().flatten() {
                let Ok(k) = parent.open_subkey_with_flags(&name, KEY_READ) else {
                    continue;
                };
                let display = val(&k, "DisplayName");
                if display.is_empty() || k.get_value::<u32, _>("SystemComponent").unwrap_or(0) == 1
                {
                    continue;
                }
                let id = format!(
                    "{}\\{}\\{}",
                    if root == HKEY_CURRENT_USER {
                        "HKCU"
                    } else {
                        "HKLM"
                    },
                    view,
                    name
                );
                if !seen.insert(id.clone()) {
                    continue;
                }
                let cmd = val(&k, "QuietUninstallString");
                let cmd = if cmd.is_empty() {
                    val(&k, "UninstallString")
                } else {
                    cmd
                };
                let size = k.get_value::<u32, _>("EstimatedSize").unwrap_or(0) as u64 * 1024;
                let loc = val(&k, "InstallLocation");
                let publisher = val(&k, "Publisher");
                let version = val(&k, "DisplayVersion");
                let date = val(&k, "InstallDate");
                let protected = display.to_ascii_lowercase().contains("microsoft edge")
                    || display.to_ascii_lowercase().contains("webview2");
                rows.push(json!({"id":id,"name":display,"publisher":publisher,"version":version,"date":date,"size":size,"location":loc,"source":"win","protected":{"value":protected,"label":if protected {"Windows component"}else{""},"no_force":protected},"can_quiet":!val(&k,"QuietUninstallString").is_empty(),"no_uninstaller":cmd.is_empty(),"broken":false,"orphan":false,"kind_label":"Windows installer"}));
            }
        }
    }
    rows.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .to_lowercase()
            .cmp(&b["name"].as_str().unwrap_or("").to_lowercase())
    });
    if rows.is_empty() {
        return Err("Windows returned no installed desktop programs".into());
    }
    Ok(json!(rows))
}

pub fn details(id: &str) -> Result<Value, String> {
    let parts: Vec<&str> = id.splitn(3, '\\').collect();
    if parts.len() != 3 || !["HKCU", "HKLM"].contains(&parts[0]) || parts[2].contains(['\\', '/']) {
        return Err("Invalid installed-program ID".into());
    }
    let root = if parts[0] == "HKCU" {
        HKEY_CURRENT_USER
    } else {
        HKEY_LOCAL_MACHINE
    };
    let view = if parts[1] == (KEY_WOW64_32KEY as u32).to_string() {
        KEY_WOW64_32KEY
    } else if parts[1] == (KEY_WOW64_64KEY as u32).to_string() {
        KEY_WOW64_64KEY
    } else {
        return Err("Invalid registry view".into());
    };
    let path = format!("{UNINSTALL}\\{}", parts[2]);
    let k = RegKey::predef(root)
        .open_subkey_with_flags(path, KEY_READ | view)
        .map_err(|_| "Program entry is no longer available")?;
    Ok(
        json!({"id":id,"name":val(&k,"DisplayName"),"publisher":val(&k,"Publisher"),"version":val(&k,"DisplayVersion"),"location":val(&k,"InstallLocation"),"command":val(&k,"UninstallString"),"quietCommand":val(&k,"QuietUninstallString")}),
    )
}

fn registry_entry(id: &str) -> Result<(RegKey, String), String> {
    let parts: Vec<&str> = id.splitn(3, '\\').collect();
    if parts.len() != 3 || !["HKCU", "HKLM"].contains(&parts[0]) || parts[2].contains(['\\', '/']) {
        return Err("Invalid installed-program ID".into());
    }
    let root = if parts[0] == "HKCU" {
        HKEY_CURRENT_USER
    } else {
        HKEY_LOCAL_MACHINE
    };
    let view = if parts[1] == (KEY_WOW64_32KEY as u32).to_string() {
        KEY_WOW64_32KEY
    } else if parts[1] == (KEY_WOW64_64KEY as u32).to_string() {
        KEY_WOW64_64KEY
    } else {
        return Err("Invalid registry view".into());
    };
    let path = format!("{UNINSTALL}\\{}", parts[2]);
    let key = RegKey::predef(root)
        .open_subkey_with_flags(path, KEY_READ | view)
        .map_err(|_| "Program entry is no longer available")?;
    let name = val(&key, "DisplayName");
    if name.is_empty() {
        return Err("Program entry has no display name".into());
    }
    Ok((key, name))
}

fn split_windows_command(line: &str) -> Result<Vec<String>, String> {
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
    if line.trim().is_empty() || line.len() > 32_768 || line.contains('\0') {
        return Err("Uninstaller command is empty or invalid".into());
    }
    let wide = crate::win::wide(line);
    let mut count = 0;
    let ptr = unsafe { CommandLineToArgvW(wide.as_ptr(), &mut count) };
    if ptr.is_null() || count <= 0 {
        return Err("Windows could not parse the registered uninstaller command".into());
    }
    let result = unsafe {
        let parts = std::slice::from_raw_parts(ptr, count as usize);
        let values = parts
            .iter()
            .map(|p| {
                let mut n = 0;
                while *(*p).add(n) != 0 {
                    n += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(*p, n))
            })
            .collect::<Vec<_>>();
        windows_sys::Win32::Foundation::LocalFree(ptr.cast());
        values
    };
    if result.is_empty() || result[0].is_empty() {
        return Err("Registered uninstaller has no executable".into());
    }
    Ok(result)
}

pub fn uninstall(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let id = args.first().and_then(Value::as_str).unwrap_or("");
    let (key, name) = registry_entry(id).map_err(JobError::Failed)?;
    let opts = args.get(1).unwrap_or(&Value::Null);
    let mode = opts.get("mode").and_then(Value::as_str).unwrap_or("normal");
    if mode == "forced" {
        return Err(JobError::Failed("Forced removal is unavailable because safe leftover scanning and undo are not implemented".into()));
    }
    let restore = opts
        .get("restore_point")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let restore_result = if restore {
        job.progress(
            Some(0.01),
            Some("Creating a restore point before uninstall…"),
            json!({"step":"restore","status":"running"}),
            true,
        );
        match super::optimizer::restore_point(job, &format!("WatchTower before removing {name}")) {
            Ok(v) => {
                let ok = v["ok"] == true;
                job.progress(Some(0.1), Some(if ok {"Restore point created"} else {"Continuing without a restore point"}), json!({"step":"restore","status":if ok {"done"} else {"warn"},"detail":v["msg"]}), true);
                v
            }
            Err(JobError::Cancelled) => return Err(JobError::Cancelled),
            Err(_) => {
                job.progress(Some(0.1), Some("Continuing without a restore point"), json!({"step":"restore","status":"warn","detail":"Windows could not create a restore point."}), true);
                Value::Null
            }
        }
    } else {
        Value::Null
    };
    let registered = if mode == "quiet" {
        val(&key, "QuietUninstallString")
    } else {
        String::new()
    };
    let line = if registered.is_empty() {
        val(&key, "UninstallString")
    } else {
        registered
    };
    if line.is_empty() {
        return Err(JobError::Failed(
            "This program has no registered uninstaller".into(),
        ));
    }
    let mut argv = split_windows_command(&line).map_err(JobError::Failed)?;
    let exe_name = Path::new(&argv[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if exe_name == "msiexec.exe" || exe_name == "msiexec" {
        for arg in argv.iter_mut().skip(1) {
            if arg.len() > 2 && arg.get(..2).is_some_and(|s| s.eq_ignore_ascii_case("/i")) {
                *arg = format!("/X{}", &arg[2..]);
                break;
            }
            if arg.len() > 2 && arg.get(..2).is_some_and(|s| s.eq_ignore_ascii_case("-i")) {
                *arg = format!("/X{}", &arg[2..]);
                break;
            }
        }
        if mode == "quiet"
            && !argv
                .iter()
                .any(|a| a.eq_ignore_ascii_case("/qn") || a.eq_ignore_ascii_case("/quiet"))
        {
            argv.push("/qn".into());
        }
    }
    job.check()?;
    job.progress(
        Some(0.12),
        Some("Starting the registered uninstaller…"),
        json!({"step":"uninstall","status":"running","name":name}),
        false,
    );
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .spawn()
        .map_err(|e| JobError::Failed(format!("Could not start the uninstaller: {e}")))?;
    loop {
        if job.cancelled() {
            return Ok(
                json!({"cancelled":true,"abandoned":true,"uninstall":{"ok":false},"scan":{"key":id,"items":[],"supported":false,"reason":"The uninstaller is still running; leftover scanning was not started."},"name":name}),
            );
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(JobError::Failed(format!(
                        "The uninstaller for {name} exited with {status}"
                    )));
                }
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(350)),
            Err(e) => {
                return Err(JobError::Failed(format!(
                    "Could not monitor the uninstaller: {e}"
                )))
            }
        }
    }
    job.progress(
        Some(1.0),
        Some("Uninstaller finished"),
        json!({"step":"uninstall","status":"done","name":name}),
        true,
    );
    Ok(
        json!({"ok":true,"uninstall":{"ok":true,"lingering":[]},"restorePoint":restore_result,"scan":{"key":id,"items":[],"supported":false,"reason":"Leftover scanning and quarantine are unavailable in this build."},"name":name}),
    )
}

pub fn batch_uninstall(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let ids: Vec<&str> = args
        .first()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if ids.is_empty() {
        return Ok(json!({"results":[]}));
    }
    let quiet = args
        .get(1)
        .and_then(|v| v.get("quiet"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let restore = args
        .get(1)
        .and_then(|v| v.get("restore_point"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let restore_result = if restore {
        job.progress(
            Some(0.01),
            Some("Creating one restore point before uninstalling…"),
            json!({"step":"restore","status":"running"}),
            true,
        );
        match super::optimizer::restore_point(job, "WatchTower before batch uninstall") {
            Ok(v) => {
                let ok = v["ok"] == true;
                job.progress(Some(0.1), Some(if ok {"Restore point created"} else {"Continuing without a restore point"}), json!({"step":"restore","status":if ok {"done"} else {"warn"},"detail":v["msg"]}), true);
                v
            }
            Err(JobError::Cancelled) => return Err(JobError::Cancelled),
            Err(_) => {
                job.progress(Some(0.1), Some("Continuing without a restore point"), json!({"step":"restore","status":"warn","detail":"Windows could not create a restore point."}), true);
                Value::Null
            }
        }
    } else {
        Value::Null
    };
    let mut results = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        job.check()?;
        job.progress(
            Some(i as f64 / ids.len() as f64),
            Some("Uninstalling selected programs…"),
            json!({"pid":id,"status":"running","stage":"uninstall"}),
            false,
        );
        let r = uninstall(
            job,
            &[
                json!(id),
                json!({"mode":if quiet {"quiet"} else {"normal"},"restore_point":false}),
            ],
        );
        match r {
            Ok(value) if value["cancelled"] == true => {
                results.push(json!({"program":{"id":id,"name":value["name"]},"cancelled":true,"abandoned":true,"scan":value["scan"]}));
                break;
            }
            Ok(value) => results.push(json!({"program":{"id":id,"name":value["name"]},"uninstall":{"ok":true},"scan":value["scan"]})),
            Err(JobError::Cancelled) => return Err(JobError::Cancelled),
            Err(JobError::Failed(e)) => results.push(json!({"program":{"id":id,"name":"Selected program"},"error":e})),
        }
    }
    job.progress(
        Some(1.0),
        Some("Selected uninstallers finished"),
        json!({"done":results.len()}),
        true,
    );
    Ok(json!({"results":results,"restorePoint":restore_result}))
}

pub fn open_path(path: &str) -> bool {
    let p = Path::new(path);
    p.is_dir() && crate::win::open_folder(p)
}

pub fn export_programs() -> Result<Value, String> {
    let rows = programs()?;
    let path = util::data_path(&["remover", "installed-programs.json"]);
    if !util::write_json(&path, &rows) {
        return Err("Could not save installed-program inventory".into());
    }
    Ok(json!(path.to_string_lossy()))
}

pub fn unsupported(action: &str) -> Result<Value, String> {
    Err(format!("Remover {action} is unavailable: this build does not yet safely manage uninstall process trees or quarantine data"))
}

#[cfg(test)]
mod tests {
    use super::split_windows_command;

    #[test]
    fn splits_quoted_uninstaller_executable_and_arguments() {
        let parts =
            split_windows_command(r#""C:\Program Files\Vendor\remove.exe" /quiet "a b""#).unwrap();
        assert_eq!(parts[0], r"C:\Program Files\Vendor\remove.exe");
        assert_eq!(parts[1], "/quiet");
        assert_eq!(parts[2], "a b");
    }
}
