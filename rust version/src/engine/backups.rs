//! Windows restore points and WatchTower-owned recovery copies.
use super::{drivers, optimizer, storage, util};
use crate::jobs::{Job, JobError};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};
use winreg::RegKey;

const SPP_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\SPP\Clients";
const SPP_SR: &str = "{09F7EDC5-294E-4180-AF6A-FB0E6A0E9513}";

pub fn is_admin() -> bool {
    crate::win::is_admin()
}
pub fn open_path(path: &str) -> bool {
    Path::new(path).exists() && crate::win::open_folder(Path::new(path))
}
pub fn reason_text(reason: &str) -> String {
    match reason {
        "needs_admin" => "Creating or changing restore points needs administrator rights.",
        "protection_off" => "System Protection is turned off for this drive.",
        "service_disabled" => "The Volume Shadow Copy service is disabled.",
        "policy" => "System Restore is disabled by policy.",
        _ => "Windows could not complete the restore point operation.",
    }
    .into()
}

pub fn create_point(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let name = args.first().and_then(Value::as_str).unwrap_or("WatchTower");
    optimizer::restore_point(job, name)
}

fn protected_entries() -> Option<Vec<String>> {
    let k = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(SPP_KEY, KEY_READ)
        .ok()?;
    k.get_value::<Vec<String>, _>(SPP_SR).ok()
}
fn parse_drive_guid(s: &str) -> Option<String> {
    let low = s.to_ascii_lowercase();
    let start = low.find("volume{")? + 7;
    let end = low[start..].find('}')? + start;
    Some(low[start..end].to_string())
}
fn protected_map() -> Option<std::collections::HashSet<String>> {
    Some(
        protected_entries()?
            .iter()
            .filter_map(|s| parse_drive_guid(s))
            .collect(),
    )
}

pub fn status(job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    job.progress(
        Some(0.05),
        Some("Reading System Protection and restore points…"),
        Value::Null,
        false,
    );
    let script = r#"$ErrorActionPreference='Stop'; $vol=@(Get-CimInstance Win32_Volume -Filter 'DriveType=3' | Where-Object {$_.DriveLetter} | ForEach-Object {[pscustomobject]@{drive=[string]$_.DriveLetter;guid=[string]$_.DeviceID;total=[uint64]$_.Capacity}}); $storage=@(); try {$storage=@(Get-CimInstance Win32_ShadowStorage | ForEach-Object {[pscustomobject]@{vol=[string]$_.Volume.DeviceID;used=[uint64]$_.UsedSpace;max=[uint64]$_.MaxSpace}})} catch {}; $points=@(); try {$points=@(Get-ComputerRestorePoint | ForEach-Object {[pscustomobject]@{seq=[int]$_.SequenceNumber;desc=[string]$_.Description;type=[int]$_.RestorePointType;t=([DateTimeOffset]$_.CreationTime).ToUnixTimeSeconds()}})} catch {}; $services=@{}; foreach($n in @('VSS','swprv','srservice')){try{$s=Get-Service -Name $n -ErrorAction Stop;$services[$n]=[string]$s.StartType}catch{$services[$n]='missing'}}; [pscustomobject]@{drives=$vol;storage=$storage;points=$points;services=$services;policy=[bool]((Get-ItemProperty 'HKLM:\SOFTWARE\Policies\Microsoft\Windows NT\SystemRestore' -ErrorAction SilentlyContinue).DisableSR)}}"#;
    let raw = util::run_ps(script, 120)
        .ok_or_else(|| JobError::Failed("Windows restore point inventory is unavailable".into()))?;
    let protected = protected_map();
    let storage = util::to_array(raw["storage"].clone());
    let mut drives = Vec::new();
    for d in util::to_array(raw["drives"].clone()) {
        let drive = util::sv(&d, "drive");
        let guid = parse_drive_guid(&util::sv(&d, "guid"));
        let st = storage
            .iter()
            .find(|s| util::sv(s, "vol").eq_ignore_ascii_case(&util::sv(&d, "guid")));
        let total = d["total"].as_u64();
        let max = st.and_then(|s| s["max"].as_u64());
        let used = st.and_then(|s| s["used"].as_u64());
        let enabled = match (&protected, guid) {
            (Some(set), Some(g)) => Some(set.contains(&g)),
            _ => None,
        };
        drives.push(json!({"drive":drive,"system":drive.eq_ignore_ascii_case(&std::env::var("SystemDrive").unwrap_or_else(|_|"C:".into())),"total":total,"enabled":enabled,"used":used,"max":max,"maxPct":if let (Some(m),Some(t))=(max,total){Some((m as f64/t.max(1) as f64*100.0).round())}else{None}}));
    }
    drives.sort_by_key(|d| !d["system"].as_bool().unwrap_or(false));
    let admin = is_admin();
    let error = if raw["points"].is_null() {
        Some("Windows did not return restore point history.")
    } else {
        None
    };
    job.progress(
        Some(1.0),
        Some("Restore point status ready"),
        Value::Null,
        true,
    );
    Ok(
        json!({"admin":admin,"systemDrive":std::env::var("SystemDrive").unwrap_or_else(|_|"C:".into()),"services":raw["services"],"policy":raw["policy"],"error":error,"drives":drives,"points":util::to_array(raw["points"].clone())}),
    )
}

pub fn protect(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    if !is_admin() {
        return Ok(json!({"ok":false,"reason":"needs_admin","msg":reason_text("needs_admin")}));
    }
    let drive = args
        .first()
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    if drive.len() != 2 || !drive.ends_with(':') || !drive.as_bytes()[0].is_ascii_alphabetic() {
        return Ok(json!({"ok":false,"reason":"failed","msg":"That drive is not available."}));
    }
    if args
        .get(1)
        .and_then(Value::as_f64)
        .is_some_and(|p| !(1.0..=50.0).contains(&p))
    {
        return Ok(
            json!({"ok":false,"reason":"failed","msg":"Restore point storage must be between 1% and 50%."}),
        );
    }
    let pct = args
        .get(1)
        .and_then(Value::as_f64)
        .unwrap_or(10.0)
        .round()
        .clamp(1.0, 50.0) as u32;
    let script = format!("$ErrorActionPreference='Stop'; Enable-ComputerRestore -Drive '{}\\' -ErrorAction Stop; [Console]::Write('enabled')", drive);
    job.progress(
        Some(0.2),
        Some("Enabling System Protection…"),
        Value::Null,
        false,
    );
    let enabled =
        util::run_ps_text(&script, 90).is_some_and(|s| s.trim().eq_ignore_ascii_case("enabled"));
    if !enabled {
        return Ok(
            json!({"ok":false,"reason":"failed","msg":"Windows did not enable System Protection."}),
        );
    }
    job.progress(
        Some(0.6),
        Some("Setting restore point storage limit…"),
        Value::Null,
        false,
    );
    let out = util::run_exe(
        "vssadmin.exe",
        &[
            "resize",
            "shadowstorage",
            &format!("/for={drive}"),
            &format!("/on={drive}"),
            &format!("/maxsize={pct}%"),
        ],
        120,
    );
    let Some((ok, text, err)) = out else {
        return Ok(json!({"ok":false,"reason":"failed","msg":"vssadmin could not start."}));
    };
    if !ok {
        return Ok(
            json!({"ok":false,"reason":"failed","msg":if err.trim().is_empty(){text.trim()}else{err.trim()}}),
        );
    }
    job.progress(
        Some(1.0),
        Some("System Protection enabled"),
        Value::Null,
        true,
    );
    Ok(json!({"ok":true,"reason":"created","msg":format!("System Protection is on for {drive}.")}))
}

pub fn delete_point(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    if !is_admin() {
        return Ok(json!({"ok":false,"reason":"needs_admin","msg":reason_text("needs_admin")}));
    }
    let seq = args
        .first()
        .and_then(Value::as_u64)
        .ok_or("Invalid restore point sequence")?;
    let script = format!(
        r#"$ErrorActionPreference='Stop'; $p=Get-ComputerRestorePoint | Where-Object {{[int]$_.SequenceNumber -eq {seq}}} | Select-Object -First 1; if(-not $p){{throw 'Restore point no longer exists'}}; $pt=[DateTimeOffset]::Parse([string]$p.CreationTime).UtcDateTime; $drive=$env:SystemDrive; $vol=[string](Get-CimInstance Win32_Volume | Where-Object {{$_.DriveLetter -eq $drive}} | Select-Object -First 1 -ExpandProperty DeviceID); if(-not $vol){{throw 'System volume could not be identified'}}; $s=@(Get-CimInstance Win32_ShadowCopy | Where-Object {{$_.VolumeName -eq $vol}} | ForEach-Object {{[pscustomobject]@{{obj=$_;delta=[Math]::Abs(($_.InstallDate.ToUniversalTime() - $pt).TotalSeconds)}}}} | Sort-Object delta); if(-not $s -or $s[0].delta -gt 30 -or ($s.Count -gt 1 -and ($s[1].delta - $s[0].delta) -lt 1)){{throw 'No unique matching shadow copy could be verified'}}; $r=Invoke-CimMethod -InputObject $s[0].obj -MethodName Delete; [pscustomobject]@{{ok=([int]$r.ReturnValue -eq 0);shadow=[string]$s[0].obj.ID;code=[int]$r.ReturnValue}} | ConvertTo-Json -Compress"#
    );
    job.progress(
        Some(0.2),
        Some("Verifying the selected restore point…"),
        Value::Null,
        false,
    );
    let result = util::run_ps(&script, 120).ok_or_else(|| {
        JobError::Failed("Windows could not verify the selected restore point".into())
    })?;
    if result["ok"] != true {
        return Ok(
            json!({"ok":false,"reason":"failed","msg":format!("Windows refused to delete the restore point (code {}).",result["code"])}),
        );
    }
    job.progress(Some(1.0), Some("Restore point deleted"), Value::Null, true);
    Ok(json!({"ok":true,"seq":seq}))
}

fn path_size(path: &Path) -> (u64, u64) {
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.is_file() {
            return (meta.len(), 1);
        }
    }
    let mut bytes = 0u64;
    let mut count = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(p) {
            for e in entries.flatten() {
                let q = e.path();
                if q.is_dir() {
                    stack.push(q)
                } else if let Ok(m) = e.metadata() {
                    bytes = bytes.saturating_add(m.len());
                    count += 1;
                }
            }
        }
    }
    (bytes, count)
}
fn optimizer_backups() -> Vec<Value> {
    let mut out = Vec::new();
    for (folder, kind) in [
        (util::data_path(&["optimizer", "services"]), "opt-services"),
        (util::data_path(&["optimizer", "registry"]), "opt-registry"),
    ] {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if !(p.is_dir()
                || p.extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("json")))
            {
                continue;
            }
            let Some(leaf) = p.file_name().map(|s| s.to_string_lossy().to_string()) else {
                continue;
            };
            let (size, count) = path_size(&p);
            let meta = std::fs::metadata(&p).ok();
            let ts = meta
                .and_then(|m| m.modified().ok())
                .map(|t| chrono::DateTime::<chrono::Utc>::from(t).timestamp() as f64)
                .unwrap_or(0.0);
            out.push(json!({"id":format!("{kind}|{leaf}"),"kind":kind,"ts":ts,"size":size,"count":count,"sample":[],"path":p}));
        }
    }
    out
}
pub fn own_backups(_job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    let drivers=util::to_array(drivers::backups()).into_iter().map(|b|json!({"id":format!("driver|{}",b["path"].as_str().unwrap_or("")),"kind":"driver","ts":0,"size":(b["gb"].as_f64().unwrap_or(0.0)*1024f64.powi(3)) as u64,"count":b["count"],"path":b["path"]})).collect::<Vec<_>>();
    Ok(json!({"optimizer":optimizer_backups(),"drivers":drivers,"quarantine":[]}))
}
pub fn delete_own(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let ids: Vec<&str> = args
        .first()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut deleted = Vec::new();
    let mut failed = Vec::new();
    let driver_rows = util::to_array(drivers::backups());
    for id in ids {
        job.check()?;
        let owned = if let Some(leaf) = id.strip_prefix("opt-services|") {
            let root = util::data_path(&["optimizer", "services"]);
            safe_child(&root, leaf).map(|path| (path, root))
        } else if let Some(leaf) = id.strip_prefix("opt-registry|") {
            let root = util::data_path(&["optimizer", "registry"]);
            safe_child(&root, leaf).map(|path| (path, root))
        } else if id.starts_with("driver|") {
            driver_rows
                .iter()
                .find(|b| format!("driver|{}", b["path"].as_str().unwrap_or("")) == id)
                .and_then(|b| b["path"].as_str().map(PathBuf::from))
                .map(|path| (path, PathBuf::from(drivers::default_backup_dir())))
        } else {
            None
        };
        let Some((path, root)) = owned else {
            failed.push(json!({"id":id,"error":"Backup is not owned by WatchTower."}));
            continue;
        };
        let outcome = storage::trash_within(&path, &root);
        if outcome["ok"] == true {
            deleted.push(json!(id));
        } else {
            failed.push(json!({"id":id,"error":outcome["error"]}));
        }
    }
    Ok(json!({"ok":failed.is_empty(),"deleted":deleted,"failed":failed}))
}
fn safe_child(root: &Path, leaf: &str) -> Option<PathBuf> {
    if leaf.is_empty() || leaf.contains(['\\', '/']) || leaf == "." || leaf == ".." {
        return None;
    }
    let root = std::fs::canonicalize(root).ok()?;
    let path = std::fs::canonicalize(root.join(leaf)).ok()?;
    (path.starts_with(&root) && path != root).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::{parse_drive_guid, safe_child};

    #[test]
    fn extracts_system_protection_volume_ids() {
        assert_eq!(
            parse_drive_guid(r"\\?\Volume{56580811-aaaa-bbbb-cccc-0123456789ab}\:(C%3A)"),
            Some("56580811-aaaa-bbbb-cccc-0123456789ab".into())
        );
        assert_eq!(parse_drive_guid("C:"), None);
    }

    #[test]
    fn backup_leaf_cannot_escape_its_owned_folder() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("copy.json"), "{}").unwrap();
        assert!(safe_child(root.path(), "copy.json").is_some());
        assert!(safe_child(root.path(), "..\\outside.json").is_none());
    }
}
