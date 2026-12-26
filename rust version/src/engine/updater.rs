//! Windows Update and winget update checks. Unsupported package sources fail explicitly.
use super::util;
use crate::jobs::{Job, JobError};
use serde_json::{json, Value};
use std::path::PathBuf;

fn cache_path() -> PathBuf {
    util::data_path(&["updater", "windows-search.json"])
}
fn apps_cache_path() -> PathBuf {
    util::data_path(&["updater", "apps-search.json"])
}
pub fn has_winget() -> bool {
    util::run_exe("winget.exe", &["--version"], 8).is_some_and(|x| x.0)
}
pub fn open_system_updates() -> bool {
    crate::open_url("ms-settings:windowsupdate")
}
pub fn close_held(_log: &str, _held: &Value) -> Result<Value, String> {
    Err("Closing updater-held processes is unavailable in the Rust build.".into())
}
pub fn open_log(_log: &str, _folder: bool) -> bool {
    false
}
pub fn notes(id: &str) -> Result<Value, String> {
    let data = util::read_json(&cache_path())
        .ok_or("There is no Windows Update search result to inspect")?;
    util::arr(&data["result"], "updates")
        .iter()
        .find(|x| x["uid"].as_str() == Some(id))
        .map(|x| x["notes"].clone())
        .ok_or_else(|| "That Windows Update is no longer available".into())
}
pub fn icon_for(_name: &str) -> Value {
    Value::Null
}
pub fn pin(wid: &str) -> Result<Value, String> {
    winget_pin("add", wid)
}
pub fn unpin(wid: &str) -> Result<Value, String> {
    winget_pin("remove", wid)
}
fn winget_pin(action: &str, wid: &str) -> Result<Value, String> {
    if !has_winget() {
        return Err("winget is not available on this PC.".into());
    }
    if wid.is_empty()
        || wid.len() > 180
        || !wid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
    {
        return Err("Invalid winget package ID".into());
    }
    let r = util::run_exe(
        "winget.exe",
        &[
            "pin",
            action,
            "--id",
            wid,
            "--exact",
            "--accept-source-agreements",
            "--disable-interactivity",
        ],
        60,
    )
    .ok_or("winget could not start")?;
    if !r.0 {
        return Err(if r.2.trim().is_empty() {
            r.1.trim().into()
        } else {
            r.2.trim().into()
        });
    }
    Ok(
        json!({"ok":true,"out":r.1.chars().rev().take(300).collect::<String>().chars().rev().collect::<String>()}),
    )
}

pub fn scan_apps(job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    if !has_winget() {
        return Ok(json!({"winget":false,"items":[],"unknown":[],"pins":{}}));
    }
    job.progress(
        Some(0.05),
        Some("Checking winget for available app updates…"),
        Value::Null,
        false,
    );
    let out = util::run_exe(
        "winget.exe",
        &[
            "upgrade",
            "--include-unknown",
            "--accept-source-agreements",
            "--disable-interactivity",
        ],
        300,
    )
    .ok_or_else(|| JobError::Failed("winget could not start".into()))?;
    if !out.0 && out.1.trim().is_empty() {
        return Err(JobError::Failed(
            "winget did not return update results".into(),
        ));
    }
    let items = parse_winget_table(&out.1);
    let ids = items
        .iter()
        .filter_map(|x| x["wid"].as_str())
        .collect::<Vec<_>>();
    let _ = util::write_json(&apps_cache_path(), &json!({"ids":ids,"ts":util::now_s()}));
    job.progress(
        Some(1.0),
        Some("App update check finished"),
        json!({"count":items.len()}),
        true,
    );
    Ok(
        json!({"winget":true,"items":items,"unknown":[],"storeOk":[],"runtimesOk":[],"devOk":[],"pins":{},"ts":util::now_s()}),
    )
}

fn parse_winget_table(text: &str) -> Vec<Value> {
    let lines = text.lines().collect::<Vec<_>>();
    let Some((hi, header)) = lines
        .iter()
        .enumerate()
        .find(|(i, l)| {
            !l.trim().is_empty()
                && lines
                    .get(i + 1)
                    .is_some_and(|n| n.trim().len() >= 8 && n.trim().chars().all(|c| c == '-'))
        })
        .map(|(i, l)| (i, *l))
    else {
        return vec![];
    };
    let lower = header.to_lowercase();
    let id_start = ["id", "identificador", "identifiant", "kennung"]
        .iter()
        .filter_map(|s| lower.find(s))
        .min();
    let ver_start = ["version", "versión", "versione"]
        .iter()
        .filter_map(|s| lower.find(s))
        .min();
    let avail_start = ["available", "disponible", "verfügbar"]
        .iter()
        .filter_map(|s| lower.find(s))
        .min();
    let (Some(id_start), Some(ver_start), Some(avail_start)) = (id_start, ver_start, avail_start)
    else {
        return vec![];
    };
    let name_start = 0usize;
    let spans = [name_start, id_start, ver_start, avail_start];
    let mut rows = Vec::new();
    for line in lines.iter().skip(hi + 2) {
        if line.trim().is_empty() {
            break;
        }
        let cols = spans
            .iter()
            .enumerate()
            .map(|(i, start)| {
                line.get(
                    *start
                        ..spans
                            .get(i + 1)
                            .copied()
                            .unwrap_or(line.len())
                            .min(line.len()),
                )
                .unwrap_or("")
                .trim()
            })
            .collect::<Vec<_>>();
        if cols.len() != 4 {
            continue;
        }
        let (name, id, from, to) = (cols[0], cols[1], cols[2], cols[3]);
        if name.is_empty()
            || id.is_empty()
            || to.is_empty()
            || id.ends_with('…')
            || id.ends_with("...")
            || id.contains(' ')
        {
            continue;
        }
        if !(id.contains('.') || id.len() == 12) {
            continue;
        }
        rows.push(json!({"id":id,"wid":id,"kind":"winget","name":name,"pub":"","from":from,"to":to,"source":"","cat":"apps","mb":Value::Null,"admin":false,"reboot":false,"notes":[],"optional":from.to_ascii_lowercase().contains("unknown")}));
    }
    rows
}

pub fn scan_windows(job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    job.progress(
        Some(0.05),
        Some("Searching Windows Update…"),
        Value::Null,
        false,
    );
    let script = r#"$ErrorActionPreference='Stop'; $s=New-Object -ComObject Microsoft.Update.Session; $q=$s.CreateUpdateSearcher(); $r=$q.Search("IsInstalled=0 and Type='Software' and IsHidden=0"); $u=@(foreach($x in $r.Updates){[pscustomobject]@{id=[string]$x.Identity.UpdateID;title=[string]$x.Title;kb=@($x.KBArticleIDs);cats=@($x.Categories|ForEach-Object{$_.Name});mb=[math]::Round($x.MaxDownloadSize/1MB,1);reboot=[bool]($x.InstallationBehavior.RebootBehavior -ne 0);optional=[bool]$x.BrowseOnly;desc=[string]$x.Description}}); $hist=@(); try{$n=[Math]::Min($q.GetTotalHistoryCount(),40);if($n -gt 0){$hist=@($q.QueryHistory(0,$n)|ForEach-Object{[pscustomobject]@{t=[string]$_.Title;d=$_.Date.ToString('o');rc=[int]$_.ResultCode;hr=[uint32]$_.HResult}})}}catch{}; $mp=Get-MpComputerStatus -ErrorAction SilentlyContinue; $cv=Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'; [pscustomobject]@{updates=$u;history=$hist;reboot=(New-Object -ComObject Microsoft.Update.SystemInfo).RebootRequired;pause=(Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\WindowsUpdate\UX\Settings' -ErrorAction SilentlyContinue).PauseUpdatesExpiryTime;defender=[pscustomobject]@{on=[bool]$mp.AMServiceEnabled;mode=[string]$mp.AMRunningMode;sig=[string]$mp.AntivirusSignatureVersion;sigDate=$(if($mp.AntivirusSignatureLastUpdated){$mp.AntivirusSignatureLastUpdated.ToString('o')}else{$null});others=@()};build=[string]$cv.CurrentBuild+'.'+[string]$cv.UBR;version=[string]$cv.DisplayVersion;product=[string]$cv.ProductName;admin=([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)} | ConvertTo-Json -Depth 6 -Compress"#;
    let raw = util::run_ps(script, 360)
        .ok_or_else(|| JobError::Failed("Windows Update did not respond".into()))?;
    let mut updates = Vec::new();
    let mut allowed = Vec::new();
    for u in util::to_array(raw["updates"].clone()) {
        let id = util::sv(&u, "id");
        if id.is_empty() {
            continue;
        }
        allowed.push(id.clone());
        let title = util::sv(&u, "title");
        let cats = util::arr(&u, "cats")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let optional = u["optional"] == true || title.to_lowercase().contains("preview");
        let security =
            cats.contains("security") || cats.contains("critical") || cats.contains("definition");
        let kb = util::arr(&u, "kb")
            .first()
            .and_then(Value::as_str)
            .map(|x| format!("KB{x}"))
            .unwrap_or_default();
        let name = title.strip_prefix("9NBLGGH4NNS1-").unwrap_or(&title);
        updates.push(json!({"id":format!("wu:{id}"),"uid":id,"kind":"wu","name":name,"pub":"Windows Update","from":"","to":kb,"kb":kb,"cat":if security{"security"}else{"windows"},"optional":optional,"mb":u["mb"],"admin":true,"reboot":u["reboot"],"notes":if u["desc"].as_str().unwrap_or("").is_empty(){json!([])}else{json!([u["desc"]])}}));
    }
    let result = json!({"updates":updates,"history":raw["history"],"reboot":raw["reboot"],"pause":raw["pause"],"defender":raw["defender"],"build":raw["build"],"version":raw["version"],"product":raw["product"],"admin":raw["admin"],"ts":util::now_s()});
    if !util::write_json(&cache_path(), &json!({"uids":allowed,"result":result})) {
        return Err(JobError::Failed(
            "Could not save Windows Update search results".into(),
        ));
    }
    job.progress(
        Some(1.0),
        Some("Windows Update search finished"),
        json!({"count":updates.len()}),
        true,
    );
    Ok(result)
}

pub fn install(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let items = args
        .first()
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let cached = util::read_json(&cache_path()).unwrap_or(Value::Null);
    let allowed = util::arr(&cached, "uids")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut results = Vec::new();
    let mut reboot = false;
    for it in items {
        job.check()?;
        let kind = util::sv(&it, "kind");
        let id = util::sv(&it, "uid");
        if kind == "winget" {
            let wid = util::sv(&it, "wid");
            let app_cache = util::read_json(&apps_cache_path()).unwrap_or(Value::Null);
            let valid = util::arr(&app_cache, "ids")
                .iter()
                .any(|v| v.as_str() == Some(&wid));
            if !valid
                || wid.is_empty()
                || wid.len() > 180
                || !wid
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
            {
                results.push(
                    json!({"st":"fail","msg":"winget update selection expired; search again."}),
                );
                continue;
            }
            job.progress(
                Some(0.1),
                Some("Installing app update with winget…"),
                json!({"items":[{"st":"inst","p":0.5}]}),
                true,
            );
            match util::run_exe("winget.exe", &["upgrade","--id",&wid,"--exact","--accept-source-agreements","--accept-package-agreements","--disable-interactivity"], 3600) {
                Some((true,text,_)) => results.push(json!({"st":"done","msg":Value::Null,"info":text.lines().rev().find(|l|!l.trim().is_empty()).unwrap_or("").chars().take(220).collect::<String>()})),
                Some((false,_,err)) => results.push(json!({"st":"fail","msg":if err.trim().is_empty(){"winget reported an unsuccessful update.".to_string()}else{err.trim().to_string()}})),
                None => results.push(json!({"st":"fail","msg":"winget timed out or could not start."})),
            }
            continue;
        }
        if kind != "wu" {
            results.push(json!({"st":"fail","msg":"This update source is not implemented in the Rust build."}));
            continue;
        }
        if !allowed.contains(&id)
            || id.len() != 36
            || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        {
            results
                .push(json!({"st":"fail","msg":"Windows Update selection expired; search again."}));
            continue;
        }
        if !crate::win::is_admin() {
            results.push(json!({"st":"admin","msg":"Needs admin mode"}));
            continue;
        }
        job.progress(
            Some(0.1),
            Some("Downloading Windows Update…"),
            json!({"items":[{"st":"down","p":0.2}]}),
            true,
        );
        let idq = id.replace('\'', "''");
        let script = format!(
            r#"$ErrorActionPreference='Stop';$id='{}';$s=New-Object -ComObject Microsoft.Update.Session;$q=$s.CreateUpdateSearcher().Search("IsInstalled=0 and Type='Software'");$c=New-Object -ComObject Microsoft.Update.UpdateColl;foreach($u in $q.Updates){{if([string]$u.Identity.UpdateID -eq $id){{if(-not $u.EulaAccepted){{$u.AcceptEula()}};[void]$c.Add($u)}}}};if($c.Count -ne 1){{throw 'Update is no longer available'}};$d=$s.CreateUpdateDownloader();$d.Updates=$c;$dr=$d.Download();$i=$s.CreateUpdateInstaller();$i.Updates=$c;$r=$i.Install();$x=$r.GetUpdateResult(0);[pscustomobject]@{{st=if($x.ResultCode -eq 2 -or $x.ResultCode -eq 3){{'done'}}else{{'fail'}};msg=if($x.ResultCode -eq 2 -or $x.ResultCode -eq 3){{$null}}else{{'Windows Update returned an unsuccessful result.'}};reboot=[bool]$r.RebootRequired;code=[int]$x.ResultCode}}|ConvertTo-Json -Compress"#,
            idq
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
            7200,
        ) else {
            results.push(json!({"st":"fail","msg":"Windows Update timed out or could not start."}));
            continue;
        };
        if !ok {
            results.push(json!({"st":"fail","msg":err.trim()}));
            continue;
        }
        let Some(r) = util::parse_json_tail(&out) else {
            results.push(json!({"st":"fail","msg":"Windows Update returned no result."}));
            continue;
        };
        reboot |= r["reboot"] == true;
        results.push(r);
    }
    job.progress(
        Some(1.0),
        Some("Update run finished"),
        json!({"items":results}),
        true,
    );
    Ok(json!({"items":results,"reboot":reboot}))
}

pub fn scan_dev(_job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    Err(JobError::Failed(
        "Python/npm development package update scanning is unavailable in this build.".into(),
    ))
}
pub fn set_pause(_weeks: u32) -> Result<Value, String> {
    Err("Windows Update pause controls are not available in this build.".into())
}
pub fn store_auto() -> Value {
    json!({"on":Value::Null,"supported":false})
}
pub fn set_store_auto(_on: bool) -> Result<Value, String> {
    Err("Windows Store update preferences are not available in this build.".into())
}
pub fn status() -> Value {
    json!({"supported":true,"winget":has_winget()})
}
