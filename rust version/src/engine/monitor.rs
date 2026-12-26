//! Live Monitor backend: processes grouped by program, icons, memory/GPU facts, disks with Windows' health
//! counters, network adapters + Wi-Fi + connections, public IP, DNS test/change/undo, battery report and
//! device/event health. Everything is real, read from Windows through sysinfo, Win32 and PowerShell; where the
//! original used a third-party library (NVML for NVIDIA) the closest Windows source is used and unknown fields
//! are left `null` instead of being guessed.

use super::{tr, util};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::net::UdpSocket;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MB: f64 = 1024.0 * 1024.0;
const GB: f64 = 1024.0 * 1024.0 * 1024.0;

fn admin() -> bool {
    crate::win::is_admin()
}

fn round_to(v: f64, d: i32) -> f64 {
    let m = 10f64.powi(d);
    (v * m).round() / m
}

// ======================================================================================= processes
static DISK_PREV: OnceLock<Mutex<HashMap<u32, (u64, Instant)>>> = OnceLock::new();

fn sys_dirs() -> String {
    std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".into())
        .to_lowercase()
}

fn display_of(exe: &str) -> String {
    let stem = exe.trim_end_matches(".exe");
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => stem.to_string(),
    }
}

fn proc_snapshot() -> sysinfo::System {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(210)));
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    sys
}

pub fn processes(known: &[String]) -> Value {
    let sys = proc_snapshot();
    let ncpu = sys.cpus().len().max(1) as f64;
    let now = Instant::now();
    let mut prev = DISK_PREV
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut next: HashMap<u32, (u64, Instant)> = HashMap::new();
    let sysdir = sys_dirs();
    let own = std::process::id();
    let mut groups: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    let known_set: std::collections::HashSet<String> = known.iter().cloned().collect();
    let mut total = 0usize;
    for (pid, p) in sys.processes() {
        total += 1;
        let name = p.name().to_string_lossy().to_string();
        if name.is_empty() {
            continue;
        }
        let exe = if name.to_lowercase().ends_with(".exe") {
            name.clone()
        } else {
            format!("{name}.exe")
        };
        let key = exe.to_lowercase();
        let path = p
            .exe()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_default();
        let system = path.is_empty() || path.to_lowercase().starts_with(&sysdir);
        let cpu = p.cpu_usage() as f64 / ncpu;
        let ram = p.memory() as f64 / MB;
        let du = p.disk_usage();
        let io = du.total_read_bytes + du.total_written_bytes;
        let mut rate = 0.0;
        if let Some((pio, pt)) = prev.get(&pid.as_u32()) {
            let dt = now.duration_since(*pt).as_secs_f64().max(0.05);
            if io >= *pio {
                rate = (io - *pio) as f64 / MB / dt;
            }
        }
        next.insert(pid.as_u32(), (io, now));
        let g = groups.entry(key.clone()).or_insert_with(|| {
            json!({
                "key": key, "n": display_of(&exe), "exe": exe, "path": path, "sys": system,
                "k": 0, "pids": [], "cpu": 0.0, "ram": 0.0, "gpu": 0.0, "disk": 0.0, "net": 0,
            })
        });
        let n = g["k"].as_i64().unwrap_or(0) + 1;
        g["k"] = json!(n);
        g["pids"]
            .as_array_mut()
            .map(|a| a.push(json!(pid.as_u32())));
        g["cpu"] = json!(g["cpu"].as_f64().unwrap_or(0.0) + cpu);
        g["ram"] = json!(g["ram"].as_f64().unwrap_or(0.0) + ram);
        g["disk"] = json!(g["disk"].as_f64().unwrap_or(0.0) + rate);
        if pid.as_u32() == own {
            g["own"] = json!(true);
        }
    }
    *prev = next;
    let mut list: Vec<Value> = groups
        .into_values()
        .map(|mut g| {
            g["cpu"] = json!(round_to(
                g["cpu"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0),
                2
            ));
            g["ram"] = json!(round_to(g["ram"].as_f64().unwrap_or(0.0), 1));
            g["disk"] = json!(round_to(g["disk"].as_f64().unwrap_or(0.0), 2));
            g["gpu"] = json!(0.0);
            let key = g["key"].as_str().unwrap_or("").to_string();
            if known_set.contains(&key) {
                if let Some(o) = g.as_object_mut() {
                    o.remove("icon");
                }
            }
            g
        })
        .collect();
    list.sort_by(|a, b| {
        b["ram"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&a["ram"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    json!({
        "list": list, "total": total, "gpuPerProcess": false, "admin": admin(),
    })
}

pub fn prepare() -> bool {
    // Nothing persistent is opened (the Rust reader samples on demand); report that no warm-up started.
    false
}

// ======================================================================================= icons
static ICON_CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();

fn ps_quote(s: &str) -> String {
    util::psq(s)
}

/// Look up shell icons for `specs` (`file:<path>`, `ext:.mp4`, `dir:`, `stock:<name>`, `windows`).
/// Real icons are extracted through the Windows shell / System.Drawing; unsupported kinds are omitted.
pub fn icons(specs: &[Value], budget: f64) -> Value {
    let t0 = Instant::now();
    let max = Duration::from_secs_f64(budget.clamp(0.2, 10.0));
    let cache = ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut out = Map::new();
    let mut missing: Vec<String> = Vec::new();
    {
        let c = cache.lock().unwrap_or_else(|e| e.into_inner());
        for s in specs.iter().take(400) {
            let Some(spec) = s.as_str() else { continue };
            if let Some(Some(uri)) = c.get(spec) {
                out.insert(spec.to_string(), json!(uri));
            } else if !c.contains_key(spec) {
                missing.push(spec.to_string());
            }
        }
    }
    if missing.is_empty() {
        return Value::Object(out);
    }
    // Build one PowerShell script that extracts as many icons as fit the budget.
    let temp_dir = std::env::temp_dir();
    let mut lines: Vec<String> = Vec::new();
    lines.push("$ErrorActionPreference='SilentlyContinue'".into());
    lines.push("Add-Type -AssemblyName System.Drawing".into());
    lines.push("$out = @{}".into());
    lines.push(format!(
        "$tmp = '{}'",
        ps_quote(&temp_dir.to_string_lossy())
    ));
    for spec in &missing {
        let (kind, val) = spec.split_once(':').unwrap_or(("", ""));
        let target_expr = match kind {
            "file" => format!("'{}'", ps_quote(val)),
            "dir" => format!("'{}'", ps_quote(val)),
            "ext" => {
                let ext = val
                    .trim_start_matches('.')
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .collect::<String>();
                format!("(Join-Path $tmp ('wt_ic_' + [guid]::NewGuid().ToString('N') + '.{ext}'))")
            }
            _ => continue,
        };
        let create = if kind == "ext" {
            format!("if (-not (Test-Path ({target_expr}))) {{ [IO.File]::WriteAllBytes(({target_expr}), @()) }}; ")
        } else {
            String::new()
        };
        lines.push(format!(
            r#"try {{
  $p = {target_expr}
  if (-not (Test-Path -LiteralPath $p)) {{ throw 'missing' }}
  {create}
  $ico = [System.Drawing.Icon]::ExtractAssociatedIcon($p)
  if ($kind -eq 'dir') {{ $ico = [System.Drawing.Icon]::ExtractAssociatedIcon((Join-Path $p 'desktop.ini')) }}
  if ($null -eq $ico) {{ throw 'noicon' }}
  $bmp = $ico.ToBitmap()
  $ms = New-Object System.IO.MemoryStream
  $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
  $out['{spec}'] = [Convert]::ToBase64String($ms.ToArray())
  $bmp.Dispose(); $ms.Dispose(); $ico.Dispose()
  {cleanup}
}} catch {{}}"#,
            spec = ps_quote(spec),
            cleanup = if kind == "ext" { "try { Remove-Item -LiteralPath $p -Force } catch {}" } else { "" },
        ));
    }
    lines.push("$out | ConvertTo-Json -Compress".into());
    if out.len() < 400 && !missing.is_empty() && t0.elapsed() < max {
        let script = lines.join("\n");
        if let Some(v) = util::run_ps(&script, 20) {
            if let Some(obj) = v.as_object() {
                let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
                for (spec, val) in obj {
                    if let Some(b64) = val.as_str() {
                        let uri = format!("data:image/png;base64,{b64}");
                        c.insert(spec.clone(), Some(uri.clone()));
                        out.insert(spec.clone(), json!(uri));
                    } else {
                        c.insert(spec.clone(), None);
                    }
                }
            }
        }
    }
    Value::Object(out)
}

// ======================================================================================= end process / locations
pub fn end_process(key: &str) -> Value {
    let key = key.to_lowercase();
    let mut killed = 0i64;
    let mut denied = 0i64;
    if key.is_empty() {
        return json!({ "killed": 0, "denied": 0 });
    }
    let sys = proc_snapshot();
    let sysdir = sys_dirs();
    let own = std::process::id();
    for (pid, p) in sys.processes() {
        let name = p.name().to_string_lossy().to_lowercase();
        let exe_name = if name.ends_with(".exe") {
            name.clone()
        } else {
            format!("{name}.exe")
        };
        if exe_name != key || pid.as_u32() == own {
            continue;
        }
        let exe = p
            .exe()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if exe.is_empty() || exe.starts_with(&sysdir) {
            denied += 1;
            continue;
        }
        if p.kill() {
            killed += 1;
        } else {
            denied += 1;
        }
    }
    json!({ "killed": killed, "denied": denied })
}

pub fn open_location(path: &str) -> bool {
    if path.is_empty() || !Path::new(path).exists() {
        return false;
    }
    crate::win::reveal_in_explorer(Path::new(path))
}

// ======================================================================================= memory
pub fn memory_info() -> Value {
    use windows_sys::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    let mut pi: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
    pi.cb = std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32;
    let ok = unsafe { GetPerformanceInfo(&mut pi, pi.cb) };
    if ok == 0 {
        return json!({ "error": "GetPerformanceInfo failed" });
    }
    let pg = pi.PageSize as f64;
    let sys = sysinfo::System::new_all();
    let mut comp: Option<i64> = None;
    for (_, p) in sys.processes() {
        if p.name()
            .to_string_lossy()
            .eq_ignore_ascii_case("MemCompression")
        {
            comp = Some((p.memory() as f64 / MB).round() as i64);
            break;
        }
    }
    json!({
        "paged": (pi.KernelPaged as f64 * pg / MB).round() as i64,
        "nonpaged": (pi.KernelNonpaged as f64 * pg / MB).round() as i64,
        "commitLimit": round_to(pi.CommitLimit as f64 * pg / GB, 1),
        "commitPeak": round_to(pi.CommitPeak as f64 * pg / GB, 1),
        "handles": pi.HandleCount,
        "threads": pi.ThreadCount,
        "processes": pi.ProcessCount,
        "compressed": comp,
    })
}

// ======================================================================================= GPU
pub fn gpu_info() -> Value {
    // The original reads NVIDIA's NVML. Without that library, use the Windows display driver data for an
    // NVIDIA adapter; fields Windows does not expose (clock limit, throttle margin, power limit) stay null.
    let script = r#"
$g = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue)
$n = $g | Where-Object { $_.Name -match 'NVIDIA' } | Select-Object -First 1
if (-not $n) { 'null' } else {
  [pscustomobject]@{
    name = $n.Name
    driver = $n.DriverVersion
    vram = if ($n.AdapterRAM) { [math]::Round([double]$n.AdapterRAM / 1GB) } else { $null }
  } | ConvertTo-Json -Compress
}"#;
    let Some(v) = util::run_ps(script, 15) else {
        return Value::Null;
    };
    if !v.is_object() {
        return Value::Null;
    }
    json!({
        "name": v.get("name").cloned().unwrap_or(Value::Null),
        "driver": v.get("driver").cloned().unwrap_or(Value::Null),
        "vram": v.get("vram").cloned().unwrap_or(Value::Null),
        "powerLimit": null,
        "maxClock": null,
        "pcie": null,
        "tlimitMargin": null,
        "asleep": false,
    })
}

// ======================================================================================= disks
const BUS_NAMES: &[(i64, &str)] = &[
    (1, "SCSI"),
    (2, "ATAPI"),
    (3, "ATA"),
    (4, "1394"),
    (5, "SSA"),
    (6, "Fibre Channel"),
    (7, "USB"),
    (8, "RAID"),
    (9, "iSCSI"),
    (10, "SAS"),
    (11, "SATA"),
    (12, "SD"),
    (13, "MMC"),
    (14, "Virtual"),
    (15, "File Backed Virtual"),
    (16, "Spaces"),
    (17, "NVMe"),
    (18, "SCM"),
    (19, "UFS"),
];
const MEDIA_NAMES: &[(i64, &str)] = &[(3, "HDD"), (4, "SSD"), (5, "SCM")];
const HEALTH_NAMES: &[(i64, &str)] = &[
    (0, "Healthy"),
    (1, "Warning"),
    (2, "Unhealthy"),
    (5, "Unknown"),
];
const OP_NAMES: &[(i64, &str)] = &[
    (1, "Other"),
    (2, "OK"),
    (3, "Degraded"),
    (4, "Stressed"),
    (5, "Predictive Failure"),
    (6, "Error"),
    (7, "Non-Recoverable Error"),
    (8, "Starting"),
    (9, "Stopping"),
    (10, "Stopped"),
    (11, "In Service"),
    (12, "No Contact"),
    (13, "Lost Communication"),
    (14, "Aborted"),
    (15, "Dormant"),
    (16, "Supporting Entity in Error"),
    (17, "Completed"),
    (18, "Power Mode"),
    (19, "Relocating"),
];

fn map_name(tbl: &[(i64, &str)], v: &Value, fallback: &str) -> String {
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    let n = v
        .as_i64()
        .or_else(|| v.as_f64().map(|x| x as i64))
        .unwrap_or(0);
    tbl.iter()
        .find(|(k, _)| *k == n)
        .map(|(_, s)| s.to_string())
        .unwrap_or_else(|| fallback.to_string())
}

fn int_or_null(v: &Value, k: &str) -> Value {
    match v.get(k) {
        Some(Value::Number(n)) => json!(n.as_f64().unwrap_or(0.0).round() as i64),
        _ => Value::Null,
    }
}

fn disks_from_ps() -> Option<Value> {
    let script = r#"
$ErrorActionPreference='SilentlyContinue'
$phys = @(Get-PhysicalDisk | ForEach-Object {
  $r = $null; try { $r = $_ | Get-StorageReliabilityCounter -ErrorAction Stop } catch {}
  [pscustomobject]@{ id=$_.DeviceId; name=$_.FriendlyName; media="$($_.MediaType)"; bus="$($_.BusType)"; size=$_.Size; health="$($_.HealthStatus)"
    op="$($_.OperationalStatus)"; fw=$_.FirmwareVersion; spindle=$_.SpindleSpeed
    temp= if ($r) { $r.Temperature } else { $null }; tempMax= if ($r) { $r.TemperatureMax } else { $null }
    wear= if ($r) { $r.Wear } else { $null }; hours= if ($r) { $r.PowerOnHours } else { $null }; starts= if ($r) { $r.StartStopCycleCount } else { $null }
    readErr= if ($r) { $r.ReadErrorsTotal } else { $null }; writeErr= if ($r) { $r.WriteErrorsTotal } else { $null }; smart=[bool]$r }
})
$vols = @(Get-Partition | Where-Object { $_.Type -ne 'Reserved' } | ForEach-Object { $v = $null; try { $v = $_ | Get-Volume -ErrorAction Stop } catch {}
  [pscustomobject]@{ disk=$_.DiskNumber; letter="$($_.DriveLetter)".Trim(); type="$($_.Type)"; size=$_.Size; hidden=([bool]$_.IsHidden -or -not $_.DriveLetter)
    label= if ($v) { $v.FileSystemLabel } else { '' }; fs= if ($v) { $v.FileSystem } else { '' }; free= if ($v) { $v.SizeRemaining } else { $null } } })
[pscustomobject]@{ physical=$phys; volumes=$vols } | ConvertTo-Json -Depth 5 -Compress
"#;
    let v = util::run_ps(script, 40)?;
    let phys_in = v.get("physical").cloned().unwrap_or(Value::Null);
    let vols_in = v.get("volumes").cloned().unwrap_or(Value::Null);
    let mut phys = Vec::new();
    for p in util::to_array(phys_in) {
        if !p.is_object() {
            continue;
        }
        let smart = p.get("smart").and_then(Value::as_bool).unwrap_or(false);
        let mut temp = int_or_null(&p, "temp");
        if temp.as_i64().unwrap_or(0) <= 0 {
            temp = Value::Null;
        }
        let mut temp_max = int_or_null(&p, "tempMax");
        if temp_max.as_i64().unwrap_or(0) <= 0 {
            temp_max = Value::Null;
        }
        let mut wear = int_or_null(&p, "wear");
        let hours = int_or_null(&p, "hours");
        if wear.as_i64() == Some(0) && hours.as_i64().unwrap_or(0) == 0 {
            wear = Value::Null;
        }
        let mut o = json!({
            "id": p.get("id").cloned().unwrap_or(Value::Null),
            "name": p.get("name").and_then(Value::as_str).unwrap_or(""),
            "media": map_name(MEDIA_NAMES, &p["media"], &util::sv(&p, "media")),
            "bus": map_name(BUS_NAMES, &p["bus"], "Unknown"),
            "size": p.get("size").cloned().unwrap_or(Value::Null),
            "health": map_name(HEALTH_NAMES, &p["health"], &util::sv(&p, "health")),
            "op": map_name(OP_NAMES, &p["op"], &util::sv(&p, "op")),
            "fw": p.get("fw").cloned().unwrap_or(Value::Null),
            "spindle": p.get("spindle").cloned().unwrap_or(Value::Null),
            "temp": temp, "tempMax": temp_max, "wear": wear, "hours": hours,
            "starts": int_or_null(&p, "starts"),
            "readErr": int_or_null(&p, "readErr"), "writeErr": int_or_null(&p, "writeErr"),
            "smart": smart,
        });
        if smart {
            let all_empty = ["temp", "wear", "hours", "starts", "readErr", "writeErr"]
                .iter()
                .all(|k| {
                    o.get(*k)
                        .map(|x| x.as_i64().unwrap_or(0) == 0)
                        .unwrap_or(true)
                });
            if all_empty {
                o["smart"] = json!(false);
                o["noSmart"] = json!(true);
                o["tempMax"] = Value::Null;
            }
        }
        phys.push(o);
    }
    let mut vols = Vec::new();
    for v in util::to_array(vols_in) {
        if !v.is_object() {
            continue;
        }
        vols.push(json!({
            "disk": v.get("disk").cloned().unwrap_or(Value::Null),
            "letter": util::sv(&v, "letter"),
            "type": util::sv(&v, "type"),
            "size": v.get("size").cloned().unwrap_or(Value::Null),
            "hidden": v.get("hidden").and_then(Value::as_bool).unwrap_or(false),
            "label": util::sv(&v, "label"),
            "fs": util::sv(&v, "fs"),
            "free": v.get("free").cloned().unwrap_or(Value::Null),
        }));
    }
    Some(json!({ "physical": phys, "volumes": vols }))
}

fn trim_enabled() -> Option<bool> {
    let out = util::run_exe(
        "fsutil.exe",
        &["behavior", "query", "DisableDeleteNotify"],
        5,
    )?;
    let text = out.1;
    for line in text.lines() {
        if let Some(idx) = line.find("DisableDeleteNotify") {
            let rest = &line[idx..];
            if let Some(eq) = rest.find('=') {
                let d = rest[eq + 1..].trim().chars().next();
                return d.map(|c| c == '0');
            }
        }
    }
    let first = text.split_whitespace().find(|t| *t == "0" || *t == "1")?;
    Some(first == "0")
}

pub fn disks() -> Value {
    let data = disks_from_ps();
    let (physical, volumes) = match data {
        Some(d) => (d["physical"].clone(), d["volumes"].clone()),
        None => (json!([]), json!([])),
    };
    json!({
        "physical": physical, "volumes": volumes, "admin": admin(), "trim": trim_enabled(),
    })
}

// ======================================================================================= network
fn dns_from_dhcp_guid(guid: &str) -> bool {
    if guid.is_empty() {
        return false;
    }
    let path = format!(r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\{guid}");
    matches!(util::reg_get_str(util::RegHive::Hklm, &path, "NameServer"), Some(v) if v.is_empty())
}

fn adapters_ps() -> Vec<Value> {
    let script = r#"
$ErrorActionPreference='SilentlyContinue'
$out = @(Get-NetIPConfiguration | Where-Object { $_.NetAdapter.Status -eq 'Up' } | ForEach-Object {
  $ip = @($_.IPv4Address | ForEach-Object { $_.IPAddress })
  $gw = @($_.IPv4DefaultGateway | ForEach-Object { $_.NextHop })
  $dns = @($_.DNSServer | Where-Object { $_.AddressFamily -eq 2 } | ForEach-Object { $_.ServerAddresses })
  $mac = $_.NetAdapter.MacAddress
  $speed = 0
  try { $speed = [double]$_.NetAdapter.LinkSpeed } catch {}
  $media = "$($_.NetAdapter.MediaType)"
  $guid = ""
  try { $guid = $_.NetAdapter.InterfaceGuid.ToString() } catch {}
  [pscustomobject]@{ alias=$_.InterfaceAlias; index=$_.InterfaceIndex; desc=$_.InterfaceDescription; ipv4=$ip; gw=$gw; dns=$dns
    dhcpDns=([string]::IsNullOrEmpty((Get-ItemProperty -ErrorAction SilentlyContinue ("HKLM:\SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\" + $guid)).NameServer))
    mac=$mac; speed=$speed; media=$media }
})
$out | ConvertTo-Json -Depth 5 -Compress
"#;
    let Some(v) = util::run_ps(script, 25) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for a in util::to_array(v) {
        if !a.is_object() {
            continue;
        }
        let desc = util::sv(&a, "desc");
        let alias = util::sv(&a, "alias");
        let low = format!("{desc} {alias}").to_lowercase();
        let virt = [
            "hyper-v",
            "virtualbox",
            "vmware",
            "wsl",
            "tap-",
            "wintun",
            "loopback",
            "virtual",
            "vpn",
            "zerotier",
            "tailscale",
        ]
        .iter()
        .any(|k| low.contains(k));
        let speed_bps = a.get("speed").and_then(Value::as_f64).unwrap_or(0.0);
        let speed = link_speed(speed_bps);
        let mac = format_mac(&util::sv(&a, "mac"));
        let gw: Vec<Value> = util::arr(&a, "gw")
            .into_iter()
            .filter(|g| !g.is_null() && g.as_str() != Some(""))
            .collect();
        out.push(json!({
            "alias": alias, "index": a.get("index").cloned().unwrap_or(Value::Null), "desc": desc,
            "ipv4": util::arr(&a, "ipv4"), "gw": gw, "dns": util::arr(&a, "dns"),
            "dhcpDns": a.get("dhcpDns").and_then(Value::as_bool).unwrap_or(false),
            "mac": mac, "speed": speed, "media": if util::sv(&a, "media").to_lowercase().contains("802.11") { "Native 802.11" } else { "802.3" },
            "virtual": virt,
        }));
    }
    out.sort_by_key(|a| {
        let virt = a["virtual"].as_bool().unwrap_or(false);
        let no_gw = a["gw"].as_array().map(|g| g.is_empty()).unwrap_or(true);
        (virt, no_gw)
    });
    out
}

fn format_mac(raw: &str) -> String {
    let s: String = raw
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if s.len() == 12 {
        (0..12)
            .step_by(2)
            .map(|i| &s[i..i + 2])
            .collect::<Vec<_>>()
            .join("-")
    } else {
        raw.to_string()
    }
}

fn link_speed(bps: f64) -> String {
    if bps <= 0.0 {
        return "–".into();
    }
    if bps >= 1e9 {
        let v = bps / 1e9;
        if (v - v.round()).abs() < 0.05 {
            format!("{} Gbps", v.round() as i64)
        } else {
            format!("{v:.1} Gbps")
        }
    } else if bps >= 1e6 {
        format!("{} Mbps", (bps / 1e6).round() as i64)
    } else {
        format!("{} Kbps", (bps / 1e3).max(1.0).round() as i64)
    }
}

fn wifi() -> Value {
    let Some((_, out, _)) = util::run_exe("netsh.exe", &["wlan", "show", "interfaces"], 6) else {
        return Value::Null;
    };
    let mut connected = false;
    let mut map: HashMap<&'static str, String> = HashMap::new();
    for line in out.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim().to_lowercase();
        let val = v.trim().to_string();
        if val.is_empty() {
            continue;
        }
        if key == "state" {
            connected = val.to_lowercase().contains("connected")
                && !val.to_lowercase().contains("disconnected");
        } else if key == "ssid" {
            map.insert("ssid", val);
        } else if key == "signal" {
            map.entry("signal").or_insert(val);
        } else if key == "radio type" {
            map.insert("radio", val);
        } else if key == "channel" {
            map.insert("channel", val);
        } else if key == "receive rate (mbps)" {
            map.insert("rx", val);
        } else if key == "transmit rate (mbps)" {
            map.insert("tx", val);
        } else if key == "authentication" {
            map.insert("auth", val);
        }
    }
    if !connected {
        return json!({ "connected": false, "needsLocation": false });
    }
    let sig = map
        .get("signal")
        .and_then(|s| s.trim_end_matches('%').trim().parse::<i64>().ok());
    let channel = map.get("channel").cloned();
    let band = match (&channel, map.get("radio").map(|s| s.to_lowercase())) {
        (Some(ch), _) if ch.parse::<i64>().map(|c| c <= 14).unwrap_or(false) => {
            Some("2.4 GHz".to_string())
        }
        (Some(_), _) => Some("5 GHz".to_string()),
        _ => None,
    };
    json!({
        "connected": true,
        "ssid": map.get("ssid").cloned().unwrap_or_default(),
        "signal": sig,
        "band": band,
        "channel": channel,
        "radio": map.get("radio").cloned(),
        "rx": map.get("rx").cloned(),
        "tx": map.get("tx").cloned(),
        "auth": map.get("auth").cloned(),
    })
}

fn established_conns() -> HashMap<u32, i64> {
    let mut out = HashMap::new();
    let script = "Get-NetTCPConnection -State Established -ErrorAction SilentlyContinue | Group-Object OwningProcess | ForEach-Object { [pscustomobject]@{ pid=[int]$_.Name; n=$_.Count } } | ConvertTo-Json -Compress";
    if let Some(v) = util::run_ps(script, 10) {
        for row in util::to_array(v) {
            if let Some(pid) = row.get("pid").and_then(Value::as_u64) {
                out.insert(
                    pid as u32,
                    row.get("n").and_then(Value::as_i64).unwrap_or(1),
                );
            }
        }
    }
    out
}

pub fn network() -> Value {
    let adapters = adapters_ps();
    let wifi = wifi();
    let conns = established_conns();
    let sys = sysinfo::System::new_all();
    let mut byname: std::collections::HashMap<String, Value> = HashMap::new();
    for (pid, n) in conns {
        let Some(p) = sys.process(sysinfo::Pid::from_u32(pid)) else {
            continue;
        };
        let exe = p.name().to_string_lossy().to_string();
        let key = exe.to_lowercase();
        let e = byname.entry(key.clone()).or_insert_with(
            || json!({ "n": display_of(&exe), "exe": exe, "conns": 0, "icon": null }),
        );
        e["conns"] = json!(e["conns"].as_i64().unwrap_or(0) + n);
    }
    let mut apps: Vec<Value> = byname.into_values().collect();
    apps.sort_by(|a, b| {
        b["conns"]
            .as_i64()
            .unwrap_or(0)
            .cmp(&a["conns"].as_i64().unwrap_or(0))
    });
    apps.truncate(8);
    json!({ "adapters": adapters, "wifi": wifi, "apps": apps, "admin": admin() })
}

pub fn public_ip() -> Value {
    let script = "try { (Invoke-WebRequest -UseBasicParsing -Uri 'https://api.ipify.org' -TimeoutSec 5).Content.Trim() } catch { '' }";
    match util::run_ps_text(script, 8) {
        Some(s) => {
            let t = s.trim().trim_matches('"').to_string();
            if t.is_empty() || t.contains(char::is_whitespace) {
                Value::Null
            } else {
                json!(t)
            }
        }
        None => Value::Null,
    }
}

// ======================================================================================= DNS
fn dns_query_ms(server: &str, name: &str) -> Option<f64> {
    let mut q: Vec<u8> = vec![
        0x1a, 0x2b, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let target = format!("{server}:53");
    let mut buf = [0u8; 512];
    let t0 = Instant::now();
    sock.send_to(&q, &target).ok()?;
    match sock.recv_from(&mut buf) {
        Ok((n, _)) if n >= 12 => Some(round_to(t0.elapsed().as_secs_f64() * 1000.0, 1)),
        _ => None,
    }
}

pub fn dns_test(router: Option<&str>) -> Value {
    let mut out = Map::new();
    let probe = |ip: &str| -> Value {
        let vals: Vec<f64> = (0..3)
            .filter_map(|_| dns_query_ms(ip, "www.microsoft.com"))
            .collect();
        vals.into_iter()
            .fold(None::<f64>, |a, b| Some(a.map(|x| x.min(b)).unwrap_or(b)))
            .map(|x| json!(x))
            .unwrap_or(Value::Null)
    };
    if let Some(r) = router.filter(|r| !r.is_empty()) {
        out.insert("router".into(), probe(r));
    }
    out.insert("cloudflare".into(), probe("1.1.1.1"));
    out.insert("google".into(), probe("8.8.8.8"));
    Value::Object(out)
}

fn dns_dir() -> std::path::PathBuf {
    util::data_path(&["monitor", "dns"])
}

fn current_dns(alias: &str) -> Option<(bool, Vec<String>)> {
    let alias_q = util::psq(alias);
    let script = format!(
        r#"$ErrorActionPreference='SilentlyContinue'
$a = Get-NetAdapter -InterfaceAlias '{alias_q}' -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $a) {{ 'null' }} else {{
  $s = @(Get-DnsClientServerAddress -InterfaceAlias '{alias_q}' -AddressFamily IPv4 -ErrorAction SilentlyContinue | Select-Object -ExpandProperty ServerAddresses)
  $ns = [string](Get-ItemProperty -ErrorAction SilentlyContinue ('HKLM:\SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\' + $a.InterfaceGuid)).NameServer
  [pscustomobject]@{{ servers=$s; dhcp=[string]::IsNullOrEmpty($ns) }} | ConvertTo-Json -Compress
}}"#
    );
    let v = util::run_ps(&script, 20)?;
    if !v.is_object() {
        return None;
    }
    let dhcp = v.get("dhcp").and_then(Value::as_bool).unwrap_or(false);
    let servers: Vec<String> = util::arr(&v, "servers")
        .into_iter()
        .filter_map(|x| x.as_str().map(String::from))
        .filter(|s| !s.is_empty())
        .collect();
    Some((dhcp, servers))
}

fn run_netsh(cmds: &[Vec<String>]) -> Option<String> {
    for c in cmds {
        let args: Vec<&str> = c.iter().skip(1).map(String::as_str).collect();
        match util::run_exe(&c[0], &args, 15) {
            None => return Some(tr::t("Windows took too long to answer. Try again.")),
            Some((ok, out, err)) => {
                if !ok {
                    let msg = format!("{out}{err}").trim().to_string();
                    return Some(if msg.is_empty() {
                        tr::t("netsh failed.")
                    } else {
                        msg
                    });
                }
            }
        }
    }
    let _ = util::run_exe("ipconfig.exe", &["/flushdns"], 10);
    None
}

fn dns_cmds(alias: &str, dhcp: bool, servers: &[String]) -> Vec<Vec<String>> {
    let mut cmds: Vec<Vec<String>> = Vec::new();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    if dhcp || servers.is_empty() {
        cmds.push(s(&[
            "netsh",
            "interface",
            "ipv4",
            "set",
            "dnsservers",
            &format!("name={alias}"),
            "source=dhcp",
        ]));
        return cmds;
    }
    cmds.push(s(&[
        "netsh",
        "interface",
        "ipv4",
        "set",
        "dnsservers",
        &format!("name={alias}"),
        "source=static",
        &format!("address={}", servers[0]),
        "validate=no",
    ]));
    for (i, srv) in servers.iter().enumerate().skip(1) {
        cmds.push(s(&[
            "netsh",
            "interface",
            "ipv4",
            "add",
            "dnsservers",
            &format!("name={alias}"),
            &format!("address={srv}"),
            &format!("index={}", i + 1),
            "validate=no",
        ]));
    }
    cmds
}

pub fn set_dns(alias: &str, mode: &str) -> Value {
    if !admin() {
        return json!({ "needAdmin": true });
    }
    if !matches!(mode, "auto" | "cloudflare" | "google") {
        return json!({ "ok": false, "error": tr::t("Unknown DNS mode.") });
    }
    let Some((dhcp, servers)) = current_dns(alias) else {
        return json!({ "ok": false, "error": tr::t("Not changed: the current DNS couldn't be read to save it first.") });
    };
    if mode == "auto" && dhcp {
        return json!({ "ok": true, "backup": null });
    }
    let bid = util::new_bid();
    let backup = json!({ "t": util::now_s(), "alias": alias, "dhcp": dhcp, "servers": servers });
    if !util::write_json(&dns_dir().join(format!("{bid}.json")), &backup) {
        return json!({ "ok": false, "error": tr::tf("Not changed: the previous DNS couldn't be saved ({error}).", &[("error", "write failed".into())]) });
    }
    let cmds = if mode == "auto" {
        dns_cmds(alias, true, &[])
    } else {
        let pair: [&str; 2] = if mode == "cloudflare" {
            ["1.1.1.1", "1.0.0.1"]
        } else {
            ["8.8.8.8", "8.8.4.4"]
        };
        dns_cmds(alias, false, &[pair[0].to_string(), pair[1].to_string()])
    };
    match run_netsh(&cmds) {
        None => json!({ "ok": true, "backup": bid }),
        Some(err) => json!({ "ok": false, "error": err, "backup": bid }),
    }
}

pub fn dns_undo(bid: &str) -> Value {
    if !admin() {
        return json!({ "needAdmin": true });
    }
    let base: String = bid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if base.is_empty() {
        return json!({ "ok": false, "error": tr::t("Unknown DNS mode.") });
    }
    let Some(d) = util::read_json(&dns_dir().join(format!("{base}.json"))) else {
        return json!({ "ok": false, "error": tr::t("Not changed: the current DNS couldn't be read to save it first.") });
    };
    let alias = util::sv(&d, "alias");
    let dhcp = d.get("dhcp").and_then(Value::as_bool).unwrap_or(false);
    let servers: Vec<String> = util::arr(&d, "servers")
        .into_iter()
        .filter_map(|x| x.as_str().map(String::from))
        .collect();
    match run_netsh(&dns_cmds(&alias, dhcp, &servers)) {
        None => json!({ "ok": true }),
        Some(err) => json!({ "ok": false, "error": err }),
    }
}

// ======================================================================================= battery
static BAT_CACHE: OnceLock<Mutex<Option<(Instant, Value)>>> = OnceLock::new();

fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let s = xml.find(&open)? + open.len();
    let e = xml[s..].find(&close)? + s;
    let v = xml[s..e].trim();
    if v.is_empty() {
        None
    } else {
        Some(v.to_string())
    }
}

fn xml_attr(tag: &str, attr: &str) -> Option<String> {
    let pat = format!("{attr}=\"");
    let i = tag.find(&pat)? + pat.len();
    let e = tag[i..].find('"')? + i;
    Some(tag[i..e].to_string())
}

pub fn battery_report() -> Value {
    let cache = BAT_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((t, v)) = g.as_ref() {
            if t.elapsed() < Duration::from_secs(120) {
                return v.clone();
            }
        }
    }
    if !crate::win::power_status().has_battery {
        return Value::Null;
    }
    let path = std::env::temp_dir().join(format!("wt_battery_{}.xml", std::process::id()));
    let out_arg = path.to_string_lossy().to_string();
    let _ = util::run_exe(
        "powercfg.exe",
        &["/batteryreport", "/xml", "/output", &out_arg],
        30,
    );
    let xml = match std::fs::read(&path) {
        Ok(bytes) => {
            let _ = std::fs::remove_file(&path);
            let s = String::from_utf8_lossy(&bytes).to_string();
            // The report is UTF-8 (sometimes with a BOM).
            s.trim_start_matches('\u{feff}').to_string()
        }
        Err(_) => return Value::Null,
    };
    let (start, end) = match xml.find("<Battery>") {
        Some(s) => (
            s,
            xml[s..]
                .find("</Battery>")
                .map(|e| s + e)
                .unwrap_or(xml.len()),
        ),
        None => (0, 0),
    };
    let bat = if end > start { &xml[start..end] } else { "" };
    let num = |tag: &str| -> Value {
        xml_tag(bat, tag)
            .and_then(|s| s.parse::<i64>().ok())
            .map(|n| json!(n))
            .unwrap_or(Value::Null)
    };
    let usage = parse_usage(&xml);
    let data = json!({
        "name": xml_tag(bat, "Id"),
        "maker": xml_tag(bat, "Manufacturer"),
        "chemistry": xml_tag(bat, "Chemistry"),
        "design": num("DesignCapacity"),
        "full": num("FullChargeCapacity"),
        "cycles": num("CycleCount"),
        "usage": usage,
    });
    if let Ok(mut g) = cache.lock() {
        *g = Some((Instant::now(), data.clone()));
    }
    data
}

fn parse_usage(xml: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let cut = util::now_s() - 24.0 * 3600.0;
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find("<UsageEntry") {
        let s = pos + rel;
        let e = xml[s..].find('>').map(|x| s + x).unwrap_or(xml.len());
        let tag = &xml[s..e];
        pos = e + 1;
        let ts = xml_attr(tag, "LocalTimestamp")
            .or_else(|| xml_attr(tag, "Timestamp"))
            .unwrap_or_default();
        let Ok(naive) =
            chrono::NaiveDateTime::parse_from_str(ts.get(..19).unwrap_or(&ts), "%Y-%m-%dT%H:%M:%S")
        else {
            continue;
        };
        use chrono::TimeZone;
        let Some(local) = chrono::Local.from_local_datetime(&naive).earliest() else {
            continue;
        };
        let t = local.timestamp() as f64;
        if t < cut {
            continue;
        }
        let cap = xml_attr(tag, "ChargeCapacity").and_then(|x| x.parse::<f64>().ok());
        let full = xml_attr(tag, "FullChargeCapacity").and_then(|x| x.parse::<f64>().ok());
        let (Some(cap), Some(full)) = (cap, full) else {
            continue;
        };
        if full <= 0.0 {
            continue;
        }
        out.push(json!({
            "t": t as i64,
            "pct": round_to(cap / full * 100.0, 1),
            "ac": xml_attr(tag, "Ac").as_deref() == Some("1"),
            "state": xml_attr(tag, "EntryType").unwrap_or_default(),
        }));
    }
    out
}

// ======================================================================================= health
const CM_CODES: &[(i64, &str)] = &[
    (1, "Not configured correctly"),
    (3, "The driver is damaged or the system is low on memory"),
    (10, "Could not start"),
    (12, "Not enough free resources"),
    (14, "Needs a restart"),
    (18, "The driver needs to be reinstalled"),
    (19, "Registry configuration is damaged"),
    (22, "Disabled"),
    (24, "Not present or not working properly"),
    (28, "No driver installed"),
    (31, "Windows could not load the driver"),
    (43, "Windows stopped it because it reported a problem"),
    (45, "Disconnected"),
    (52, "The driver signature is not valid"),
];

const EVENT_HELP: &[(&str, i64, &str)] = &[
    ("Microsoft-Windows-Kernel-Power", 41, "The PC turned off without shutting down properly: a power cut, a drained battery or a held power button."),
    ("EventLog", 6008, "Unexpected shutdown recorded at the next startup."),
    ("Microsoft-Windows-WER-SystemErrorReporting", 1001, "There was a blue screen. The code tells what caused it."),
    ("Display", 4101, "The display driver stopped responding and recovered. If it keeps happening, update it."),
    ("Microsoft-Windows-WHEA-Logger", 17, "Corrected hardware error (PCI Express). Only a concern if it shows up often."),
    ("Microsoft-Windows-WHEA-Logger", 19, "Corrected hardware error in the processor."),
    ("Microsoft-Windows-WHEA-Logger", 47, "Corrected memory error."),
    ("disk", 7, "The disk has a bad block. It is worth checking its health."),
    ("disk", 153, "A disk operation had to be retried."),
    ("Ntfs", 55, "The file system structure is damaged: running chkdsk is recommended."),
    ("Service Control Manager", 7000, "A service could not start."),
    ("Service Control Manager", 7001, "A service did not start because it depends on another one that failed."),
    ("Service Control Manager", 7023, "A service stopped with an error."),
    ("Service Control Manager", 7031, "A service closed unexpectedly and Windows restarted it."),
    ("Service Control Manager", 7034, "A service closed unexpectedly."),
    ("Microsoft-Windows-DistributedCOM", 10016, "Internal Windows permissions notice. It is common and does not affect use."),
    ("Microsoft-Windows-DistributedCOM", 10010, "A Windows component was slow to respond. Usually harmless."),
    ("volmgr", 161, "The memory dump could not be created when the system failed."),
    ("Microsoft-Windows-Kernel-Boot", 29, "Windows could not start on the first attempt."),
    ("Microsoft-Windows-WindowsUpdateClient", 20, "A Windows update could not be installed."),
    ("Microsoft-Windows-Time-Service", 129, "The clock could not be synced with the internet."),
    ("Netwtw10", 5002, "Wi-Fi dropped for a moment."),
    ("rtwlane", 5002, "Wi-Fi dropped for a moment."),
];

fn boot_iso() -> String {
    use chrono::{Local, TimeZone};
    let up = sysinfo::System::boot_time();
    Local
        .timestamp_opt(up as i64, 0)
        .single()
        .map(|d| d.to_rfc3339())
        .unwrap_or_default()
}

pub fn health() -> Value {
    let script = r#"
$ErrorActionPreference='SilentlyContinue'
$err = @(Get-CimInstance Win32_PnPEntity -Filter 'ConfigManagerErrorCode<>0' | ForEach-Object { [pscustomobject]@{ name=$_.Name; code=$_.ConfigManagerErrorCode; cls=$_.PNPClass; id=$_.PNPDeviceID } })
$cls = @(Get-PnpDevice -PresentOnly | Group-Object Class | ForEach-Object { [pscustomobject]@{ cls=$_.Name; n=$_.Count; bad=@($_.Group | Where-Object { $_.Status -ne 'OK' }).Count } })
$ev = @(Get-WinEvent -FilterHashtable @{LogName='System'; Level=1,2; StartTime=(Get-Date).AddDays(-7)} -MaxEvents 60 | ForEach-Object {
  [pscustomobject]@{ src=$_.ProviderName; id=$_.Id; level=$_.Level; t=$_.TimeCreated.ToString('o'); msg=(($_.Message -split "`n")[0]).Trim() } })
$fast = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Power').HiberbootEnabled
[pscustomobject]@{ errors=$err; classes=$cls; events=$ev; fastStartup=($fast -eq 1) } | ConvertTo-Json -Depth 5 -Compress
"#;
    let data = util::run_ps(script, 60).unwrap_or_else(|| json!({}));
    let mut errors = Vec::new();
    for e in util::to_array(data.get("errors").cloned().unwrap_or(Value::Null)) {
        if !e.is_object() {
            continue;
        }
        let code = e.get("code").and_then(Value::as_i64).unwrap_or(0);
        let why = CM_CODES
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, s)| tr::t(s))
            .unwrap_or_else(|| tr::tf("Error code {code}", &[("code", code.to_string())]));
        errors.push(json!({
            "name": e.get("name").cloned().unwrap_or(Value::Null), "code": code,
            "cls": e.get("cls").cloned().unwrap_or(Value::Null), "id": e.get("id").cloned().unwrap_or(Value::Null),
            "why": why,
        }));
    }
    let classes: Vec<Value> = util::to_array(data.get("classes").cloned().unwrap_or(Value::Null))
        .into_iter()
        .filter(|c| c.is_object())
        .collect();
    let mut grouped: Vec<Value> = Vec::new();
    for e in util::to_array(data.get("events").cloned().unwrap_or(Value::Null)) {
        if !e.is_object() {
            continue;
        }
        let src = util::sv(&e, "src");
        let id = e.get("id").and_then(Value::as_i64).unwrap_or(0);
        if let Some(g) = grouped
            .iter_mut()
            .find(|g| g["src"].as_str() == Some(src.as_str()) && g["id"].as_i64() == Some(id))
        {
            g["count"] = json!(g["count"].as_i64().unwrap_or(1) + 1);
            continue;
        }
        let help = EVENT_HELP
            .iter()
            .find(|(s, i, _)| *s == src && *i == id)
            .map(|(_, _, h)| tr::t(h));
        grouped.push(json!({
            "src": src, "id": id, "level": e.get("level").cloned().unwrap_or(Value::Null),
            "t": e.get("t").cloned().unwrap_or(Value::Null), "msg": util::sv(&e, "msg"),
            "count": 1, "help": help,
        }));
    }
    grouped.truncate(12);
    json!({
        "errors": errors, "classes": classes, "events": grouped,
        "boot": boot_iso(),
        "fastStartup": data.get("fastStartup").and_then(Value::as_bool),
        "admin": admin(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_info_reports_real_numbers() {
        let m = memory_info();
        assert!(m["commitLimit"].as_f64().unwrap_or(0.0) > 0.0);
        assert!(m["processes"].as_u64().unwrap_or(0) > 0);
    }

    #[test]
    fn processes_groups_and_totals_are_real() {
        let r = processes(&[]);
        assert!(r["total"].as_u64().unwrap_or(0) > 0);
        assert!(!r["list"].as_array().unwrap().is_empty());
        let first = &r["list"][0];
        assert!(first.get("key").is_some());
        assert!(first
            .get("pids")
            .and_then(Value::as_array)
            .map(|a| !a.is_empty())
            .unwrap_or(false));
    }

    #[test]
    fn link_speed_formatting() {
        assert_eq!(link_speed(1e9), "1 Gbps");
        assert_eq!(link_speed(100e6), "100 Mbps");
        assert_eq!(link_speed(0.0), "–");
    }

    #[test]
    fn mac_formatting() {
        assert_eq!(format_mac("EC3A567C5378"), "EC-3A-56-7C-53-78");
    }

    #[test]
    fn open_location_missing_path_is_false() {
        assert!(!open_location(r"C:\definitely\does\not\exist_wt"));
    }

    #[test]
    fn dns_query_to_localhost_returns_none_quickly() {
        // Nothing listens on 127.0.0.1:53 normally; must not hang beyond the 2 s timeout.
        let t = Instant::now();
        let _ = dns_query_ms("127.0.0.1", "example.com");
        assert!(t.elapsed() < Duration::from_secs(4));
    }
}
