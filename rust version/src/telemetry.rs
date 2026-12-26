//! Real telemetry sampler. One background thread samples CPU, memory, disks, network, battery,
//! uptime and latency, then pushes the sample into the page (`SH.tele.push`).
//!
//! Values Windows does not expose through the APIs used here (GPU load/temperature, fan RPM,
//! Wi-Fi signal, battery wear) are sent as `null`, exactly as the original UI contract specifies
//! ("what Windows does not provide arrives as null: the UI shows -").

use crate::win::power_status;
use crate::UserEvent;
use serde_json::{json, Value};
use std::net::TcpStream;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use sysinfo::{Disks, Networks, ProcessesToUpdate, System};
use tao::event_loop::EventLoopProxy;

#[derive(Debug)]
pub struct TelemetryConfig {
    rate_ms: AtomicU64,
    lite: AtomicBool,
    ping_on: AtomicBool,
}

impl TelemetryConfig {
    pub fn new(rate_ms: u64) -> Self {
        TelemetryConfig {
            rate_ms: AtomicU64::new(rate_ms.clamp(250, 60_000)),
            lite: AtomicBool::new(false),
            ping_on: AtomicBool::new(true),
        }
    }

    pub fn set_rate(&self, ms: u64) {
        self.rate_ms.store(ms.clamp(250, 60_000), Ordering::Relaxed);
    }

    pub fn rate_ms(&self) -> u64 {
        self.rate_ms.load(Ordering::Relaxed)
    }

    pub fn set_lite(&self, lite: bool) {
        self.lite.store(lite, Ordering::Relaxed);
    }

    pub fn lite(&self) -> bool {
        self.lite.load(Ordering::Relaxed)
    }

    pub fn set_ping_on(&self, on: bool) {
        self.ping_on.store(on, Ordering::Relaxed);
    }

    pub fn ping_on(&self) -> bool {
        self.ping_on.load(Ordering::Relaxed)
    }
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn r1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn tcp_latency() -> Option<f64> {
    let start = Instant::now();
    let addr = "1.1.1.1:443".parse().ok()?;
    match TcpStream::connect_timeout(&addr, Duration::from_millis(450)) {
        Ok(_) => Some(r2(start.elapsed().as_secs_f64() * 1000.0)),
        Err(_) => None,
    }
}

fn is_virtual_nic(name: &str) -> bool {
    let n = name.to_lowercase();
    [
        "loopback",
        "vethernet",
        "hyper-v",
        "wsl",
        "virtualbox",
        "vmware",
        "tap-windows",
        "tun",
        "zerotier",
        "tailscale",
        "wireguard",
        "bluetooth",
    ]
    .iter()
    .any(|k| n.contains(k))
}

fn read_nvidia_smi() -> Option<Value> {
    let output = Command::new("nvidia-smi.exe")
        .args([
            "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,clocks.gr",
            "--format=csv,noheader,nounits",
        ])
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let cards = text
        .lines()
        .filter_map(|line| {
            let cols = line.split(',').map(str::trim).collect::<Vec<_>>();
            if cols.len() < 7 || cols[0].is_empty() {
                return None;
            }
            let number = |i: usize| -> Option<f64> {
                let v = cols.get(i)?.parse::<f64>().ok()?;
                v.is_finite().then_some(v)
            };
            let memory_used = number(2);
            let memory_total = number(3);
            Some(json!({
                "name": cols[0],
                "gpu": number(1),
                "vram": memory_used.map(|x| r2(x / 1024.0)),
                "vramTotal": memory_total.map(|x| r2(x / 1024.0)),
                "temp": number(4),
                "power": number(5),
                "clock": number(6).map(|x| r2(x / 1000.0)),
                "state": "available"
            }))
        })
        .collect::<Vec<_>>();
    (!cards.is_empty()).then(|| Value::Array(cards))
}

#[cfg(windows)]
fn read_windows_gpu_utilization() -> Option<f64> {
    use windows_sys::Win32::System::Performance::{
        PdhAddCounterW, PdhCloseQuery, PdhCollectQueryData, PdhExpandWildCardPathW,
        PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE,
        PDH_MORE_DATA,
    };
    const PDH_OK: u32 = 0;
    let path = crate::win::wide(r"\GPU Engine(*)\Utilization Percentage");
    let mut chars = 0u32;
    let first = unsafe {
        PdhExpandWildCardPathW(
            std::ptr::null(),
            path.as_ptr(),
            std::ptr::null_mut(),
            &mut chars,
            0,
        )
    };
    if first != PDH_MORE_DATA || chars < 2 {
        return None;
    }
    let mut expanded = vec![0u16; chars as usize];
    if unsafe {
        PdhExpandWildCardPathW(
            std::ptr::null(),
            path.as_ptr(),
            expanded.as_mut_ptr(),
            &mut chars,
            0,
        )
    } != PDH_OK
    {
        return None;
    }
    let mut query = 0isize;
    if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != PDH_OK {
        return None;
    }
    let mut counters = Vec::new();
    for counter_path in expanded
        .split(|c| *c == 0)
        .filter(|segment| !segment.is_empty())
    {
        let mut terminated = counter_path.to_vec();
        terminated.push(0);
        let mut counter = 0isize;
        if unsafe { PdhAddCounterW(query, terminated.as_ptr(), 0, &mut counter) } == PDH_OK {
            counters.push(counter);
        }
    }
    let result = if counters.is_empty() || unsafe { PdhCollectQueryData(query) } != PDH_OK {
        None
    } else {
        std::thread::sleep(Duration::from_millis(250));
        if unsafe { PdhCollectQueryData(query) } != PDH_OK {
            None
        } else {
            counters
                .into_iter()
                .filter_map(|counter| {
                    let mut kind = 0u32;
                    let mut value: PDH_FMT_COUNTERVALUE = unsafe { std::mem::zeroed() };
                    let status = unsafe {
                        PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, &mut kind, &mut value)
                    };
                    if status != PDH_OK || value.CStatus != PDH_OK {
                        return None;
                    }
                    let number = unsafe { value.Anonymous.doubleValue };
                    number.is_finite().then_some(number)
                })
                .reduce(f64::max)
                .map(|x| x.clamp(0.0, 100.0))
        }
    };
    unsafe { PdhCloseQuery(query) };
    result
}

#[cfg(not(windows))]
fn read_windows_gpu_utilization() -> Option<f64> {
    None
}

fn read_generic_gpu() -> Option<Value> {
    let usage = read_windows_gpu_utilization()?;
    Some(json!([{
        "name": "Windows GPU",
        "gpu": r1(usage),
        "vram": null,
        "vramTotal": null,
        "temp": null,
        "power": null,
        "clock": null,
        "state": "usage-only"
    }]))
}

#[cfg(windows)]
fn system_cpu_times() -> Option<(u64, u64, u64)> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    fn ticks(t: FILETIME) -> u64 {
        ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
    }
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    (ok != 0).then(|| (ticks(idle), ticks(kernel), ticks(user)))
}

#[cfg(not(windows))]
fn system_cpu_times() -> Option<(u64, u64, u64)> {
    None
}

fn cpu_percent_from_times(
    previous: &mut Option<(u64, u64, u64)>,
    current: Option<(u64, u64, u64)>,
) -> Option<f64> {
    let now = current?;
    let old = previous.replace(now)?;
    let idle = now.0.checked_sub(old.0)?;
    let kernel = now.1.checked_sub(old.1)?;
    let user = now.2.checked_sub(old.2)?;
    let total = kernel.saturating_add(user);
    if total == 0 {
        return None;
    }
    Some((total.saturating_sub(idle) as f64 * 100.0 / total as f64).clamp(0.0, 100.0))
}

fn refresh_counters(sys: &mut System, disks: &mut Disks, nets: &mut Networks) {
    sys.refresh_cpu_usage();
    sys.refresh_cpu_frequency();
    sys.refresh_memory();
    disks.refresh(true);
    nets.refresh(true);
}

/// Start the sampler thread. It begins sampling after a short warm-up so the first real sample
/// already has a CPU delta instead of sysinfo's initial zero.
pub fn spawn_sampler(proxy: EventLoopProxy<UserEvent>, cfg: Arc<TelemetryConfig>) {
    let ping_on = cfg.ping_on();
    let (ping_tx, ping_rx) = mpsc::channel::<Option<f64>>();
    if ping_on {
        std::thread::Builder::new()
            .name("ping".to_string())
            .spawn(move || loop {
                let _ = ping_tx.send(tcp_latency());
                std::thread::sleep(Duration::from_secs(5));
            })
            .ok();
    }

    let (gpu_tx, gpu_rx) = mpsc::channel::<Option<Value>>();
    let _ = std::thread::Builder::new()
        .name("gpu-telemetry".to_string())
        .spawn(move || loop {
            let result = read_nvidia_smi().or_else(read_generic_gpu);
            let missing = result.is_none();
            if gpu_tx.send(result).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_secs(if missing { 10 } else { 1 }));
        });

    let _ = std::thread::Builder::new()
        .name("telemetry".to_string())
        .spawn(move || {
            let mut sys = System::new_all();
            let mut disks = Disks::new_with_refreshed_list();
            let mut nets = Networks::new_with_refreshed_list();
            refresh_counters(&mut sys, &mut disks, &mut nets);
            std::thread::sleep(Duration::from_millis(250));
            refresh_counters(&mut sys, &mut disks, &mut nets);

            let mut last_net: Option<(u64, u64, Instant)> = None;
            let mut last_disk_sample: Option<Instant> = None;
            let mut last_ping: Option<f64> = None;
            let mut last_gpu: Option<Value> = None;
            let mut last_system_cpu = system_cpu_times();
            let mut tick: u64 = 0;

            loop {
                let started = Instant::now();
                tick = tick.wrapping_add(1);
                // Process counts are comparatively expensive; refresh them every fourth sample.
                if tick == 1 || tick % 4 == 0 {
                    sys.refresh_processes(ProcessesToUpdate::All, true);
                }
                refresh_counters(&mut sys, &mut disks, &mut nets);

                let cpus = sys.cpus();
                let cpu = cpu_percent_from_times(&mut last_system_cpu, system_cpu_times())
                    .unwrap_or_else(|| sys.global_cpu_usage() as f64);
                let threads: Vec<f64> = cpus
                    .iter()
                    .map(|c| r3(c.cpu_usage() as f64 / 100.0))
                    .collect();
                let freq = if cpus.is_empty() {
                    0.0
                } else {
                    cpus.iter().map(|c| c.frequency() as f64).sum::<f64>()
                        / cpus.len() as f64
                        / 1000.0
                };
                let cpu_freq = if freq > 0.05 { Some(r2(freq)) } else { None };

                let total_mem = sys.total_memory() as f64;
                let used_mem = sys.used_memory() as f64;
                let ram = r2(used_mem / 1_073_741_824.0);
                let ram_total = r1(total_mem / 1_073_741_824.0);

                // Disk throughput: bytes reported since the previous refresh divided by the real elapsed time.
                let now = Instant::now();
                let dt = last_disk_sample
                    .map(|t| now.duration_since(t).as_secs_f64().clamp(0.05, 60.0))
                    .unwrap_or(1.0);
                let mut read_b = 0u64;
                let mut write_b = 0u64;
                let mut c_total = 0u64;
                let mut c_avail = 0u64;
                for d in disks.list() {
                    let u = d.usage();
                    // The fields are the counters accumulated since the previous refresh of this disk list.
                    read_b = read_b.saturating_add(u.read_bytes);
                    write_b = write_b.saturating_add(u.written_bytes);
                    let mount = d.mount_point().to_string_lossy().to_uppercase();
                    if mount.starts_with("C:") || d.mount_point().parent().is_none() {
                        c_total = d.total_space();
                        c_avail = d.available_space();
                    }
                }
                last_disk_sample = Some(now);
                let disk_read = r2(read_b as f64 / dt / 1_000_000.0);
                let disk_write = r2(write_b as f64 / dt / 1_000_000.0);
                let disk_used = if c_total > 0 {
                    Some((c_total.saturating_sub(c_avail) as f64 / 1_073_741_824.0).round() as i64)
                } else {
                    None
                };
                let disk_total = if c_total > 0 {
                    Some((c_total as f64 / 1_073_741_824.0).round() as i64)
                } else {
                    None
                };

                // Network throughput from cumulative adapter counters (virtual adapters excluded).
                let mut rx_total = 0u64;
                let mut tx_total = 0u64;
                let mut all_rx = 0u64;
                let mut all_tx = 0u64;
                for (name, data) in nets.list() {
                    let rx = data.total_received();
                    let tx = data.total_transmitted();
                    all_rx = all_rx.saturating_add(rx);
                    all_tx = all_tx.saturating_add(tx);
                    if !is_virtual_nic(name) {
                        rx_total = rx_total.saturating_add(rx);
                        tx_total = tx_total.saturating_add(tx);
                    }
                }
                if rx_total == 0 && tx_total == 0 {
                    rx_total = all_rx;
                    tx_total = all_tx;
                }
                let now_i = Instant::now();
                let (mut down, mut up) = (0.0, 0.0);
                if let Some((prx, ptx, pt)) = last_net {
                    let ndt = now_i.duration_since(pt).as_secs_f64().clamp(0.05, 60.0);
                    down = r2(rx_total.saturating_sub(prx) as f64 * 8.0 / 1_000_000.0 / ndt);
                    up = r2(tx_total.saturating_sub(ptx) as f64 * 8.0 / 1_000_000.0 / ndt);
                }
                last_net = Some((rx_total, tx_total, now_i));

                while let Ok(p) = ping_rx.try_recv() {
                    last_ping = p;
                }
                let ping = if cfg.ping_on() { last_ping } else { None };
                while let Ok(sample) = gpu_rx.try_recv() {
                    if sample.is_some() {
                        last_gpu = sample;
                    }
                }
                let primary_gpu = last_gpu
                    .as_ref()
                    .and_then(Value::as_array)
                    .and_then(|cards| cards.first());

                let ps = power_status();
                let battery = if ps.has_battery {
                    ps.percent.map(|p| p as i64)
                } else {
                    None
                };
                let charging = if ps.has_battery { ps.charging } else { None };
                let battery_secs = if ps.has_battery {
                    ps.secs_left.map(|s| s as i64)
                } else {
                    None
                };

                let mut sample = json!({
                    "cpu": r1(cpu),
                    "threads": threads,
                    "cpuFreq": cpu_freq,
                    "cpuTemp": null, "cpuTempSrc": null, "cpuPower": null,
                    "ram": ram,
                    "ramTotal": ram_total,
                    "ramCache": null, "ramCommit": null, "ramCommitLimit": null,
                    "procs": sys.processes().len(),
                    "threadsTotal": null
                });
                let disk_part = json!({
                    "diskRead": disk_read, "diskWrite": disk_write,
                    "diskUsed": disk_used, "diskTotal": disk_total,
                    "down": down, "up": up,
                    "ping": ping, "wifiSignal": null,
                    "battery": battery, "charging": charging, "batterySecs": battery_secs,
                    "batteryPower": null, "batteryHealth": null, "batteryCycles": null,
                    "batteryDesignWh": null, "batteryFullWh": null
                });
                let gpu_part = json!({
                    "gpu": primary_gpu.and_then(|g| g["gpu"].as_f64()),
                    "gpuTemp": primary_gpu.and_then(|g| g["temp"].as_f64()),
                    "gpuPower": primary_gpu.and_then(|g| g["power"].as_f64()),
                    "gpuClock": primary_gpu.and_then(|g| g["clock"].as_f64()),
                    "vram": primary_gpu.and_then(|g| g["vram"].as_f64()),
                    "vramTotal": primary_gpu.and_then(|g| g["vramTotal"].as_f64()),
                    "fanGpu": null, "fanCpu": null,
                    "igpu": null, "gpuState": primary_gpu.map(|g| g["state"].clone()),
                    "gpus": last_gpu.clone(),
                    "gpuHotspot": null, "gpuMemTemp": null, "gpuVolt": null, "gpuMemClock": null,
                    "uptime": System::uptime() as i64,
                    "ts": now_secs()
                });
                if let Some(map) = sample.as_object_mut() {
                    if let Some(p) = disk_part.as_object() {
                        map.extend(p.clone());
                    }
                    if let Some(p) = gpu_part.as_object() {
                        map.extend(p.clone());
                    }
                }
                let _ = proxy.send_event(UserEvent::Telemetry(sample));

                let rate = cfg.rate_ms();
                let elapsed = started.elapsed();
                if elapsed < Duration::from_millis(rate) {
                    // Sleep in slices so a faster rate requested by the page is picked up quickly.
                    let mut remaining = Duration::from_millis(rate) - elapsed;
                    while remaining > Duration::ZERO {
                        let slice = remaining.min(Duration::from_millis(100));
                        std::thread::sleep(slice);
                        remaining = remaining.saturating_sub(slice);
                        if cfg.rate_ms() < rate {
                            break;
                        }
                    }
                }
            }
        })
        .ok();
}

/// The payload pushed into the page for one telemetry sample.
pub fn push_script(sample: &Value) -> String {
    format!(
        "window.SH && window.SH.tele && window.SH.tele.push({});",
        sample
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_clamps_rate() {
        let c = TelemetryConfig::new(1);
        assert_eq!(c.rate_ms(), 250);
        c.set_rate(999_999);
        assert_eq!(c.rate_ms(), 60_000);
        c.set_rate(1000);
        assert_eq!(c.rate_ms(), 1000);
        c.set_lite(true);
        assert!(c.lite());
    }

    #[test]
    fn rounded_helpers() {
        assert_eq!(r1(12.345), 12.3);
        assert_eq!(r2(12.345), 12.35);
        assert_eq!(r3(0.12345), 0.123);
    }

    #[test]
    fn cpu_usage_uses_idle_kernel_and_user_deltas() {
        let mut previous = Some((10, 20, 30));
        let usage = cpu_percent_from_times(&mut previous, Some((95, 120, 30))).unwrap();
        assert!((usage - 15.0).abs() < 0.001);
        assert_eq!(previous, Some((95, 120, 30)));
    }

    #[test]
    fn virtual_nics_are_filtered() {
        assert!(is_virtual_nic("vEthernet (WSL)"));
        assert!(!is_virtual_nic("Realtek Gaming GbE Family Controller"));
    }
}
