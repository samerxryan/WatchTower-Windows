//! Windows device-driver inventory, Windows Update search, and driver backup operations.
//!
//! Device-changing work is admin-gated. Package deletion and exact rollback are refused where the
//! available Windows interfaces cannot prove that the selected package is unused or exact.
use super::util;
use crate::jobs::{Job, JobError};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn docs_dir() -> PathBuf {
    let script = r#"$p=(Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders' -ErrorAction SilentlyContinue).Personal; if (-not $p) {$p=Join-Path $env:USERPROFILE 'Documents'}; [Console]::Write($p)"#;
    let p = util::run_ps_text(script, 6)
        .unwrap_or_default()
        .trim()
        .to_string();
    if p.is_empty() {
        PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Documents")
    } else {
        PathBuf::from(p)
    }
}
pub fn default_backup_dir() -> String {
    docs_dir()
        .join("WatchTower")
        .join("Driver backups")
        .to_string_lossy()
        .to_string()
}
fn data_dir() -> PathBuf {
    util::data_path(&["drivers"])
}
fn last_path() -> PathBuf {
    data_dir().join("last-search.json")
}
pub fn is_admin() -> bool {
    crate::win::is_admin()
}

pub fn list_drivers(_fresh: bool) -> Result<Value, String> {
    let script = r#"$ErrorActionPreference='Stop'; $states=@{}; Get-CimInstance Win32_PnPEntity | ForEach-Object {$states[[string]$_.DeviceID]=[int]$_.ConfigManagerErrorCode}; @(Get-CimInstance Win32_PnPSignedDriver | Where-Object {$_.DeviceName -and $_.DriverVersion} | ForEach-Object {[pscustomobject]@{name=[string]$_.DeviceName;cls=[string]$_.DeviceClass;provider=[string]$_.DriverProviderName;version=[string]$_.DriverVersion;date=$(if($_.DriverDate){$_.DriverDate.ToString('yyyy-MM-dd')}else{''});inf=[string]$_.InfName;hw=$_.HardwareID;instance=[string]$_.DeviceID;maker=[string]$_.Manufacturer;service=[string]$_.DriverName;signed=[bool]$_.IsSigned;code=$states[[string]$_.DeviceID]}}) | ConvertTo-Json -Depth 4 -Compress"#;
    let rows =
        util::run_ps(script, 90).ok_or("Windows could not read the signed driver inventory")?;
    let mut out = Vec::new();
    for (n, d) in util::to_array(rows).iter().enumerate() {
        let code = d["code"].as_i64();
        let provider = util::sv(d, "provider");
        out.push(json!({"id":format!("d{n}"),"name":d["name"],"cls":if d["cls"].is_null(){json!("OTHER")}else{json!(util::sv(d,"cls").to_uppercase())},"provider":provider,"version":d["version"],"date":d["date"],"inbox":provider.eq_ignore_ascii_case("Microsoft")&&util::sv(d,"date").starts_with("2006-06-2"),"inf":d["inf"],"service":d["service"],"hw":d["hw"],"instance":d["instance"],"maker":d["maker"],"status":if code==Some(22){"off"}else if code.is_some_and(|c|c!=0){"err"}else{"ok"},"code":code,"signed":d["signed"]}));
    }
    Ok(json!(out))
}

pub fn problems() -> Result<Value, String> {
    let script = r#"$ErrorActionPreference='SilentlyContinue'; $rows=@(Get-CimInstance Win32_PnPEntity | Where-Object {$_.ConfigManagerErrorCode -ne 0} | ForEach-Object {[pscustomobject]@{id=[string]$_.PNPDeviceID;name=[string]$_.Name;code=[int]$_.ConfigManagerErrorCode;status=[string]$_.Status;cls=[string]$_.PNPClass}}); $errors=@($rows | Where-Object {$_.code -ne 22}); $disabled=@($rows | Where-Object {$_.code -eq 22}); [pscustomobject]@{errors=$errors;disabled=$disabled} | ConvertTo-Json -Depth 4 -Compress"#;
    let v = util::run_ps(script, 60).ok_or("Windows could not read Plug and Play device status")?;
    let errors: Vec<Value> = util::to_array(v["errors"].clone())
        .into_iter()
        .map(|mut x| {
            x["why"] = json!(match x["code"].as_i64().unwrap_or(-1) {
                1 => "Device is not configured correctly.",
                10 => "The device could not start.",
                28 => "No driver is installed for this device.",
                31 => "Windows could not load the required driver.",
                39 => "The driver is missing or damaged.",
                _ => "Windows reported a device configuration error.",
            });
            x
        })
        .collect();
    Ok(
        json!({"errors":errors,"disabled":util::to_array(v["disabled"].clone()),"ghosts":[],"ghostsSupported":false}),
    )
}

pub fn driver_versions(instance: &str) -> Result<Value, String> {
    let rows = util::to_array(list_drivers(true)?);
    let d = rows
        .iter()
        .find(|x| x["instance"].as_str() == Some(instance))
        .ok_or("No installed driver was found for this device")?;
    Ok(
        json!([{"inf":d["inf"],"version":d["version"],"date":d["date"],"provider":d["provider"],"current":true,"exactRollbackAvailable":false}]),
    )
}

fn backup_candidates() -> Vec<PathBuf> {
    let base = PathBuf::from(default_backup_dir());
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&base) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() && !p.join(".partial").exists() && count_inf(&p) > 0 {
                out.push(p);
            }
        }
    }
    out.sort_by_key(|p| std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok()));
    out
}
fn count_inf(path: &Path) -> usize {
    let mut n = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(p) else {
            continue;
        };
        for e in entries.flatten() {
            let q = e.path();
            if q.is_dir() {
                stack.push(q)
            } else if q.extension().is_some_and(|x| x.eq_ignore_ascii_case("inf")) {
                n += 1
            }
        }
    }
    n
}
fn dir_bytes(path: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(p) else {
            continue;
        };
        for e in entries.flatten() {
            let q = e.path();
            if q.is_dir() {
                stack.push(q)
            } else {
                total += e.metadata().map(|m| m.len()).unwrap_or(0)
            }
        }
    }
    total
}
pub fn backups() -> Value {
    json!(backup_candidates().iter().map(|p|json!({"path":p,"count":count_inf(p),"gb":(dir_bytes(p) as f64/1024f64.powi(3)*100.0).round()/100.0,"date":p.metadata().and_then(|m|m.modified()).ok().map(|t|chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d").to_string()).unwrap_or_default()})).collect::<Vec<_>>())
}
pub fn open_folder(path: &str) -> bool {
    let p = Path::new(path);
    p.is_dir() && crate::win::open_folder(p)
}
pub fn pick_folder(initial: Option<&str>) -> Option<String> {
    let mut dialog = rfd::FileDialog::new().set_title("Choose a driver backup folder");
    dialog = dialog.set_directory(
        initial
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(default_backup_dir())),
    );
    dialog
        .pick_folder()
        .map(|p| p.to_string_lossy().to_string())
}

pub fn history() -> Result<Value, String> {
    let script = r#"$ErrorActionPreference='SilentlyContinue'; $s=New-Object -ComObject Microsoft.Update.Session; $q=$s.CreateUpdateSearcher(); $n=[Math]::Min($q.GetTotalHistoryCount(),300); if($n -le 0){'[]';exit}; @($q.QueryHistory(0,$n) | Where-Object {$_.Title -match '(?i)driver'} | Select-Object -Last 100 | ForEach-Object {[pscustomobject]@{date=$_.Date.ToString('o');title=[string]$_.Title;code=[int]$_.ResultCode;hr=('0x{0:X8}' -f $_.HResult)}}) | ConvertTo-Json -Depth 3 -Compress"#;
    let raw =
        util::to_array(util::run_ps(script, 90).ok_or("Windows Update history is unavailable")?);
    let out:Vec<Value>=raw.iter().map(|x| {
        let title=util::sv(x,"title"); let parts=title.split(" - ").collect::<Vec<_>>(); let code=x["code"].as_i64().unwrap_or(0);
        let ver=title.split(|c:char| !c.is_ascii_digit() && c!='.').find(|s|s.matches('.').count()>=1).unwrap_or("");
        json!({"date":x["date"],"title":title,"name":if parts.len()>=3 {parts[0]} else {title.as_str()},"cls":if parts.len()>=3 {parts[1]} else {""},"ver":ver,"ok":code==2||code==3,"code":code,"err":if code==2||code==3 {Value::Null}else{json!(format!("Windows Update returned {}",util::sv(x,"hr")))}})
    }).collect();
    Ok(json!(out))
}
pub fn last_search() -> Value {
    util::read_json(&last_path()).unwrap_or_else(|| json!({"at":Value::Null,"updates":[]}))
}

pub fn store_packages(_fresh: bool) -> Value {
    json!({"supported":false,"packages":0,"old":[],"mb":0,"msg":"Safe driver-store package enumeration is unavailable on this Windows build. No packages are marked for removal."})
}

pub fn restart(seconds: f64) -> Result<Value, String> {
    let s = seconds.round().clamp(0.0, 3600.0) as u32;
    let (_, _, err) = util::run_exe(
        "shutdown.exe",
        &[
            "/r",
            "/t",
            &s.to_string(),
            "/c",
            "WatchTower driver update restart",
        ],
        5,
    )
    .ok_or("Windows restart could not be scheduled")?;
    if !err.trim().is_empty() {
        return Err(err.trim().to_string());
    }
    Ok(json!(true))
}
pub fn cancel_restart() -> bool {
    util::run_ok("shutdown.exe", &["/a"], 5)
}

fn need_admin() -> Option<Value> {
    (!is_admin()).then(|| json!({"needAdmin":true}))
}
fn instance_ok(id: &str) -> bool {
    !id.is_empty() && id.len() < 512 && !id.contains(['\r', '\n', '\0'])
}
pub fn set_enabled(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    if let Some(v) = need_admin() {
        return Ok(v);
    }
    let id = args.first().and_then(Value::as_str).unwrap_or("");
    if !instance_ok(id) {
        return Err("Invalid device instance ID".into());
    }
    let enabled = args.get(1).and_then(Value::as_bool).unwrap_or(false);
    job.progress(
        Some(0.1),
        Some(if enabled {
            "Enabling the device…"
        } else {
            "Disabling the device…"
        }),
        Value::Null,
        false,
    );
    let verb = if enabled {
        "/enable-device"
    } else {
        "/disable-device"
    };
    let out = util::run_exe("pnputil.exe", &[verb, id], 60).ok_or("pnputil could not start")?;
    if !out.0 {
        return Err(format!("Windows refused the device change: {}", out.2.trim()).into());
    }
    job.progress(
        Some(1.0),
        Some("Done"),
        json!({"id":id,"enabled":enabled}),
        true,
    );
    Ok(json!({"ok":true,"id":id,"enabled":enabled}))
}
pub fn remove_device(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    if let Some(v) = need_admin() {
        return Ok(v);
    }
    let id = args.first().and_then(Value::as_str).unwrap_or("");
    if !instance_ok(id) {
        return Err("Invalid device instance ID".into());
    }
    job.progress(
        Some(0.1),
        Some("Removing the selected device instance…"),
        Value::Null,
        false,
    );
    let out = util::run_exe("pnputil.exe", &["/remove-device", id], 90)
        .ok_or("pnputil could not start")?;
    if !out.0 {
        return Err(format!("Windows refused to remove the device: {}", out.2.trim()).into());
    }
    job.progress(Some(1.0), Some("Device removed"), json!({"id":id}), true);
    Ok(json!({"ok":true,"id":id}))
}

pub fn export(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    if let Some(v) = need_admin() {
        return Ok(v);
    }
    let base = args
        .first()
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default_backup_dir()));
    std::fs::create_dir_all(&base)
        .map_err(|e| JobError::Failed(format!("Cannot create backup folder: {e}")))?;
    let folder = base.join(format!(
        "WatchTower-Drivers-{}",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    ));
    std::fs::create_dir(&folder)
        .map_err(|e| JobError::Failed(format!("Cannot create backup folder: {e}")))?;
    let marker = folder.join(".partial");
    std::fs::write(&marker, b"backup in progress").map_err(|e| JobError::Failed(e.to_string()))?;
    job.progress(
        Some(0.08),
        Some("Exporting third-party driver packages…"),
        json!({"n":0,"total":1}),
        false,
    );
    let out = util::run_exe(
        "pnputil.exe",
        &["/export-driver", "*", folder.to_string_lossy().as_ref()],
        1800,
    )
    .ok_or("pnputil could not start")?;
    if !out.0 {
        return Err(JobError::Failed(format!(
            "Driver export failed: {}",
            out.2.trim()
        )));
    }
    let count = count_inf(&folder);
    if count == 0 {
        return Err(JobError::Failed(
            "Windows completed the export but no driver INF files were found".into(),
        ));
    }
    let manifest = json!({"format":1,"created":util::now_s(),"count":count,"tool":"WatchTower"});
    if !util::write_json(&folder.join("watchtower-driver-backup.json"), &manifest) {
        return Err(JobError::Failed("Driver files were exported, but the backup manifest could not be written; the folder is retained as incomplete".into()));
    }
    let _ = std::fs::remove_file(marker);
    let gb = (dir_bytes(&folder) as f64 / 1024f64.powi(3) * 100.0).round() / 100.0;
    job.progress(
        Some(1.0),
        Some("Driver backup finished"),
        json!({"n":count,"total":count}),
        true,
    );
    Ok(json!({"ok":true,"path":folder,"count":count,"gb":gb,"text":out.1}))
}
fn safe_backup_path(path: &str) -> Option<PathBuf> {
    let p = std::fs::canonicalize(path).ok()?;
    let manifest = util::read_json(&p.join("watchtower-driver-backup.json"))?;
    if p.is_dir()
        && p.file_name()?
            .to_string_lossy()
            .starts_with("WatchTower-Drivers-")
        && manifest["tool"] == "WatchTower"
        && manifest["format"] == 1
        && count_inf(&p) > 0
        && !p.join(".partial").exists()
    {
        Some(p)
    } else {
        None
    }
}
pub fn restore_backup(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    if let Some(v) = need_admin() {
        return Ok(v);
    }
    let raw = args.first().and_then(Value::as_str).unwrap_or("");
    let path = safe_backup_path(raw).ok_or("That is not a complete WatchTower driver backup")?;
    let infs: Vec<PathBuf> = {
        let mut a = Vec::new();
        let mut stack = vec![path.clone()];
        while let Some(p) = stack.pop() {
            if let Ok(it) = std::fs::read_dir(p) {
                for e in it.flatten() {
                    let q = e.path();
                    if q.is_dir() {
                        stack.push(q)
                    } else if q.extension().is_some_and(|x| x.eq_ignore_ascii_case("inf")) {
                        a.push(q)
                    }
                }
            }
        }
        a
    };
    let mut results = Vec::new();
    for (i, inf) in infs.iter().enumerate() {
        job.check()?;
        job.progress(
            Some(i as f64 / infs.len().max(1) as f64),
            Some("Staging backed-up driver…"),
            json!({"n":i,"total":infs.len()}),
            false,
        );
        let out = util::run_exe(
            "pnputil.exe",
            &["/add-driver", inf.to_string_lossy().as_ref(), "/install"],
            300,
        )
        .ok_or("pnputil could not start")?;
        let msg = if out.0 {
            String::new()
        } else {
            out.2.trim().to_string()
        };
        results.push(json!({"inf":inf.file_name().map(|s|s.to_string_lossy().to_string()).unwrap_or_default(),"ok":out.0,"msg":msg}));
    }
    let ok = results.iter().filter(|r| r["ok"] == true).count();
    job.progress(
        Some(1.0),
        Some("Restore attempt finished"),
        json!({"n":infs.len(),"total":infs.len()}),
        true,
    );
    Ok(json!({"ok":ok>0,"results":results,"count":infs.len()}))
}
pub fn delete_backup(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let path = safe_backup_path(args.first().and_then(Value::as_str).unwrap_or(""))
        .ok_or("That is not a complete WatchTower driver backup")?;
    job.progress(
        Some(0.1),
        Some("Deleting driver backup…"),
        Value::Null,
        false,
    );
    std::fs::remove_dir_all(&path)
        .map_err(|e| JobError::Failed(format!("Could not delete driver backup: {e}")))?;
    job.progress(Some(1.0), Some("Backup deleted"), Value::Null, true);
    Ok(json!({"ok":true,"path":path}))
}
pub fn delete_packages(_job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    Err(JobError::Failed("Driver-store cleanup is unavailable because Windows package-use state cannot be verified safely".into()))
}
pub fn rollback(_job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    Err(JobError::Failed("Exact driver rollback is unavailable; Windows did not provide a verifiable previous package for this device".into()))
}

fn update_search() -> Result<Value, String> {
    let script = r#"$ErrorActionPreference='Stop'; $s=New-Object -ComObject Microsoft.Update.Session; $s.ClientApplicationID='WatchTower'; $r=$s.CreateUpdateSearcher().Search("IsInstalled=0 and Type='Driver' and IsHidden=0"); $out=@(); foreach($u in $r.Updates){$d=$null;try{$d=([datetime]$u.DriverVerDate).ToString('yyyy-MM-dd')}catch{};$out+=,[pscustomobject]@{id=[string]$u.Identity.UpdateID;title=[string]$u.Title;cls=[string]$u.DriverClass;maker=[string]$u.DriverManufacturer;provider=[string]$u.DriverProvider;model=[string]$u.DriverModel;hw=[string]$u.DriverHardwareID;date=$d;mb=[math]::Round($u.MaxDownloadSize/1MB,1);reboot=[bool]($u.InstallationBehavior.RebootBehavior -ne 0);eula=[bool]$u.EulaAccepted;browse=[bool]$u.BrowseOnly;auto=[bool]$u.AutoSelectOnWebSites}}; [pscustomobject]@{updates=$out} | ConvertTo-Json -Depth 4 -Compress"#;
    let raw = util::run_ps(script, 600).ok_or("Windows Update driver search failed to start")?;
    let inv = util::to_array(list_drivers(false)?);
    let mut updates = util::to_array(raw["updates"].clone());
    for u in &mut updates {
        let hw = util::sv(u, "hw").to_lowercase();
        let cur = inv.iter().find(|d| {
            util::arr(d, "hw")
                .iter()
                .filter_map(Value::as_str)
                .any(|x| {
                    let x = x.to_lowercase();
                    !hw.is_empty()
                        && (x == hw
                            || x.starts_with(&(hw.clone() + "&"))
                            || hw.starts_with(&(x + "&")))
                })
        });
        let present = cur.map(|_| true);
        let device = cur.map(|d| d["name"].clone()).unwrap_or(Value::Null);
        let older = cur
            .map(|d| {
                !util::sv(d, "date").is_empty()
                    && !util::sv(u, "date").is_empty()
                    && util::sv(u, "date") < util::sv(d, "date")
            })
            .unwrap_or(false);
        let class_change = cur
            .map(|d| {
                !util::sv(d, "cls").is_empty()
                    && !util::sv(u, "cls").is_empty()
                    && !util::sv(d, "cls").eq_ignore_ascii_case(&util::sv(u, "cls"))
            })
            .unwrap_or(false);
        u["present"] = present.map(|x| json!(x)).unwrap_or(Value::Null);
        u["device"] = device;
        u["optional"] = json!(u["browse"] == true);
        u["older"] = json!(older);
        u["classChange"] = json!(class_change);
        u["preselect"] =
            json!(present == Some(true) && u["browse"] != true && !older && !class_change);
        u["current"] = cur.cloned().unwrap_or(Value::Null);
    }
    Ok(json!({"at":util::now_s(),"updates":updates}))
}
pub fn search(job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    job.progress(
        Some(0.05),
        Some("Requesting driver updates from Windows Update…"),
        json!({"phase":0}),
        true,
    );
    job.check()?;
    let data = update_search().map_err(JobError::Failed)?;
    let p = last_path();
    if !util::write_json(&p, &data) {
        return Err(JobError::Failed(
            "Could not save Windows Update search results".into(),
        ));
    }
    job.progress(
        Some(1.0),
        Some("Driver search finished"),
        json!({"phase":3}),
        true,
    );
    Ok(data)
}
pub fn install(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    if let Some(v) = need_admin() {
        return Ok(v);
    }
    let ids: Vec<String> = args
        .first()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        .map(str::to_string)
        .collect();
    if ids.is_empty() {
        return Ok(json!({"results":[],"reboot":false,"restorePoint":{"ok":null}}));
    }
    let last = last_search();
    let known: Vec<String> = util::arr(&last, "updates")
        .iter()
        .filter_map(|u| u["id"].as_str().map(str::to_string))
        .collect();
    if ids.iter().any(|id| !known.contains(id)) {
        return Err(JobError::Failed("A selected Windows Update driver is no longer in the last search results; search again".into()));
    }
    let restore = args.get(1).and_then(Value::as_bool).unwrap_or(true);
    let rp = if restore {
        job.progress(
            Some(0.02),
            Some("Creating a restore point…"),
            json!({"step":"rp","phase":"run"}),
            true,
        );
        let r = super::optimizer::restore_point(job, "WatchTower before driver install")?;
        json!({"ok":r["ok"],"result":r})
    } else {
        json!({"ok":null})
    };
    job.check()?;
    job.progress(
        Some(0.1),
        Some("Asking Windows Update to download selected drivers…"),
        json!({"step":"search","phase":"search"}),
        true,
    );
    let list = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into());
    let script = format!(
        r#"$ErrorActionPreference='Stop'; $ids=ConvertFrom-Json '{}'; $s=New-Object -ComObject Microsoft.Update.Session; $q=$s.CreateUpdateSearcher().Search("IsInstalled=0 and Type='Driver' and IsHidden=0"); $coll=New-Object -ComObject Microsoft.Update.UpdateColl; foreach($u in $q.Updates){{if($ids -contains [string]$u.Identity.UpdateID){{if(-not $u.EulaAccepted){{$u.AcceptEula()}};[void]$coll.Add($u)}}}}; if($coll.Count -ne $ids.Count){{throw 'One or more selected drivers are no longer available'}}; $down=$s.CreateUpdateDownloader();$down.Updates=$coll;$dr=$down.Download();$ins=$s.CreateUpdateInstaller();$ins.Updates=$coll;$ir=$ins.Install();$results=@();for($i=0;$i -lt $coll.Count;$i++){{$u=$coll.Item($i);$r=$ir.GetUpdateResult($i);$results+=,[pscustomobject]@{{id=[string]$u.Identity.UpdateID;ok=($r.ResultCode -eq 2 -or $r.ResultCode -eq 3);code=[int]$r.ResultCode;hresult=('0x{{0:X8}}' -f $r.HResult);reboot=[bool]$r.RebootRequired}}}};[pscustomobject]@{{results=$results;reboot=[bool]$ir.RebootRequired}}|ConvertTo-Json -Depth 4 -Compress"#,
        list.replace('\'', "''")
    );
    let Some((ok, out, err)) = util::run_exe(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ],
        3600,
    ) else {
        return Err(JobError::Failed(
            "Windows Update driver installation timed out or could not start".into(),
        ));
    };
    if !ok {
        return Err(JobError::Failed(format!(
            "Windows Update driver installation failed: {}",
            err.trim()
        )));
    }
    let result = util::parse_json_tail(&out)
        .ok_or_else(|| JobError::Failed("Windows Update returned no installation result".into()))?;
    if result["reboot"] == true {
        super::powerctl::restart_needed("drivers");
    }
    job.progress(
        Some(1.0),
        Some("Driver installation finished"),
        json!({"step":"done","phase":"done"}),
        true,
    );
    Ok(json!({"results":result["results"],"reboot":result["reboot"],"restorePoint":rp}))
}
