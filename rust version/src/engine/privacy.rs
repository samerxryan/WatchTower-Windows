//! Windows privacy settings and read-only privacy/security inspection.
//!
//! Tracking changes are saved to an on-disk, per-user undo record before any registry write.
//! Security information is collected from Windows cmdlets/registry and unavailable values stay null.

use super::util;
use crate::jobs::{Job, JobError};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

#[derive(Clone, Copy)]
struct Item {
    id: &'static str,
    group: &'static str,
    name: &'static str,
    desc: &'static str,
    page: &'static str,
    weight: f64,
    hive: &'static str,
    path: &'static str,
    name_value: &'static str,
    off: &'static str,
    on: &'static str,
    default_on: bool,
    string: bool,
    admin: bool,
    policy: Option<(&'static str, &'static str)>,
}

macro_rules! dword {
    ($id:literal,$g:literal,$nm:literal,$desc:literal,$page:literal,$w:literal,$path:literal,$value:literal,$off:literal,$on:literal,$default:literal) => {
        Item {
            id: $id,
            group: $g,
            name: $nm,
            desc: $desc,
            page: $page,
            weight: $w,
            hive: "HKCU",
            path: $path,
            name_value: $value,
            off: $off,
            on: $on,
            default_on: $default,
            string: false,
            admin: false,
            policy: None,
        }
    };
}

const ITEMS: &[Item] = &[
    dword!("adid","ads","Advertising ID","Apps get an ID that lets them show you ads based on what you do in them.","ms-settings:privacy-general",2.0,r"Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo","Enabled","0","1",true),
    dword!("tailored","ads","Tailored experiences","Microsoft uses your diagnostic data to show you tips, ads and recommendations.","ms-settings:privacy-feedback",1.5,r"Software\Microsoft\Windows\CurrentVersion\Privacy","TailoredExperiencesWithDiagnosticDataEnabled","0","1",true),
    dword!("langlist","ads","Websites see your language list","Websites can read the languages you use to show local content.","ms-settings:privacy-general",0.5,r"Control Panel\International\User Profile","HttpAcceptLanguageOptOut","1","0",true),
    dword!("syncads","ads","Promotions in File Explorer","File Explorer shows notices from Microsoft, such as OneDrive and Microsoft 365 offers.","ms-settings:privacy-general",0.5,r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced","ShowSyncProviderNotifications","0","1",true),
    dword!("lockfacts","ads","Fun facts and tips on the lock screen","The lock screen shows tips, facts and promotions picked by Microsoft.","ms-settings:lockscreen",0.5,r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager","RotatingLockScreenOverlayEnabled","0","1",true),
    Item{id:"diag",group:"diag",name:"Optional diagnostic data",desc:"Besides the required data, Windows sends Microsoft which websites you visit and how you use apps.",page:"ms-settings:privacy-feedback",weight:2.0,hive:"HKLM",path:r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\DataCollection",name_value:"AllowTelemetry",off:"1",on:"3",default_on:true,string:false,admin:true,policy:Some((r"SOFTWARE\Policies\Microsoft\Windows\DataCollection","AllowTelemetry"))},
    Item{id:"activity",group:"diag",name:"Activity history",desc:"Windows keeps a history of the apps, files and websites you open on this PC.",page:"ms-settings:privacy-activityhistory",weight:1.0,hive:"HKLM",path:r"SOFTWARE\Policies\Microsoft\Windows\System",name_value:"PublishUserActivities",off:"0",on:"1",default_on:true,string:false,admin:true,policy:None},
    dword!("launch","diag","App launch tracking","Windows records which apps you open to improve Start and search results.","ms-settings:privacy-general",1.0,r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced","Start_TrackProgs","0","1",true),
    dword!("feedback","diag","Feedback requests","Windows asks you from time to time what you think of it.","ms-settings:privacy-feedback",0.5,r"Software\Microsoft\Siuf\Rules","NumberOfSIUFInPeriod","0","1",true),
    dword!("startrec","start","Recommendations in Start","Start shows tips, shortcuts and new apps that Microsoft recommends.","ms-settings:personalization-start",1.0,r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced","Start_IrisRecommendations","0","1",true),
    dword!("settingsads","start","Suggested content in Settings","The Settings app shows suggestions and offers for Microsoft products.","ms-settings:privacy-general",1.0,r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager","SubscribedContent-338393Enabled","0","1",true),
    dword!("tips","start","Tips and suggestions","Notifications with tips, tricks and suggestions while you use Windows.","ms-settings:notifications",1.0,r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager","SoftLandingEnabled","0","1",true),
    dword!("welcome","start","Welcome screens after updates","After some updates Windows shows what is new and suggests finishing setup.","ms-settings:notifications",0.5,r"Software\Microsoft\Windows\CurrentVersion\UserProfileEngagement","ScoobeSystemSettingEnabled","0","1",true),
    dword!("bing","start","Web results in Start search","What you type in Start search is also sent to Bing to show web results.","ms-settings:search-permissions",1.5,r"Software\Policies\Microsoft\Windows\Explorer","DisableSearchBoxSuggestions","1","0",true),
    dword!("searchhist","start","Search history on this device","Windows remembers what you searched for to improve suggestions.","ms-settings:search-permissions",0.5,r"Software\Microsoft\Windows\CurrentVersion\SearchSettings","IsDeviceSearchHistoryEnabled","0","1",true),
    dword!("cloudsearch","start","Search your online accounts","Start search includes content from your Microsoft account.","ms-settings:search-permissions",0.5,r"Software\Microsoft\Windows\CurrentVersion\SearchSettings","IsMSACloudSearchEnabled","0","1",true),
    dword!("speech","input","Online speech recognition","Your voice is sent to Microsoft to be recognized when you dictate or talk to apps.","ms-settings:privacy-speech",1.0,r"Software\Microsoft\Speech_OneCore\Settings\OnlineSpeechPrivacy","HasAccepted","0","1",false),
    dword!("inking","input","Inking and typing personalization","Windows learns words you write and type to build a personal dictionary.","ms-settings:privacy-speechtyping",1.0,r"Software\Microsoft\CPSS\Store\InkingAndTypingPersonalization","Value","0","1",true),
    dword!("typing","input","Typing insights","Windows keeps statistics of your typing, such as words per minute and corrections.","ms-settings:typing",0.5,r"Software\Microsoft\input\Settings","InsightsEnabled","0","1",true),
    Item{id:"location",group:"loc",name:"Location for apps",desc:"Apps you allow can see where you are. Weather, Maps and Find my device need it.",page:"ms-settings:privacy-location",weight:0.0,hive:"HKCU",path:r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\location",name_value:"Value",off:"Deny",on:"Allow",default_on:true,string:true,admin:false,policy:None},
];

fn hive(name: &str) -> RegKey {
    RegKey::predef(if name == "HKLM" {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    })
}
fn key_read(h: &str, path: &str) -> Option<RegKey> {
    hive(h).open_subkey_with_flags(path, KEY_READ).ok()
}
fn get_value(h: &str, path: &str, name: &str, string: bool) -> Option<Value> {
    let key = key_read(h, path)?;
    if string {
        key.get_value::<String, _>(name).ok().map(Value::String)
    } else {
        key.get_value::<u32, _>(name).ok().map(|x| json!(x))
    }
}
fn set_value(h: &str, path: &str, name: &str, value: Option<&Value>) -> Result<(), String> {
    let root = hive(h);
    if value.is_none() {
        if let Ok(key) = root.open_subkey_with_flags(path, KEY_SET_VALUE) {
            let _ = key.delete_value(name);
        }
        return Ok(());
    }
    let key = root.create_subkey(path).map_err(|e| e.to_string())?.0;
    match value.unwrap() {
        Value::String(s) => key.set_value(name, s).map_err(|e| e.to_string()),
        Value::Number(n) => {
            let number = n.as_u64().unwrap_or(0) as u32;
            key.set_value(name, &number).map_err(|e| e.to_string())
        }
        _ => Err("Unsupported registry value type".into()),
    }
}

fn changes_dir() -> PathBuf {
    let p = util::data_path(&["privacy", "changes"]);
    let _ = std::fs::create_dir_all(&p);
    p
}
fn cache_put(area: &str, data: &Value) {
    let p = util::data_path(&["privacy", "cache.json"]);
    let mut cache = util::read_json(&p).unwrap_or_else(|| json!({}));
    cache[area] = json!({"t":util::now_s(),"data":data});
    let _ = util::write_json(&p, &cache);
}
fn record_path(id: &str) -> Option<PathBuf> {
    if id.len() > 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(changes_dir().join(format!("{id}.json")))
}
fn is_locked(item: &Item) -> bool {
    item.policy
        .map(|(p, n)| get_value("HKLM", p, n, false).is_some())
        .unwrap_or(false)
}
fn read_item(item: &Item) -> bool {
    get_value(item.hive, item.path, item.name_value, item.string)
        .map(|v| {
            v == if item.string {
                json!(item.on)
            } else {
                json!(item.on.parse::<u32>().unwrap_or(1))
            }
        })
        .unwrap_or(item.default_on)
}
fn tracking_findings(items: &[Value]) -> (Vec<Value>, Vec<Value>) {
    let active: Vec<&Value> = items
        .iter()
        .filter(|x| x["on"] == true && x["rec"] == "off" && x["locked"] != true)
        .collect();
    if active.is_empty() {
        return (
            vec![],
            vec![json!(super::tr::t("Windows shares only what it needs"))],
        );
    }
    let w = active
        .iter()
        .map(|x| x["w"].as_f64().unwrap_or(1.0))
        .sum::<f64>()
        .min(12.0);
    let names = active
        .iter()
        .take(3)
        .map(|x| x["name"].as_str().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(", ");
    let ids = active.iter().map(|x| x["id"].clone()).collect::<Vec<_>>();
    (
        vec![
            json!({"id":"tracking","area":"tracking","sev":if w>=4.0 {"warn"} else {"info"},"w":w,"title":format!("Windows shares more than it needs: {} settings",active.len()),"desc":format!("{names}. Turning them off doesn't break anything and can be undone."),"tab":"tracking","fix":{"kind":"tracking","arg":ids,"label":format!("Turn off {}",active.len()),"admin":active.iter().any(|x| x["admin"]==true)}}),
        ],
        vec![],
    )
}
pub fn history(limit: usize) -> Value {
    let mut files: Vec<_> = std::fs::read_dir(changes_dir())
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    files.sort_by_key(|p| {
        std::cmp::Reverse(p.file_name().map(|s| s.to_os_string()).unwrap_or_default())
    });
    Value::Array(files.iter().take(limit).filter_map(|p| util::read_json(p)).map(|r| json!({"id":r["id"],"t":r["t"],"label":r["label"],"kind":r["kind"],"area":r["area"],"undone":r["undone"]==true})).collect())
}
pub fn tracking_read() -> Value {
    let items: Vec<Value> = ITEMS.iter().map(|i| json!({"id":i.id,"g":i.group,"name":super::tr::t(i.name),"desc":super::tr::t(i.desc),"on":read_item(i),"rec":if i.id=="speech" {"off"} else {"off"},"w":i.weight,"admin":i.admin,"locked":is_locked(i),"page":i.page,"note":""})).collect();
    let (findings, passed) = tracking_findings(&items);
    let result = json!({"items":items,"groups":{"ads":super::tr::t("Ads and promotions"),"diag":super::tr::t("Diagnostics and activity"),"start":super::tr::t("Start, search and Settings"),"input":super::tr::t("Speech, inking and typing"),"loc":super::tr::t("Location")},"admin":crate::win::is_admin(),"history":history(12),"findings":findings,"passed":passed});
    cache_put("tracking", &result);
    result
}
pub fn tracking_set(ids: &[String], enabled: bool) -> Result<Value, String> {
    let selected: Vec<&Item> = ITEMS
        .iter()
        .filter(|i| ids.iter().any(|id| id == i.id) && !is_locked(i))
        .collect();
    if selected.is_empty() {
        return Err("No available tracking settings were selected".into());
    }
    if selected.iter().any(|i| i.admin) && !crate::win::is_admin() {
        return Ok(json!({"needAdmin":true}));
    }
    let id = util::new_bid();
    let t = util::now_s();
    let mut prev = Vec::new();
    for i in &selected {
        prev.push(json!({"hive":i.hive,"path":i.path,"name":i.name_value,"string":i.string,"old":get_value(i.hive,i.path,i.name_value,i.string)}));
    }
    let label = if selected.len() == 1 {
        format!(
            "{}: turned {}",
            selected[0].name,
            if enabled { "on" } else { "off" }
        )
    } else {
        format!(
            "{} privacy settings turned {}",
            selected.len(),
            if enabled { "on" } else { "off" }
        )
    };
    let file = record_path(&id).unwrap();
    if !util::write_json(
        &file,
        &json!({"id":id,"t":t,"label":label,"kind":"reg","area":"tracking","undone":false,"prev":prev}),
    ) {
        return Err("Could not save the undo backup; no setting was changed".into());
    }
    for (index, i) in selected.iter().enumerate() {
        let raw = if i.string {
            json!(if enabled { i.on } else { i.off })
        } else {
            json!(if enabled {
                i.on.parse::<u32>().unwrap_or(1)
            } else {
                i.off.parse::<u32>().unwrap_or(0)
            })
        };
        if let Err(e) = set_value(i.hive, i.path, i.name_value, Some(&raw)) {
            for x in prev.iter().take(index) {
                let old = x.get("old").filter(|v| !v.is_null());
                let _ = set_value(
                    x["hive"].as_str().unwrap_or("HKCU"),
                    x["path"].as_str().unwrap_or(""),
                    x["name"].as_str().unwrap_or(""),
                    old,
                );
            }
            return Err(format!(
                "Windows refused the setting change; earlier changes were rolled back: {e}"
            ));
        }
    }
    Ok(json!({"ok":true,"backup":id,"label":label,"tracking":tracking_read()}))
}
pub fn undo(id: &str) -> Result<Value, String> {
    let p = record_path(id).ok_or("Invalid undo id")?;
    let mut r = util::read_json(&p).ok_or("Undo record not found")?;
    if r["undone"] == true {
        return Ok(json!({"ok":true,"already":true,"label":r["label"],"area":r["area"]}));
    }
    if r["kind"] == "autostart" {
        let ids = r["ids"]
            .as_array()
            .ok_or("Undo record is invalid")?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>();
        let restored =
            super::optimizer::startup_set(&ids, r["enabled"].as_bool().unwrap_or(false))?;
        if restored["needAdmin"] == true {
            return Ok(json!({"needAdmin":true}));
        }
    } else {
        if !crate::win::is_admin()
            && r["prev"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|x| x["hive"] == "HKLM")
        {
            return Ok(json!({"needAdmin":true}));
        }
        for x in r["prev"].as_array().ok_or("Undo record is invalid")? {
            let old = x.get("old").filter(|v| !v.is_null());
            set_value(
                x["hive"].as_str().unwrap_or("HKCU"),
                x["path"].as_str().unwrap_or(""),
                x["name"].as_str().unwrap_or(""),
                old,
            )?;
        }
    }
    r["undone"] = json!(true);
    r["undoneAt"] = json!(util::now_s());
    let _ = util::write_json(&p, &r);
    Ok(json!({"ok":true,"label":r["label"],"area":r["area"],"tracking":tracking_read()}))
}

pub fn cached() -> Value {
    let p = util::data_path(&["privacy", "cache.json"]);
    let mut c = util::read_json(&p).unwrap_or_else(|| json!({}));
    c["admin"] = json!(crate::win::is_admin());
    c
}
pub fn fix(kind: &str, arg: &Value) -> Result<Value, String> {
    if kind != "tracking" {
        return Err(format!(
            "Privacy fix '{kind}' is not supported by this Windows backend"
        ));
    }
    let ids: Vec<String> = match arg {
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Value::String(s) => vec![s.clone()],
        _ => vec![],
    };
    tracking_set(&ids, false)
}
pub fn open_location(path: &str) -> bool {
    let p = Path::new(path);
    p.exists() && crate::win::reveal_in_explorer(p)
}
pub fn open_uri(uri: &str) -> bool {
    (uri.starts_with("ms-settings:") || uri.starts_with("windowsdefender://"))
        && crate::win::open_target(uri)
}

fn permissions_data() -> Value {
    let categories = [
        ("webcam", "Camera", "privacy-webcam"),
        ("microphone", "Microphone", "privacy-microphone"),
        ("location", "Location", "privacy-location"),
        (
            "graphicsCaptureProgrammatic",
            "Screen capture",
            "privacy-graphicscaptureprogrammatic",
        ),
        ("contacts", "Contacts", "privacy-contacts"),
        ("picturesLibrary", "Pictures", "privacy-pictures"),
        ("documentsLibrary", "Documents", "privacy-documents"),
        ("appointments", "Calendar", "privacy-calendar"),
    ];
    let caps:Vec<Value>=categories.iter().map(|(id,name,page)|{
        let path=format!(r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\{id}");
        let val=get_value("HKCU",&path,"Value",true).unwrap_or(json!("Unknown"));
        let device=get_value("HKLM",&path,"Value",true).unwrap_or(json!("Unknown"));
        let desktop=get_value("HKCU",&format!("{path}\\NonPackaged"),"Value",true).unwrap_or(json!("Unknown"));
        let root=RegKey::predef(HKEY_CURRENT_USER); let mut apps=Vec::new();
        if let Ok(base)=root.open_subkey_with_flags(&path,KEY_READ) {
            if let Ok(subkeys)=base.enum_keys().collect::<Result<Vec<_>,_>>() {
                for sub in subkeys {
                    let (kind,child)=if sub=="NonPackaged" { ("np",format!("{path}\\NonPackaged")) } else if sub.contains('_') { ("pkg",format!("{path}\\{sub}")) } else { continue };
                    let entries=if kind=="np" { root.open_subkey_with_flags(&child,KEY_READ).ok().and_then(|k|k.enum_keys().collect::<Result<Vec<_>,_>>().ok()).unwrap_or_default() } else { vec![sub.clone()] };
                    for ent in entries {
                        let app_path=if kind=="np" {format!("{child}\\{ent}")} else {child.clone()}; let Some(k)=root.open_subkey_with_flags(&app_path,KEY_READ).ok() else {continue};
                        let (app_id,app_key,name,full_path,gone)=if kind=="np" { let id=ent.replace('#',"\\"); let nm=Path::new(&id).file_stem().and_then(|s|s.to_str()).unwrap_or(&id).to_string(); let gone=!Path::new(&id).exists(); (id.clone(),format!("np|{ent}"),nm,id,gone) } else { let nm=sub.split('_').next().unwrap_or(&sub).rsplit('.').next().unwrap_or(&sub).to_string(); (sub.clone(),format!("pkg|{sub}"),nm,String::new(),false) };
                        let value=k.get_value::<String,_>("Value").ok().unwrap_or_default(); let start=k.get_value::<u64,_>("LastUsedTimeStart").ok().and_then(filetime_unix); let stop_raw=k.get_value::<u64,_>("LastUsedTimeStop").ok(); let stop=stop_raw.and_then(filetime_unix); let active=start.is_some()&&stop_raw==Some(0);
                        apps.push(json!({"key":app_key,"kind":kind,"id":app_id,"value":value,"start":start,"stop":stop,"active":active,"name":name,"icon":Value::Null,"path":full_path,"pub":"","gone":gone}));
                    }
                }
            }
        }
        apps.sort_by(|a,b| b["active"].as_bool().cmp(&a["active"].as_bool()).then_with(||b["start"].as_f64().partial_cmp(&a["start"].as_f64()).unwrap_or(std::cmp::Ordering::Equal)));
        json!({"id":id,"name":super::tr::t(name),"page":format!("ms-settings:{page}"),"primary":matches!(*id,"webcam"|"microphone"|"location"),"apps":apps,"user":val,"device":device,"desktop":desktop})
    }).collect();
    let missing: Vec<Value> = caps
        .iter()
        .flat_map(|c| c["apps"].as_array().into_iter().flatten())
        .filter(|a| a["gone"] != true)
        .map(|a| a["key"].clone())
        .collect();
    let now = util::now_s();
    let mut findings = Vec::new();
    for c in caps.iter().filter(|c| c["primary"] == true) {
        let active = c["apps"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["active"] == true);
        if let Some(a) = active {
            findings.push(json!({"id":format!("inuse-{}",c["id"].as_str().unwrap_or("")),"area":"permissions","sev":"info","w":0,"title":format!("{} in use now by {}",c["name"],a["name"]),"desc":"If you do not recognize this app, close it or review its access in Windows Settings.","tab":"permissions","uri":c["page"]}));
        } else {
            let recent = c["apps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| {
                    a["start"]
                        .as_f64()
                        .map(|s| now - s < 7.0 * 86400.0)
                        .unwrap_or(false)
                })
                .count();
            if recent > 0 {
                findings.push(json!({"id":format!("recent-{}",c["id"].as_str().unwrap_or("")),"area":"permissions","sev":"info","w":0,"title":format!("{recent} apps used: {}, this week",c["name"]),"desc":"Review recent access in Windows Settings.","tab":"permissions","uri":c["page"]}));
            }
        }
    }
    json!({"caps":caps,"missing":missing,"now":now,"findings":findings,"passed":if findings.is_empty(){vec![json!("No recent camera or microphone access was recorded")]}else{vec![]}})
}
fn filetime_unix(ft: u64) -> Option<f64> {
    if ft == 0 {
        return None;
    }
    let secs = ft as f64 / 10_000_000.0 - 11_644_473_600.0;
    if secs > 0.0 && secs < 4_102_444_800.0 {
        Some(secs)
    } else {
        None
    }
}
pub fn permissions() -> Value {
    let data = permissions_data();
    cache_put("permissions", &data);
    data
}
pub fn perm_live() -> Value {
    let d = permissions_data();
    let active: Vec<Value> = d["caps"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["apps"].as_array().into_iter().flatten())
        .filter(|a| a["active"] == true)
        .map(|a| json!({"cap":a["id"],"key":a["key"],"start":a["start"]}))
        .collect();
    json!({"active":active,"now":util::now_s()})
}
pub fn perm_details(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let keys: Vec<String> = args
        .first()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(100)
        .map(str::to_string)
        .collect();
    let mut out = serde_json::Map::new();
    let mut icon_specs = Vec::new();
    for (n, key) in keys.iter().enumerate() {
        job.check()?;
        job.progress(
            Some(n as f64 / keys.len().max(1) as f64),
            Some("Reading app details…"),
            Value::Null,
            false,
        );
        if let Some(encoded) = key.strip_prefix("np|") {
            let path = encoded.replace('#', "\\");
            let p = Path::new(&path);
            if p.exists() {
                let name = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("App")
                    .to_string();
                out.insert(
                    key.clone(),
                    json!({"name":name,"pub":"","icon":Value::Null}),
                );
                icon_specs.push((key.clone(), path));
            }
        } else if let Some(family) = key.strip_prefix("pkg|") {
            let simple = family
                .split('_')
                .next()
                .unwrap_or(family)
                .rsplit('.')
                .next()
                .unwrap_or(family);
            out.insert(
                key.clone(),
                json!({"name":simple,"pub":"","icon":Value::Null}),
            );
        }
    }
    let specs: Vec<Value> = icon_specs
        .iter()
        .map(|(_, p)| json!(format!("file:{p}")))
        .collect();
    let icons = super::monitor::icons(&specs, 2.0);
    for (key, path) in icon_specs {
        if let Some(icon) = icons.get(&format!("file:{path}")) {
            if let Some(v) = out.get_mut(&key) {
                v["icon"] = icon.clone();
            }
        }
    }
    job.progress(Some(1.0), Some("Done"), Value::Null, true);
    Ok(Value::Object(out))
}
pub fn icons(paths: &[Value]) -> Value {
    let keyed: Vec<(String, Value)> = paths
        .iter()
        .filter_map(Value::as_str)
        .take(60)
        .map(|p| (p.to_string(), json!(format!("file:{p}"))))
        .collect();
    let specs: Vec<Value> = keyed.iter().map(|(_, v)| v.clone()).collect();
    let got = super::monitor::icons(&specs, 1.5);
    let mut out = serde_json::Map::new();
    for (key, val) in keyed {
        out.insert(
            key,
            got.get(val.as_str().unwrap_or(""))
                .cloned()
                .unwrap_or(Value::Null),
        );
    }
    Value::Object(out)
}

pub fn network() -> Result<Value, String> {
    let script = r#"$ErrorActionPreference='SilentlyContinue'; $p=@{}; Get-Process | ForEach-Object { $p[[int]$_.Id]=@{name=$_.ProcessName;path=$_.Path} }; $l=@(Get-NetTCPConnection -State Listen | ForEach-Object { [pscustomobject]@{proto='TCP';port=$_.LocalPort;addr=$_.LocalAddress;pid=$_.OwningProcess;name=$p[[int]$_.OwningProcess].name;path=$p[[int]$_.OwningProcess].path} }); $u=@(Get-NetUDPEndpoint | ForEach-Object { [pscustomobject]@{proto='UDP';port=$_.LocalPort;addr=$_.LocalAddress;pid=$_.OwningProcess;name=$p[[int]$_.OwningProcess].name;path=$p[[int]$_.OwningProcess].path} }); $est=@(Get-NetTCPConnection -State Established); $apps=@($est | Group-Object OwningProcess | ForEach-Object { $ownPid=[int]$_.Name; $rows=@($_.Group); $proc=$p[$ownPid]; $rem=@($rows | ForEach-Object { $ip=[string]$_.RemoteAddress; $private=($ip -match '^(127\.|10\.|192\.168\.|169\.254\.|::1$|fe80:|fc|fd)' -or ($ip -match '^172\.(1[6-9]|2[0-9]|3[01])\.')); [pscustomobject]@{ip=$ip;port=$_.RemotePort;public=(-not $private)} }); [pscustomobject]@{name=$proc.name;path=$proc.path;pids=@($ownPid);n=$rows.Count;public=@($rem | Where-Object public).Count;remotes=$rem} }); $all=@($l)+@($u); [pscustomobject]@{listen=$all;apps=$apps} | ConvertTo-Json -Depth 5 -Compress"#;
    let raw = util::run_ps(script, 25).ok_or("Windows could not read listening ports")?;
    let listen:Vec<Value>=util::to_array(raw["listen"].clone()).into_iter().map(|x|{
        let ip=x["addr"].as_str().unwrap_or(""); let scope=if ip=="127.0.0.1"||ip=="::1" {"local"} else if ip=="0.0.0.0"||ip=="::" {"all"} else {"lan"};
        json!({"proto":x["proto"],"port":x["port"],"addr":x["addr"],"scope":scope,"pid":x["pid"],"name":x["name"],"path":x["path"],"svc":[],"known":match x["port"].as_u64().unwrap_or(0) {3389=>"Remote Desktop",5900=>"VNC",23=>"Telnet",21=>"FTP",22=>"SSH",_=>""},"system":matches!(x["name"].as_str().unwrap_or("").to_lowercase().as_str(),"system"|"svchost"|"lsass")})
    }).collect();
    let apps = util::to_array(raw["apps"].clone());
    let hosts_path = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())
        + r"\System32\drivers\etc\hosts";
    let mut host_entries = Vec::new();
    let hosts_read = std::fs::read_to_string(&hosts_path);
    let hosts_readable = hosts_read.is_ok();
    if let Ok(text) = hosts_read {
        for line in text
            .lines()
            .map(|s| s.split('#').next().unwrap_or("").trim())
            .filter(|s| !s.is_empty())
        {
            let mut parts = line.split_whitespace();
            if let Some(ip) = parts.next() {
                for host in parts {
                    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".localhost") {
                        continue;
                    }
                    let loopback = ip == "127.0.0.1" || ip == "::1";
                    host_entries.push(json!({"ip":ip,"host":host,"level":if loopback {"warn"} else {"info"},"kind":if loopback {"block"} else {"redirect"}}));
                }
            }
        }
    }
    let blocks = host_entries.iter().filter(|x| x["kind"] == "block").count();
    let hosts = json!({"readable":hosts_readable,"path":hosts_path,"total":if hosts_readable {json!(host_entries.len())} else {Value::Null},"blocks":if hosts_readable {json!(blocks)} else {Value::Null},"entries":host_entries});
    let wifi = super::monitor::network()["wifi"].clone();
    let mut findings = Vec::new();
    let mut passed = Vec::new();
    let exposed: Vec<&Value> = listen
        .iter()
        .filter(|x| x["proto"] == "TCP" && x["scope"] != "local" && x["system"] != true)
        .collect();
    if !exposed.is_empty() {
        findings.push(json!({"id":"listen","area":"network","sev":"info","w":(exposed.len()*2).min(6),"title":format!("{} apps accept connections from other devices",exposed.len()),"desc":"Review these listeners and close the ones you do not recognize.","tab":"network"}));
    } else {
        passed.push(json!("No non-system TCP listeners were found"));
    }
    let flagged = host_entries.iter().filter(|x| x["level"] != "info").count();
    if flagged > 0 {
        findings.push(json!({"id":"hosts-redirect","area":"network","sev":"warn","w":5,"title":"Review custom hosts file entries","desc":"The hosts file contains a loopback redirect. Confirm that you added it intentionally.","tab":"network"}));
    }
    let data = json!({"listen":listen,"apps":apps,"tmpUdp":0,"hosts":hosts,"wifi":wifi,"admin":crate::win::is_admin(),"t":util::now_s(),"findings":findings,"passed":passed});
    cache_put("network", &data);
    Ok(data)
}

pub fn protection(job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    job.progress(
        Some(0.1),
        Some("Reading Windows Security status…"),
        Value::Null,
        false,
    );
    let script = r#"$m=$null; try {$x=Get-MpComputerStatus -ErrorAction Stop; $m=[pscustomobject]@{av=[bool]$x.AntivirusEnabled;rt=[bool]$x.RealTimeProtectionEnabled;mode=[string]$x.AMRunningMode;sig=$(if($x.AntivirusSignatureLastUpdated){$x.AntivirusSignatureLastUpdated.ToString('o')}else{$null});quick=$(if($x.QuickScanEndTime){$x.QuickScanEndTime.ToString('o')}else{$null});full=$(if($x.FullScanEndTime){$x.FullScanEndTime.ToString('o')}else{$null});tamper=[bool]$x.IsTamperProtected;version=[string]$x.AMProductVersion}} catch {}; $fw=$null; try {$fw=@(Get-NetFirewallProfile -ErrorAction Stop | ForEach-Object {[pscustomobject]@{name=[string]$_.Name;on=[bool]$_.Enabled}})} catch {}; [pscustomobject]@{mp=$m;fw=$fw} | ConvertTo-Json -Depth 5 -Compress"#;
    let v = util::run_ps(script, 35).unwrap_or_else(|| json!({"mp":null,"fw":null}));
    let mp = &v["mp"];
    let fw: Vec<Value> = util::to_array(v["fw"].clone())
        .into_iter()
        .map(|x| json!({"name":x["name"],"on":x["on"]==true}))
        .collect();
    let av_known = mp["av"].is_boolean() && mp["rt"].is_boolean();
    let av_on = mp["av"] == true;
    let rt = mp["rt"] == true;
    let fw_known = v["fw"].is_array() && !fw.is_empty();
    let firewall_on = fw_known && fw.iter().all(|x| x["on"] == true);
    let mut findings = Vec::new();
    let mut passed = Vec::new();
    if av_known && av_on && rt {
        passed.push(json!("Microsoft Defender real-time protection is on"));
    } else if av_known {
        findings.push(json!({"id":"defender","area":"protection","sev":"warn","w":10,"title":"Microsoft Defender protection is not active","desc":"Windows reports that Defender antivirus or real-time protection is off.","tab":"protection","uri":"windowsdefender:"}));
    }
    if firewall_on {
        passed.push(json!("Windows Firewall is on for every network"));
    } else if fw_known {
        findings.push(json!({"id":"firewall","area":"protection","sev":"bad","w":12,"title":"Windows Firewall is off for one or more networks","desc":"Review Firewall settings in Windows Security.","tab":"protection","uri":"windowsdefender:"}));
    }
    job.progress(Some(0.95), Some("Done"), Value::Null, false);
    let data = json!({"admin":crate::win::is_admin(),"av":[{"name":"Microsoft Defender Antivirus","on":if av_known { json!(av_on) } else { Value::Null },"uptodate":if av_known { json!(!mp["sig"].is_null()) } else { Value::Null },"defender":true}],"defender":{"active":if av_known { json!(av_on) } else { Value::Null },"mode":mp["mode"],"rt":if av_known { json!(rt) } else { Value::Null },"sig":mp["sig"],"sigDays":Value::Null,"quick":mp["quick"],"quickDays":Value::Null,"full":mp["full"],"tamper":mp["tamper"],"version":mp["version"]},"firewall":{"profiles":fw,"third":[]},"uac":"unknown","secureBoot":Value::Null,"tpm":{"present":Value::Null,"ok":Value::Null,"version":Value::Null},"bitlocker":"unknown","hvci":Value::Null,"lsa":Value::Null,"smartscreen":{"apps":"unknown","edge":"unknown","store":"unknown"},"sac":"unknown","patch":{"kb":Value::Null,"date":Value::Null,"days":Value::Null,"security":Value::Null},"findings":findings,"passed":passed});
    cache_put("protection", &data);
    Ok(data)
}
pub fn quick_scan(job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    job.progress(
        Some(0.05),
        Some("Starting Microsoft Defender quick scan…"),
        Value::Null,
        false,
    );
    let Some((ok, out, err)) = util::run_exe(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-MpScan -ScanType QuickScan -ErrorAction Stop; 'WatchTowerScanComplete'",
        ],
        1800,
    ) else {
        return Err(JobError::Failed(
            "Microsoft Defender scan command timed out or could not start".into(),
        ));
    };
    if !ok {
        return Err(JobError::Failed(format!(
            "Microsoft Defender quick scan failed: {}",
            err.trim()
        )));
    }
    job.progress(Some(1.0), Some("Quick scan finished"), Value::Null, true);
    Ok(json!({"ok":true,"text":out.trim()}))
}
pub fn persistence(job: &mut Job, _args: &[Value]) -> Result<Value, JobError> {
    let v = super::optimizer::startup_list(job)?;
    let src = util::arr(&v, "items");
    let mut items = Vec::new();
    for x in src {
        let origin = util::sv(&x, "origin");
        let ids = util::arr(&x, "ids");
        let sid = serde_json::to_string(&ids).unwrap_or_default();
        let kind = match origin.as_str() {
            "task" => "task",
            "service" => "service",
            "pkg" => "pkg",
            "folder" => "folder",
            _ => "run",
        };
        let on = x["on"].as_bool().unwrap_or(false);
        let missing = x["missing"].as_bool().unwrap_or(false);
        let risk = if missing && on { "medium" } else { "low" };
        items.push(json!({"id":x["id"],"sid":sid,"kind":kind,"name":x["name"],"exe":x["target"],"cmd":x["target"],"pub":x["pub"],"sig":Value::Null,"missing":missing,"risk":risk,"why":[],"on":on,"can":kind,"where":x["path"],"hklm":x["hklm"],"ident":Value::Null,"trusted":false,"trigger":"","user":"","normal":true,"path":x["target"],"hooksOk":true}));
    }
    let high = items
        .iter()
        .filter(|x| x["risk"] == "high" && x["on"] == true)
        .count();
    let counts = json!({"task":items.iter().filter(|x|x["kind"]=="task").count(),"service":items.iter().filter(|x|x["kind"]=="service").count(),"run":items.iter().filter(|x|x["kind"]=="run").count(),"folder":items.iter().filter(|x|x["kind"]=="folder").count(),"hook":0,"ext":0});
    let data = json!({"items":items,"counts":counts,"admin":crate::win::is_admin(),"hooksOk":true,"findings":if high>0 {vec![json!({"id":"persist-high","area":"persistence","sev":"warn","w":(high*4).min(20),"title":format!("{high} missing auto-start entries"),"desc":"Review these entries in the startup manager.","tab":"persistence"})]} else {vec![]},"passed":if high==0 {vec![json!("Startup entries were read; suspicious file identity checks are unavailable.")]} else {vec![]}});
    cache_put("persistence", &data);
    Ok(data)
}
pub fn persist_set(id: &str, enabled: bool, name: &str) -> Result<Value, String> {
    let ids: Vec<String> =
        serde_json::from_str::<Vec<String>>(id).unwrap_or_else(|_| vec![id.to_string()]);
    if ids.is_empty()
        || ids.iter().any(|s| {
            !(s.starts_with("run|")
                || s.starts_with("folder|")
                || s.starts_with("task|")
                || s.starts_with("service|")
                || s.starts_with("pkg|"))
        })
    {
        return Err("Unsupported startup entry identifier".into());
    }
    if ids.iter().any(|s| {
        s.starts_with("run|HKLM")
            || s.starts_with("folder|HKLM")
            || s.starts_with("service|")
            || s.starts_with("task|")
    }) && !crate::win::is_admin()
    {
        return Ok(json!({"needAdmin":true}));
    }
    let bid = util::new_bid();
    let prev = json!({"id":bid,"t":util::now_s(),"label":format!("{}: {}",name,if enabled{"enabled"}else{"disabled"}),"kind":"autostart","area":"persistence","undone":false,"ids":ids,"enabled":!enabled});
    let p = record_path(&bid).unwrap();
    if !util::write_json(&p, &prev) {
        return Err("Could not save the undo backup; no change was made".into());
    }
    let changed = super::optimizer::startup_set(
        prev["ids"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>()
            .as_slice(),
        enabled,
    )?;
    if changed["needAdmin"] == true {
        let _ = std::fs::remove_file(&p);
        return Ok(json!({"needAdmin":true}));
    }
    if changed["ok"] != true {
        let _ = std::fs::remove_file(&p);
        return Err("Windows did not confirm the startup change".into());
    }
    Ok(json!({"ok":true,"backup":bid,"label":prev["label"]}))
}
pub fn trust_list() -> Value {
    crate::settings::load()
        .get("trustedAutostart")
        .cloned()
        .unwrap_or_else(|| json!([]))
}
pub fn trust_ident(_id: &str) -> Result<Value, String> {
    Err(
        "A trustworthy file identity cannot be verified for this startup entry by the Rust backend"
            .into(),
    )
}
pub fn trust_add(_id: &str, _shown: &Value) -> Result<Value, String> {
    Err("Mark as safe requires file identity verification, which is unavailable for this startup entry".into())
}
pub fn trust_remove(_id: &str) -> Result<Value, String> {
    Err("Trust changes are unavailable until startup file identities can be verified".into())
}
pub fn trust_restore(_entries: &Value) -> Result<Value, String> {
    Err("Trust changes are unavailable until startup file identities can be verified".into())
}
pub fn refresh_idents() -> Result<Value, String> {
    Err(
        "Refreshing startup file identities is unavailable until signature verification is ported"
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn tracking_catalog_has_unique_ids_and_complete_registry_targets() {
        let mut ids = HashSet::new();
        for item in ITEMS {
            assert!(ids.insert(item.id), "duplicate tracking id: {}", item.id);
            assert!(!item.path.is_empty());
            assert!(!item.name_value.is_empty());
            assert!(item.off != item.on);
        }
        for needed in ["adid", "diag", "activity", "bing", "speech", "location"] {
            assert!(ITEMS.iter().any(|item| item.id == needed));
        }
    }

    #[test]
    fn tracking_findings_include_a_real_fix_payload() {
        let items = vec![
            json!({"id":"adid","name":"Advertising ID","on":true,"rec":"off","w":2,"locked":false,"admin":false}),
        ];
        let (findings, passed) = tracking_findings(&items);
        assert!(passed.is_empty());
        assert_eq!(findings[0]["fix"]["kind"], "tracking");
        assert_eq!(findings[0]["fix"]["arg"][0], "adid");
    }

    #[test]
    fn undo_ids_cannot_escape_the_privacy_data_folder() {
        assert!(record_path("../settings").is_none());
        assert!(record_path("subdir\\change").is_none());
    }

    #[test]
    fn filetime_conversion_keeps_zero_and_epoch_invalid() {
        assert_eq!(filetime_unix(0), None);
        let unix_epoch_filetime = 116_444_736_000_000_000;
        assert_eq!(filetime_unix(unix_epoch_filetime), None);
        assert!((filetime_unix(unix_epoch_filetime + 10_000_000).unwrap() - 1.0).abs() < 0.01);
    }
}
