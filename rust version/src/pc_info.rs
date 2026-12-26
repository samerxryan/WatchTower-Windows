//! Hardware inventory for the Home screen (`pc_info` / `system.pc_info_fresh`).
//!
//! Windows' own CIM/WMI data is queried once with a single PowerShell call (the same sources the
//! Python engine used: Win32_ComputerSystem, Win32_Processor, WMI monitor classes, ...), then
//! normalized into the exact `pc_info` shape the original UI renders. The result is cached in
//! `%APPDATA%\WatchTower\pcinfo.json` and served instantly on the next start.

use crate::win::{power_status, wide};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const CACHE_VERSION: u32 = 8;
const STALE_AFTER: f64 = 12.0 * 3600.0;
const GB: f64 = 1024.0 * 1024.0 * 1024.0;

static MEM: Mutex<Option<Value>> = Mutex::new(None);

const PS_SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$ProgressPreference = 'SilentlyContinue'
function JoinChars($a) { if ($null -eq $a) { return '' }; $s = ''; foreach ($x in @($a)) { if ($x -ne 0) { $s += [char]$x } }; return $s }
$cs = Get-CimInstance Win32_ComputerSystem
$en = Get-CimInstance Win32_SystemEnclosure
$os = Get-CimInstance Win32_OperatingSystem
$bb = Get-CimInstance Win32_BaseBoard | Select-Object -First 1
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$bios = Get-CimInstance Win32_BIOS
$disp = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$mons = @(Get-CimInstance -Namespace root/wmi WmiMonitorID | ForEach-Object { [pscustomobject]@{ inst=$_.InstanceName; name=(JoinChars $_.UserFriendlyName); maker=(JoinChars $_.ManufacturerName); code=(JoinChars $_.ProductCodeID) } })
$sizes = @(Get-CimInstance -Namespace root/wmi WmiMonitorBasicDisplayParams | ForEach-Object { [pscustomobject]@{ inst=$_.InstanceName; w=$_.MaxHorizontalImageSize; h=$_.MaxVerticalImageSize } })
$conn = @(Get-CimInstance -Namespace root/wmi WmiMonitorConnectionParams | ForEach-Object { [pscustomobject]@{ inst=$_.InstanceName; tech=$_.VideoOutputTechnology } })
$disks = @(Get-PhysicalDisk | ForEach-Object { [pscustomobject]@{ id="$($_.DeviceId)"; name=$_.FriendlyName; media="$($_.MediaType)"; bus="$($_.BusType)"; size=$_.Size } })
if ($disks.Count -eq 0) {
  $disks = @(Get-CimInstance Win32_DiskDrive | ForEach-Object { [pscustomobject]@{ id="$($_.Index)"; name=$_.Model; media=''; bus=$_.InterfaceType; size=$_.Size } })
}
$sysDisk = ''
try { $p = Get-Partition -DriveLetter $env:SystemDrive[0] | Select-Object -First 1; if ($p) { $sysDisk = "$($p.DiskNumber)" } } catch {}
$nets = @(Get-NetAdapter -Physical | Where-Object { $_.Status -eq 'Up' } | ForEach-Object { [pscustomobject]@{ name=$_.InterfaceDescription; speed="$($_.LinkSpeed)"; media="$($_.PhysicalMediaType)" } })
if ($nets.Count -eq 0) {
  $nets = @(Get-CimInstance Win32_NetworkAdapter | Where-Object { $_.NetEnabled -eq $true } | Select-Object -First 1 | ForEach-Object { [pscustomobject]@{ name=$_.Name; speed=''; media='' } })
}
[pscustomobject]@{
  maker="$($cs.Manufacturer)"; model="$($cs.Model)"; family="$($cs.SystemFamily)"; sku="$($cs.SystemSKUNumber)"; chassis=@($en.ChassisTypes); pcType=$cs.PCSystemType; pcTypeEx=$cs.PCSystemTypeEx
  os="$($os.Caption)"; osVer="$($disp.DisplayVersion)"; build="$($os.BuildNumber)"; ubr="$($disp.UBR)"
  bios="$($bios.SMBIOSBIOSVersion)"; board="$($bb.Product)"; boardMaker="$($bb.Manufacturer)"
  cpu=[pscustomobject]@{ name=("$($cpu.Name)").Trim(); cores=$cpu.NumberOfCores; threads=$cpu.NumberOfLogicalProcessors; maxMhz=$cpu.MaxClockSpeed; l2=$cpu.L2CacheSize; l3=$cpu.L3CacheSize; socket=$cpu.SocketDesignation }
  gpus=@(Get-CimInstance Win32_VideoController | ForEach-Object { [pscustomobject]@{ name=$_.Name; pnp=$_.PNPDeviceID; driver=$_.DriverVersion; driverDate="$($_.DriverDate)"; ram=$_.AdapterRAM; w=$_.CurrentHorizontalResolution; h=$_.CurrentVerticalResolution; hz=$_.CurrentRefreshRate } })
  ram=@(Get-CimInstance Win32_PhysicalMemory | ForEach-Object { [pscustomobject]@{ cap=$_.Capacity; speed=$_.Speed; maker=$_.Manufacturer; part=("$($_.PartNumber)").Trim(); slot=$_.DeviceLocator; type=$_.SMBIOSMemoryType } })
  slots=(Get-CimInstance Win32_PhysicalMemoryArray | Measure-Object -Property MemoryDevices -Sum).Sum
  disks=$disks; sysDisk=$sysDisk
  audio=@(Get-CimInstance Win32_SoundDevice | Where-Object { $_.Status -eq 'OK' } | ForEach-Object { $_.Name })
  nets=$nets
  monitors=$mons; monSizes=$sizes; monConn=$conn
} | ConvertTo-Json -Depth 8 -Compress
"#;

const HEALTH_SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$ProgressPreference = 'SilentlyContinue'
$mp = Get-CimInstance -Namespace root/Microsoft/Windows/Defender -ClassName MSFT_MpComputerStatus
$err = @(Get-CimInstance Win32_PnPEntity -Filter 'ConfigManagerErrorCode<>0' | Where-Object { $_.ConfigManagerErrorCode -ne 22 })
$rp = $null; try { $rp = Get-ComputerRestorePoint -ErrorAction Stop | Sort-Object SequenceNumber | Select-Object -Last 1 } catch {}
$av = @(Get-CimInstance -Namespace root/SecurityCenter2 -ClassName AntiVirusProduct | ForEach-Object { $_.displayName })
$admin = [bool]([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
[pscustomobject]@{
  defender = if ($mp) { [bool]$mp.RealTimeProtectionEnabled } else { $null }
  sigAge = if ($mp) { $mp.AntivirusSignatureAge } else { $null }
  antivirus = $av
  deviceErrors = $err.Count
  errorNames = @($err | Select-Object -First 5 | ForEach-Object { $_.Name })
  restore = if ($rp) { $rp.ConvertToDateTime($rp.CreationTime).ToString('o') } else { $null }
  restoreAccess = $admin
} | ConvertTo-Json -Depth 5 -Compress
"#;

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn run_powershell(script: &str, timeout_secs: u64) -> Option<Value> {
    use std::os::windows::process::CommandExt;
    use std::sync::mpsc;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = script.to_string();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let out = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let _ = tx.send(out);
    });
    let out = rx
        .recv_timeout(std::time::Duration::from_secs(timeout_secs))
        .ok()?
        .ok()?;
    if !out.status.success() {
        // Some cmdlets write non-terminating errors to stderr while still producing usable JSON.
        let text = String::from_utf8_lossy(&out.stdout);
        return serde_json::from_str(text.trim()).ok();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    serde_json::from_str(&trimmed[start..=end]).ok()
}

fn cache_path() -> PathBuf {
    crate::settings::data_dir().join("pcinfo.json")
}

fn read_cache() -> Option<Value> {
    let text = std::fs::read_to_string(cache_path()).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    if v.get("v").and_then(Value::as_u64) == Some(CACHE_VERSION as u64) {
        Some(v)
    } else {
        None
    }
}

fn write_cache(info: &Value) {
    let _ = crate::settings::write_json_atomic(&cache_path(), info);
}

fn s(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(x)) => x.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn f(v: &Value, key: &str) -> f64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(x)) => x.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn i(v: &Value, key: &str) -> i64 {
    f(v, key).round() as i64
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn placeholder(t: &str) -> bool {
    matches!(
        t.trim().to_lowercase().as_str(),
        "" | "system product name"
            | "system manufacturer"
            | "system version"
            | "to be filled by o.e.m."
            | "to be filled by oem"
            | "o.e.m."
            | "oem"
            | "default string"
            | "not applicable"
            | "not specified"
            | "none"
            | "invalid"
            | "all series"
            | "base board product name"
            | "base board manufacturer"
            | "x.x"
            | "unknown"
    )
}

fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn brand_of(maker: &str) -> String {
    let first = maker
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == ',' || c == '.')
        .to_lowercase();
    let mapped = match first.as_str() {
        "asustek" | "asus" => "ASUS",
        "asrock" => "ASRock",
        "biostar" => "Biostar",
        "evga" => "EVGA",
        "nzxt" => "NZXT",
        "intel" => "Intel",
        "medion" => "Medion",
        "fujitsu" => "Fujitsu",
        "alienware" => "Alienware",
        "framework" => "Framework",
        "gigabyte" | "gigabyte technology" => "Gigabyte",
        "hewlett-packard" | "hp" => "HP",
        "lenovo" => "Lenovo",
        "dell" => "Dell",
        "acer" => "Acer",
        "micro-star" | "msi" => "MSI",
        "samsung" => "Samsung",
        "microsoft" => "Microsoft",
        "apple" => "Apple",
        "razer" => "Razer",
        "huawei" => "Huawei",
        "xiaomi" => "Xiaomi",
        "lg" => "LG",
        "toshiba" => "Toshiba",
        _ => return maker.split_whitespace().next().unwrap_or("").to_string(),
    };
    mapped.to_string()
}

fn is_virtual(maker: &str, model: &str) -> bool {
    let all = format!("{maker} {model}").to_lowercase();
    [
        "virtualbox",
        "vmware",
        "virtual machine",
        "qemu",
        "kvm",
        "hyper-v",
        "xen",
        "parallels",
    ]
    .iter()
    .any(|k| all.contains(k))
}

fn classify(
    raw: &Value,
    maker_l: &str,
    model_l: &str,
    has_battery: bool,
) -> (&'static str, &'static str) {
    if is_virtual(maker_l, model_l) {
        return ("virtual", "Virtual machine");
    }
    let hay = format!(
        "{} {} {} {}",
        model_l,
        s(raw, "family").to_lowercase(),
        s(raw, "sku").to_lowercase(),
        s(raw, "board").to_lowercase()
    );
    let handheld = [
        "rog ally",
        "legion go",
        "claw",
        "steam deck",
        "gaming zone",
        "onexplayer",
        "onexfly",
        "win 600",
        "win mini",
        "win max",
        "loki",
        "aya neo",
        "ayaneo",
        "gpd win",
        "aokzoe",
        "xplayer",
    ]
    .iter()
    .any(|k| hay.contains(k));
    if handheld {
        return ("handheld", "Handheld");
    }
    let chassis: Vec<i64> = arr(raw, "chassis")
        .iter()
        .filter_map(Value::as_i64)
        .collect();
    let ch = chassis.first().copied().unwrap_or(0);
    let tablet = [
        "surface pro",
        "surface go",
        "flow z13",
        "tablet",
        "detachable",
        "x86 tablet",
    ]
    .iter()
    .any(|k| hay.contains(k));
    if has_battery && tablet {
        return ("tablet", if ch == 32 { "Detachable" } else { "Tablet" });
    }
    let aio = [
        "aio",
        "all-in-one",
        "all in one",
        "imac",
        "aspire c",
        "surface studio",
    ]
    .iter()
    .any(|k| hay.contains(k));
    if !has_battery && aio {
        return ("aio", "All-in-one");
    }
    let mini = [
        "nuc",
        "mini pc",
        "mac mini",
        "macmini",
        "thinkcentre",
        "brix",
        "deskmini",
    ]
    .iter()
    .any(|k| hay.contains(k));
    if !has_battery && mini {
        return ("mini", if ch == 36 { "Stick PC" } else { "Mini PC" });
    }
    if ch == 11 {
        return ("handheld", "Handheld");
    }
    match ch {
        3 | 4 | 5 => ("desktop", "Desktop"),
        6 => ("desktop", "Mini tower"),
        7 => ("desktop", "Tower"),
        8 | 9 | 10 | 14 | 31 => ("laptop", "Laptop"),
        13 => ("aio", "All-in-one"),
        15 => ("desktop", "Compact PC"),
        16 | 35 => ("mini", "Mini PC"),
        30 => ("tablet", "Tablet"),
        32 => ("tablet", "Detachable"),
        34 => ("desktop", "Embedded PC"),
        36 => ("mini", "Stick PC"),
        _ => {
            if i(raw, "pcType") == 2 || has_battery {
                ("laptop", "Laptop")
            } else {
                ("desktop", "Desktop")
            }
        }
    }
}

fn media_name(raw: &str) -> String {
    match raw.trim() {
        "0" | "Unspecified" => "Unspecified".to_string(),
        "3" | "HDD" => "HDD".to_string(),
        "4" | "SSD" => "SSD".to_string(),
        "5" | "SCM" => "SCM".to_string(),
        other if other.starts_with("Fixed hard disk") => "HDD".to_string(),
        other if other.starts_with("Removable") => "Removable".to_string(),
        other => clean(other),
    }
}

fn bus_name(raw: &str) -> String {
    match raw.trim() {
        "0" | "Unknown" => "Unknown".to_string(),
        "1" => "SCSI".to_string(),
        "2" => "ATAPI".to_string(),
        "3" => "ATA".to_string(),
        "7" | "USB" => "USB".to_string(),
        "8" => "RAID".to_string(),
        "10" | "SAS" => "SAS".to_string(),
        "11" | "SATA" => "SATA".to_string(),
        "14" | "Virtual" => "Virtual".to_string(),
        "17" | "NVMe" => "NVMe".to_string(),
        other => clean(other),
    }
}

fn cap(size: f64) -> String {
    if size >= 0.95e12 {
        let tb = (size / 1e12 * 10.0).round() / 10.0;
        if (tb - tb.round()).abs() < 0.05 {
            format!("{} TB", tb.round() as i64)
        } else {
            format!("{tb:.1} TB")
        }
    } else {
        format!("{} GB", (size / 1e9).round() as i64)
    }
}

fn sys_drive_usage() -> (f64, f64, f64) {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let root = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    let root_w = wide(format!("{}\\", root.trim_end_matches('\\')));
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(root_w.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok != 0 && total > 0 {
        let used = total.saturating_sub(free);
        (total as f64, used as f64, free as f64)
    } else {
        (0.0, 0.0, 0.0)
    }
}

fn gpu_is_discrete(name: &str) -> bool {
    let n = name.to_lowercase();
    if [
        "intel",
        "uhd",
        "iris",
        "hd graphics",
        "radeon graphics",
        "vega",
        "microsoft basic",
        "virtual",
        "llvmpipe",
    ]
    .iter()
    .any(|k| n.contains(k))
    {
        return false;
    }
    [
        "geforce",
        "rtx",
        "gtx",
        "quadro",
        "radeon rx",
        "radeon pro",
        "firepro",
        "arc ",
    ]
    .iter()
    .any(|k| n.contains(k))
}

fn driver_count() -> Option<u64> {
    // Count installed driver packages from the registry's DriverStore equivalent (PnP signed drivers).
    use winreg::enums::*;
    use winreg::RegKey;
    let root = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"SYSTEM\CurrentControlSet\Control\Class", KEY_READ)
        .ok()?;
    let mut count = 0u64;
    for class in root.enum_keys().flatten() {
        if let Ok(k) = root.open_subkey_with_flags(&class, KEY_READ) {
            count += k.enum_keys().flatten().count() as u64;
        }
    }
    Some(count)
}

fn program_count() -> Option<u64> {
    use winreg::enums::*;
    use winreg::RegKey;
    let mut seen = std::collections::HashSet::new();
    for (hive, view) in [
        (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
        (HKEY_CURRENT_USER, KEY_WOW64_64KEY),
    ] {
        if let Ok(key) = RegKey::predef(hive).open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            KEY_READ | view,
        ) {
            for name in key.enum_keys().flatten() {
                if let Ok(sub) = key.open_subkey_with_flags(&name, KEY_READ | view) {
                    let display: String = sub.get_value("DisplayName").unwrap_or_default();
                    let version: String = sub.get_value("DisplayVersion").unwrap_or_default();
                    let sys: String = sub.get_value("SystemComponent").unwrap_or_default();
                    if !display.trim().is_empty() && sys != "1" {
                        seen.insert((display.to_lowercase(), version.to_lowercase(), hive, view));
                    }
                }
            }
        }
    }
    Some(seen.len() as u64)
}

/// Turn the raw WMI JSON into the `pc_info` object the UI expects.
fn build_info(raw: &Value) -> Value {
    let battery = power_status();
    let mut maker = s(raw, "maker");
    let mut model = s(raw, "model");
    let family = s(raw, "family");
    let board = s(raw, "board");
    let board_maker = s(raw, "boardMaker");
    if placeholder(&maker) && !placeholder(&board_maker) {
        maker = board_maker.clone();
    }
    if placeholder(&model) {
        model = if placeholder(&board) {
            String::new()
        } else {
            board.clone()
        };
    }
    let family = if placeholder(&family) {
        String::new()
    } else {
        clean(&family)
    };
    let model = clean(&model);
    let brand = brand_of(&maker);
    let mut nice = if !family.is_empty() {
        family.clone()
    } else {
        model.clone()
    };
    if !brand.is_empty()
        && !nice.is_empty()
        && !nice.to_lowercase().starts_with(&brand.to_lowercase())
    {
        nice = format!("{brand} {nice}");
    }
    if nice.is_empty() {
        nice = "This PC".to_string();
    }
    let code = if model.contains('_') {
        model.rsplit('_').next().unwrap_or("").to_string()
    } else if model != nice && !model.is_empty() && model != "This PC" {
        model.clone()
    } else {
        String::new()
    };
    let (ptype, ptype_name) = classify(
        raw,
        &maker.to_lowercase(),
        &model.to_lowercase(),
        battery.has_battery,
    );

    let os_caption = s(raw, "os").replace("Microsoft ", "");
    let os_ver = s(raw, "osVer");
    let os_full = format!("{} {}", os_caption.trim(), os_ver.trim())
        .trim()
        .to_string();

    let mut comps: Vec<Value> = Vec::new();

    // ---- Processor ----
    let cpu = raw.get("cpu").cloned().unwrap_or(Value::Null);
    let cpu_name = clean(&s(&cpu, "name"));
    let base_ghz = i(&cpu, "maxMhz") as f64 / 1000.0;
    let l3_mb = (i(&cpu, "l3") as f64 / 1024.0).round() as i64;
    comps.push(json!({
        "id": "cpu", "name": "Processor", "title": cpu_name,
        "rows": [
            ["Cores", i(&cpu, "cores").to_string()],
            ["Threads", i(&cpu, "threads").to_string()],
            ["Base clock", format!("{base_ghz:.1} GHz")],
            ["L3 cache", format!("{l3_mb} MB")],
        ]
    }));

    // ---- Graphics ----
    let gpus: Vec<Value> = arr(raw, "gpus")
        .iter()
        .filter(|g| !s(g, "name").is_empty())
        .cloned()
        .collect();
    let real: Vec<&Value> = {
        let non_virtual: Vec<&Value> = gpus
            .iter()
            .filter(|g| !s(g, "name").to_lowercase().contains("basic render"))
            .collect();
        if non_virtual.is_empty() {
            gpus.iter().collect()
        } else {
            non_virtual
        }
    };
    let dgpu = real
        .iter()
        .find(|g| gpu_is_discrete(&s(g, "name")))
        .copied()
        .or_else(|| real.first().copied());
    if let Some(dgpu) = dgpu {
        let name = clean(&s(dgpu, "name"));
        let mut rows: Vec<Value> = Vec::new();
        let vram_bytes = i(dgpu, "ram") as f64;
        if vram_bytes > 0.0
            && (name.to_lowercase().contains("nvidia") || name.to_lowercase().contains("radeon"))
        {
            // Win32_VideoController.AdapterRAM saturates at 4 GB for many cards; only show when sensible.
            let gb = (vram_bytes / GB * 10.0).round() / 10.0;
            if (0.1..=128.0).contains(&gb) {
                rows.push(json!([
                    "Memory",
                    format!(
                        "{} GB",
                        if (gb - gb.round()).abs() < 0.05 {
                            format!("{}", gb.round() as i64)
                        } else {
                            format!("{gb:.1}")
                        }
                    )
                ]));
            }
        }
        let igpu = real
            .iter()
            .find(|g| **g != dgpu && !gpu_is_discrete(&s(g, "name")))
            .copied();
        if let Some(ig) = igpu {
            rows.push(json!(["Integrated", clean(&s(ig, "name"))]));
        }
        for other in real.iter().filter(|g| **g != dgpu && Some(**g) != igpu) {
            let on = clean(&s(other, "name"));
            if !on.is_empty() {
                rows.push(json!(["Other graphics", on]));
            }
        }
        rows.push(json!(["Driver", s(dgpu, "driver")]));
        comps.push(json!({
            "id": "gpu", "name": "Graphics", "title": name, "rows": rows,
            "others": real.iter().filter(|g| **g != dgpu && !gpu_is_discrete(&s(g, "name"))).map(|g| json!({"name": clean(&s(g, "name")), "kind": "integrated"})).collect::<Vec<_>>()
        }));
    }

    // ---- Memory ----
    let rams = arr(raw, "ram");
    let ram_total_bytes: f64 = rams.iter().map(|r| f(r, "cap")).sum();
    let ram_speed = rams.iter().map(|r| i(r, "speed")).max().unwrap_or(0);
    let ram_type = rams.first().map(|r| i(r, "type")).unwrap_or(0);
    let ram_type_name = match ram_type {
        34 => "DDR5",
        26 => "DDR4",
        24 => "DDR3",
        35 => "LPDDR5",
        30 => "LPDDR4",
        _ => "",
    };
    let slots = i(raw, "slots").max(rams.len() as i64).max(1) as usize;
    let ram_maker = rams.first().map(|r| s(r, "maker")).unwrap_or_default();
    let modules_text = if slots > rams.len() {
        format!("{} of {} slots, free slots available", rams.len(), slots)
    } else {
        format!("{} of {} slots", rams.len(), slots)
    };
    comps.push(json!({
        "id": "ram", "name": "Memory",
        "title": format!("{} GB {}", (ram_total_bytes / GB).round() as i64, ram_type_name).trim(),
        "rows": [
            ["Speed", if ram_speed > 0 { format!("{ram_speed} MT/s") } else { "—".into() }],
            ["Manufacturer", if ram_maker.is_empty() { "—".into() } else { ram_maker }],
            ["Modules", modules_text],
        ],
        "slots": slots, "modules": rams.len()
    }));

    // ---- Storage ----
    let (du_total, du_used, du_free) = sys_drive_usage();
    let disks = arr(raw, "disks");
    let sys_id = s(raw, "sysDisk");
    let sysd = disks
        .iter()
        .find(|d| !sys_id.is_empty() && s(d, "id") == sys_id)
        .or_else(|| disks.first());
    let sz = sysd.map(|d| f(d, "size")).unwrap_or(0.0);
    let size = if sz > 0.0 { sz } else { du_total };
    let disk_title = match sysd {
        Some(d) if !s(d, "name").is_empty() => format!("{} {}", clean(&s(d, "name")), cap(size)),
        _ => format!("Disk {}", cap(size)),
    };
    let media = sysd.map(|d| media_name(&s(d, "media"))).unwrap_or_default();
    let bus = sysd.map(|d| bus_name(&s(d, "bus"))).unwrap_or_default();
    let dtype = format!("{} {}", media, bus)
        .trim()
        .replace("Unspecified", "");
    let mut disk_rows = vec![
        json!([
            "Type",
            if dtype.trim().is_empty() {
                "—"
            } else {
                dtype.trim()
            }
        ]),
        json!([
            "Used on C:",
            format!("{} GB", (du_used / GB).round() as i64)
        ]),
        json!([
            "Free on C:",
            format!("{} GB", (du_free / GB).round() as i64)
        ]),
        json!(["Disks", disks.len().to_string()]),
    ];
    if let Some(d) = sysd {
        for other in disks
            .iter()
            .filter(|o| !std::ptr::eq(*o, d) && !s(o, "name").is_empty())
        {
            let label = format!("{} {}", clean(&s(other, "name")), cap(f(other, "size")))
                .trim()
                .to_string();
            disk_rows.push(json!(["Other drive", label]));
        }
    }
    comps.push(json!({
        "id": "ssd", "name": "Storage", "title": disk_title, "rows": disk_rows,
        "bar": if du_total > 0.0 { (du_used / du_total * 1000.0).round() / 1000.0 } else { 0.0 }
    }));

    // ---- Displays ----
    let sizes = arr(raw, "monSizes");
    let conns = arr(raw, "monConn");
    let mut mons: Vec<Value> = Vec::new();
    for m in arr(raw, "monitors") {
        let inst = s(m, "inst");
        let sz_entry = sizes.iter().find(|z| s(z, "inst") == inst);
        let w = sz_entry.map(|z| f(z, "w")).unwrap_or(0.0);
        let h = sz_entry.map(|z| f(z, "h")).unwrap_or(0.0);
        let inches = if w > 0.0 && h > 0.0 {
            Some(((w * w + h * h).sqrt() / 2.54).round() as i64)
        } else {
            None
        };
        let tech = conns
            .iter()
            .find(|c| s(c, "inst") == inst)
            .map(|c| i(c, "tech"))
            .unwrap_or(0);
        let internal = matches!(tech, 6 | 11 | 13 | 0 | 0x80000000);
        let maker_code = s(m, "maker").to_uppercase();
        let vendor = match maker_code.as_str() {
            "AUO" => "AU Optronics",
            "BOE" => "BOE",
            "CMN" => "Chimei Innolux",
            "SDC" => "Samsung Display",
            "LGD" => "LG Display",
            "SHP" => "Sharp",
            "DEL" => "Dell",
            "SAM" | "SEC" => "Samsung",
            "LEN" => "Lenovo",
            "ACR" => "Acer",
            "ACI" | "AUS" => "ASUS",
            "HWP" | "HPN" => "HP",
            "MSI" => "MSI",
            "VSC" => "ViewSonic",
            "PHL" => "Philips",
            "MI" => "",
            _ => &maker_code,
        };
        let label = clean(&s(m, "name"));
        let code = clean(&s(m, "code"));
        let mut text_parts: Vec<String> = Vec::new();
        if !vendor.is_empty() {
            text_parts.push(vendor.to_string());
        }
        if !label.is_empty() {
            text_parts.push(label.clone());
        } else if !code.is_empty() {
            text_parts.push(code.clone());
        }
        if let Some(i) = inches {
            text_parts.push(format!("{i}\""));
        }
        let code_val = if code.is_empty() {
            Value::Null
        } else {
            Value::String(code.clone())
        };
        mons.push(json!({
            "vendor": vendor, "name": label, "code": code_val,
            "inches": inches, "internal": internal, "inst": inst,
            "_row": [if internal { "Internal" } else { "External" }, text_parts.join(" ")]
        }));
    }
    // WMI monitor names are often unavailable; fall back to screen resolution entries so the card still shows.
    if mons.is_empty() {
        let mut seen = std::collections::HashSet::new();
        for g in &gpus {
            let w = i(g, "w");
            let h = i(g, "h");
            if w > 0 && h > 0 && seen.insert((w, h)) {
                mons.push(json!({
                    "vendor": "", "name": format!("{w} × {h}"), "code": Value::Null, "inches": null,
                    "internal": false, "inst": format!("display-{w}x{h}"),
                    "_row": ["External", format!("{w} × {h}")]
                }));
            }
        }
    }
    if !mons.is_empty() {
        let rows: Vec<Value> = mons
            .iter()
            .map(|m| m.get("_row").cloned().unwrap_or(Value::Null))
            .collect();
        for m in &mut mons {
            if let Value::Object(map) = m {
                map.remove("_row");
            }
        }
        let n = mons.len();
        comps.push(json!({
            "id": "display", "name": "Displays",
            "title": if n > 1 { format!("{n} displays") } else { format!("{n} display") },
            "rows": rows, "monitors": mons
        }));
    }

    // ---- Battery ----
    if battery.has_battery {
        if let Some(pct) = battery.percent {
            let charging = battery.charging.unwrap_or(false);
            comps.push(json!({
                "id": "battery", "name": "Battery",
                "title": if charging { format!("{pct}%, charging") } else { format!("{pct}%") },
                "rows": [["Status", if battery.on_ac || charging { "Plugged in" } else { "On battery" }]]
            }));
        }
    }

    // ---- Network ----
    if let Some(net) = arr(raw, "nets").first() {
        let speed = clean(&s(net, "speed"));
        let media = clean(&s(net, "media"));
        let net_title = {
            let n = clean(&s(net, "name"));
            if n.is_empty() {
                "Network".to_string()
            } else {
                n
            }
        };
        comps.push(json!({
            "id": "wifi", "name": "Network",
            "title": net_title,
            "rows": [
                ["Link", if speed.is_empty() { "—".into() } else { speed }],
                ["Type", if media.is_empty() || media == "0" { "—".into() } else { media }],
            ]
        }));
    }

    // ---- Audio ----
    if let Some(audio) = arr(raw, "audio").first().and_then(Value::as_str) {
        let others: Vec<&str> = arr(raw, "audio")
            .iter()
            .skip(1)
            .take(2)
            .filter_map(Value::as_str)
            .collect();
        comps.push(json!({
            "id": "audio", "name": "Audio", "title": clean(audio),
            "rows": [["Others", if others.is_empty() { "—".to_string() } else { others.join(", ") }]]
        }));
    }

    // ---- System ----
    let build = s(raw, "build");
    let ubr = s(raw, "ubr");
    let build_text = if ubr.is_empty() {
        build.clone()
    } else {
        format!("{build}.{ubr}")
    };
    comps.push(json!({
        "id": "sys", "name": "System", "title": os_full,
        "rows": [
            ["Build", if build_text.is_empty() { "—".into() } else { build_text }],
            ["BIOS", if s(raw, "bios").is_empty() { "—".into() } else { clean(&s(raw, "bios")) }],
            ["Motherboard", if board.is_empty() { "—".into() } else { clean(&board) }],
        ]
    }));

    let free_c = (du_free / GB).round() as i64;
    json!({
        "model": nice,
        "code": code,
        "type": ptype,
        "typeName": ptype_name,
        "maker": maker,
        "os": os_full,
        "build": build,
        "bios": s(raw, "bios"),
        "components": comps,
        "facts": {
            "drivers": driver_count(),
            "programs": program_count(),
            "freeC": free_c
        },
        "ts": now_secs(),
        "v": CACHE_VERSION
    })
}

fn gather() -> Option<Value> {
    let raw = run_powershell(PS_SCRIPT, 45)?;
    let info = build_info(&raw);
    write_cache(&info);
    *MEM.lock().unwrap() = Some(info.clone());
    Some(info)
}

/// Instantly available inventory: memory, then cache, then a fresh measurement.
pub fn pc_info() -> Value {
    if let Ok(guard) = MEM.lock() {
        if let Some(v) = guard.as_ref() {
            return v.clone();
        }
    }
    if let Some(cached) = read_cache() {
        if let Ok(mut guard) = MEM.lock() {
            *guard = Some(cached.clone());
        }
        // Refresh stale data in the background for the next caller.
        let stale =
            now_secs() - cached.get("ts").and_then(Value::as_f64).unwrap_or(0.0) > STALE_AFTER;
        if stale {
            std::thread::spawn(|| {
                let _ = gather();
            });
        }
        return cached;
    }
    gather().unwrap_or_else(fallback_info)
}

/// Instantly available inventory without starting a measurement: the in-memory copy, else
/// the saved `pcinfo.json`, else `None`. Used by `pcfit.assess`, which must stay cheap.
pub fn cached_info() -> Option<Value> {
    if let Ok(guard) = MEM.lock() {
        if let Some(v) = guard.as_ref() {
            return Some(v.clone());
        }
    }
    read_cache()
}

/// Force a new measurement (the Home PC sheet calls this while it is open).
pub fn pc_info_fresh() -> Value {
    gather().unwrap_or_else(|| {
        MEM.lock()
            .ok()
            .and_then(|g| g.clone())
            .or_else(read_cache)
            .unwrap_or_else(fallback_info)
    })
}

fn fallback_info() -> Value {
    let cpu_name = sysinfo::System::name().unwrap_or_else(|| "Processor".to_string());
    let battery = power_status();
    let comps = vec![
        json!({"id":"cpu","name":"Processor","title":clean(&cpu_name),"rows":[["Cores","—"],["Threads","—"],["Base clock","—"],["L3 cache","—"]]}),
        json!({"id":"sys","name":"System","title":"Windows","rows":[["Build","—"],["BIOS","—"],["Motherboard","—"]]}),
    ];
    let (ptype, ptype_name) = if battery.has_battery {
        ("laptop", "Laptop")
    } else {
        ("desktop", "Desktop")
    };
    json!({
        "model": "This PC", "code": "", "type": ptype, "typeName": ptype_name, "maker": "",
        "os": "Windows", "build": "", "bios": "", "components": comps,
        "facts": {"drivers": null, "programs": null, "freeC": 0}, "ts": now_secs(), "v": CACHE_VERSION
    })
}

/// Home's health summary: antivirus, devices with errors, latest restore point.
/// Cached for two minutes so re-opening Home does not launch PowerShell every time.
pub fn health_summary() -> Value {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Mutex<Option<(f64, Value)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((at, v)) = guard.as_ref() {
            if now_secs() - at < 120.0 {
                return v.clone();
            }
        }
    }
    let value = run_powershell(HEALTH_SCRIPT, 40).unwrap_or_else(|| {
        json!({
            "defender": null, "sigAge": null, "antivirus": [], "deviceErrors": 0,
            "errorNames": [], "restore": null, "restoreAccess": crate::win::is_admin()
        })
    });
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((now_secs(), value.clone()));
    }
    value
}

/// Connected displays with position, refresh rate and flags, in the original `system.displays` shape.
pub fn displays() -> Vec<Value> {
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, MONITORINFOEXW};
    use windows_sys::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

    struct Ctx {
        out: Vec<Value>,
        index: usize,
    }
    unsafe extern "system" fn cb(
        hmon: windows_sys::Win32::Graphics::Gdi::HMONITOR,
        _hdc: windows_sys::Win32::Graphics::Gdi::HDC,
        _rect: *mut windows_sys::Win32::Foundation::RECT,
        lparam: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::BOOL {
        let ctx = &mut *(lparam as *mut Ctx);
        let mut mi: MONITORINFOEXW = std::mem::zeroed();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut _) != 0 {
            let r = mi.monitorInfo.rcMonitor;
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            let device = crate::win::from_wide_ptr(mi.szDevice.as_ptr());
            let primary = mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0;
            ctx.out.push(json!({
                "device": device,
                "x": r.left, "y": r.top, "w": w, "h": h, "hz": 60,
                "primary": primary, "lw": w, "lh": h, "mons": [],
                "index": ctx.index
            }));
            ctx.index += 1;
        }
        1
    }
    let mut ctx = Ctx {
        out: Vec::new(),
        index: 0,
    };
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(cb),
            &mut ctx as *mut Ctx as isize,
        );
    }
    // Refresh rate per display via EnumDisplaySettingsW.
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS,
    };
    for d in &mut ctx.out {
        if let Some(device) = d.get("device").and_then(Value::as_str) {
            let dev_w = wide(device);
            let mut dm: DEVMODEW = unsafe { std::mem::zeroed() };
            dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            let ok =
                unsafe { EnumDisplaySettingsW(dev_w.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) };
            if ok != 0 {
                d["hz"] = json!(dm.dmDisplayFrequency.max(1));
                d["w"] = json!(dm.dmPelsWidth);
                d["h"] = json!(dm.dmPelsHeight);
            }
        }
    }
    ctx.out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_formats_like_people_say_it() {
        assert_eq!(cap(512_000_000_000.0), "512 GB");
        assert_eq!(cap(1_000_000_000_000.0), "1 TB");
        assert_eq!(cap(2_000_000_000_000.0), "2 TB");
        assert_eq!(cap(1_500_000_000_000.0), "1.5 TB");
    }

    #[test]
    fn placeholders_and_brands() {
        assert!(placeholder("System Product Name"));
        assert!(placeholder("  "));
        assert!(!placeholder("ROG STRIX Z790"));
        assert_eq!(brand_of("ASUSTeK COMPUTER INC."), "ASUS");
        assert_eq!(brand_of("Micro-Star International Co., Ltd."), "MSI");
    }

    #[test]
    fn virtual_machines_are_classified() {
        let raw = json!({});
        assert_eq!(
            classify(&raw, "vmware, inc.", "vmware virtual platform", false).0,
            "virtual"
        );
    }

    #[test]
    fn build_info_has_expected_components() {
        let raw = json!({
            "maker": "Dell Inc.", "model": "XPS 15 9530", "family": "XPS", "board": "0ABC", "boardMaker": "Dell Inc.",
            "os": "Microsoft Windows 11 Pro", "osVer": "23H2", "build": "22631", "ubr": "3155",
            "bios": "1.0.0", "chassis": [10],
            "cpu": {"name": "Intel(R) Core(TM) i7-13700H", "cores": 14, "threads": 20, "maxMhz": 5000, "l3": 24576},
            "gpus": [{"name": "NVIDIA GeForce RTX 4060 Laptop GPU", "driver": "31.0.15.1", "ram": 8589934592u64}],
            "ram": [{"cap": 8589934592u64, "speed": 4800, "maker": "Micron", "type": 34}],
            "slots": 2, "disks": [{"id": "0", "name": "NVMe WD PC SN810", "media": "SSD", "bus": "NVMe", "size": 1024209543168u64}],
            "audio": ["Realtek Audio"], "nets": [{"name": "Intel Wi-Fi 6E", "speed": "1 Gbps", "media": "Native 802.11"}],
            "monitors": [], "monSizes": [], "monConn": []
        });
        let info = build_info(&raw);
        assert_eq!(info["type"], "laptop");
        assert_eq!(info["model"], "Dell XPS");
        let comps = info["components"].as_array().unwrap();
        for id in ["cpu", "gpu", "ram", "ssd", "sys"] {
            assert!(
                comps.iter().any(|c| c["id"] == id),
                "missing component {id}"
            );
        }
        let ram = comps.iter().find(|c| c["id"] == "ram").unwrap();
        // SMBIOS type 34 is DDR5.
        assert_eq!(ram["title"], "8 GB DDR5");
        let gpu = comps.iter().find(|c| c["id"] == "gpu").unwrap();
        assert_eq!(gpu["title"], "NVIDIA GeForce RTX 4060 Laptop GPU");
    }
}
