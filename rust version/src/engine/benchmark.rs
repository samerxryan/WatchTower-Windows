//! Benchmark engine: real CPU, memory, disk, network and CPU stress tests plus the scoring
//! formulas and run history of the original Python engine.
//!
//! Reference points (`REF`) and weights are identical to `watchtower/engine/benchmark.py`, so a
//! score of 1000 always means the same reference machine. The graphics tests run in the UI's
//! WebGL canvas and only their scores are computed here (`score_gpu`, `overall`).

use crate::jobs::{Job, JobError};
use crate::settings;
use blake2::Blake2b512;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MB: usize = 1 << 20;
const MAX_RUNS: usize = 300;
const TMP_PREFIX: &str = "WatchTower-bench-";

const NET_HOST: &str = "speed.cloudflare.com";
const NET_CAP: u64 = 600 * 1000 * 1000;

const CPU_W: (f64, f64) = (0.35, 0.65);
const OVERALL_W: [(&str, f64); 4] = [
    ("cpu", 0.30),
    ("gpu", 0.30),
    ("disk", 0.25),
    ("memory", 0.15),
];
const DISK_W: [(&str, f64); 5] = [
    ("seq_q8_read", 0.20),
    ("seq_q8_write", 0.15),
    ("rnd_q32_read", 0.15),
    ("rnd_q1_read", 0.30),
    ("rnd_q1_write", 0.20),
];

const REF_CPU_ST: [(&str, f64); 4] = [
    ("sha256", 1330.0),
    ("blake2b", 495.0),
    ("zlib_c", 11.2),
    ("zlib_d", 246.0),
];
const REF_CPU_MT: [(&str, f64); 4] = [
    ("sha256", 8300.0),
    ("blake2b", 1830.0),
    ("zlib_c", 59.5),
    ("zlib_d", 890.0),
];
const REF_MEM: [(&str, f64); 4] = [
    ("copy", 24.0),
    ("read", 52.0),
    ("write", 31.0),
    ("latency", 78.0),
];
const REF_DISK: [(&str, f64); 5] = [
    ("seq_q8_read", 6000.0),
    ("seq_q8_write", 5000.0),
    ("rnd_q32_read", 300.0),
    ("rnd_q1_read", 42.0),
    ("rnd_q1_write", 75.0),
];
const REF_GPU_FILL: f64 = 143.0;
const REF_GPU_GEO: f64 = 383.0;

const KERNELS: [Kernel; 4] = [
    Kernel::Sha256,
    Kernel::Blake2b,
    Kernel::ZlibC,
    Kernel::ZlibD,
];

// ------------------------------------------------------------------ numbers

fn round_n(x: f64, d: i32) -> f64 {
    let m = 10f64.powi(d);
    (x * m).round() / m
}

fn round1(x: f64) -> f64 {
    round_n(x, 1)
}

fn round2(x: f64) -> f64 {
    round_n(x, 2)
}

fn round3(x: f64) -> f64 {
    round_n(x, 3)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}

// ------------------------------------------------------------------ scoring (reference math)

/// Weighted geometric mean of (ratio, weight); ratios <= 0 or None are skipped.
fn geo(pairs: &[(Option<f64>, f64)]) -> Option<f64> {
    let mut num = 0.0f64;
    let mut den = 0.0f64;
    for &(r, w) in pairs {
        if let Some(r) = r {
            if r > 0.0 && w != 0.0 {
                num += w * r.ln();
                den += w;
            }
        }
    }
    if den != 0.0 {
        Some((num / den).exp())
    } else {
        None
    }
}

/// Points: ratio -> thousandths, `None` for missing/zero.
fn pts(x: Option<f64>) -> Value {
    match x {
        Some(v) if v != 0.0 && v.is_finite() => json!((v * 1000.0).round() as i64),
        _ => Value::Null,
    }
}

fn score_cpu_part_map(rates: &Map<String, Value>, mode: &str) -> Value {
    let table = if mode == "st" {
        &REF_CPU_ST
    } else {
        &REF_CPU_MT
    };
    let pairs: Vec<(Option<f64>, f64)> = table
        .iter()
        .map(|(k, v)| {
            let r = num(rates.get(*k)).filter(|x| *x != 0.0).map(|x| x / v);
            (r, 1.0)
        })
        .collect();
    pts(geo(&pairs))
}

fn score_cpu(single: Option<f64>, multi: Option<f64>) -> Value {
    match (single, multi) {
        (Some(s), Some(m)) if s != 0.0 && m != 0.0 => {
            json!((s.powf(CPU_W.0) * m.powf(CPU_W.1)).round() as i64)
        }
        (Some(s), _) if s != 0.0 => json!(s.round() as i64),
        (_, Some(m)) if m != 0.0 => json!(m.round() as i64),
        _ => Value::Null,
    }
}

fn score_memory(
    copy: Option<f64>,
    read: Option<f64>,
    write: Option<f64>,
    latency: Option<f64>,
) -> Value {
    let r = |k: &str| {
        REF_MEM
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| *v)
            .unwrap_or(1.0)
    };
    let pairs = [
        (copy.filter(|x| *x != 0.0).map(|x| x / r("copy")), 1.0),
        (read.filter(|x| *x != 0.0).map(|x| x / r("read")), 1.0),
        (write.filter(|x| *x != 0.0).map(|x| x / r("write")), 1.0),
    ];
    let Some(bw) = geo(&pairs) else {
        return Value::Null;
    };
    let lat = latency.filter(|x| *x > 0.0);
    match lat {
        Some(l) => pts(Some(bw.powf(0.8) * (r("latency") / l).powf(0.2))),
        None => pts(Some(bw)),
    }
}

fn score_disk(res: &Map<String, Value>) -> Value {
    let pairs: Vec<(Option<f64>, f64)> = DISK_W
        .iter()
        .map(|(key, w)| {
            let (test, kind) = key.rsplit_once('_').unwrap_or((key, ""));
            let v = res
                .get(test)
                .and_then(|t| t.get(kind))
                .and_then(Value::as_f64);
            let refv = REF_DISK
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| *v)
                .unwrap_or(1.0);
            (v.filter(|x| *x != 0.0).map(|x| x / refv), *w)
        })
        .collect();
    pts(geo(&pairs))
}

fn score_gpu(fill: Option<f64>, geo_fps: Option<f64>) -> Value {
    pts(geo(&[
        (fill.filter(|x| *x != 0.0).map(|x| x / REF_GPU_FILL), 1.0),
        (geo_fps.filter(|x| *x != 0.0).map(|x| x / REF_GPU_GEO), 1.0),
    ]))
}

fn overall_map(scores: &Map<String, Value>) -> Value {
    let pairs: Vec<(Option<f64>, f64)> = OVERALL_W
        .iter()
        .map(|(k, w)| {
            let v = scores.get(*k).and_then(Value::as_f64).unwrap_or(0.0);
            (if v != 0.0 { Some(v / 1000.0) } else { None }, *w)
        })
        .collect();
    pts(geo(&pairs))
}

// ------------------------------------------------------------------ history

static HISTORY_LOCK: Mutex<()> = Mutex::new(());

fn history_path() -> PathBuf {
    settings::data_dir().join("benchmarks.json")
}

fn read_history() -> Vec<Value> {
    let path = history_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let parsed: Result<Value, _> = serde_json::from_str(&text);
    let runs = match parsed {
        Ok(Value::Object(mut m)) => match m.remove("runs") {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        },
        Ok(Value::Array(a)) => a,
        _ => {
            // A damaged file is kept aside instead of being overwritten silently.
            let _ = fs::rename(&path, path.with_extension("json.bad"));
            return Vec::new();
        }
    };
    runs.into_iter().filter(Value::is_object).collect()
}

fn write_history(runs: &[Value]) {
    let trimmed: Vec<Value> = runs.iter().take(MAX_RUNS).cloned().collect();
    let value = json!({ "v": 1, "runs": trimmed });
    let path = history_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // Compact JSON like the original file; written atomically so a crash never truncates it.
    let tmp = path.with_extension("json.tmp");
    if let Ok(text) = serde_json::to_string(&value) {
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::remove_file(&path);
            if fs::rename(&tmp, &path).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}

pub fn history() -> Value {
    let _g = HISTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Value::Array(read_history())
}

fn at_of(r: &Value) -> i64 {
    r.get("at").and_then(Value::as_f64).unwrap_or(0.0) as i64
}

pub fn save_run(run: &Value) -> Result<Value, String> {
    let Some(obj) = run.as_object() else {
        return Err("invalid run".into());
    };
    if !obj.get("kind").map(Value::is_string).unwrap_or(false) {
        return Err("invalid run".into());
    }
    let mut run = obj.clone();
    run.entry("at".to_string())
        .or_insert_with(|| json!(now_ms()));
    let _g = HISTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut runs = read_history();
    let now = now_ms();
    let ids: std::collections::HashSet<String> = runs
        .iter()
        .filter_map(|r| r.get("id").and_then(Value::as_str).map(|s| s.to_string()))
        .collect();
    let mut rid = format!("r{now}");
    let mut n = 1;
    while ids.contains(&rid) {
        rid = format!("r{now}-{n}");
        n += 1;
    }
    run.insert("id".into(), json!(rid));
    runs.insert(0, Value::Object(run.clone()));
    runs.sort_by_key(|r| -at_of(r));
    write_history(&runs);
    Ok(Value::Object(run))
}

pub fn delete_run(id: &str) -> Value {
    let _g = HISTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let runs = read_history();
    let before = runs.len();
    let left: Vec<Value> = runs
        .into_iter()
        .filter(|r| r.get("id").and_then(Value::as_str) != Some(id))
        .collect();
    let removed = before - left.len();
    if removed > 0 {
        write_history(&left);
    }
    json!(removed)
}

pub fn clear_history() -> Value {
    let _g = HISTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = read_history().len();
    write_history(&[]);
    json!(n)
}

// ------------------------------------------------------------------ CPU topology & thread helpers

/// Physical cores: `(efficiency class, logical processor numbers)`, from the same Win32 call as
/// the Python engine so hybrid P/E cores are labelled the same way in the UI.
fn topology() -> Vec<(u8, Vec<u32>)> {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore,
    };
    let mut len: u32 = 0;
    unsafe {
        GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len);
    }
    if len > 0 {
        let mut buf = vec![0u8; len as usize];
        let ok = unsafe {
            GetLogicalProcessorInformationEx(
                RelationProcessorCore,
                buf.as_mut_ptr() as *mut _,
                &mut len,
            )
        };
        if ok != 0 {
            let mut cores: Vec<(u8, Vec<u32>)> = Vec::new();
            let mut off = 0usize;
            let end = (len as usize).min(buf.len());
            while off + 8 <= end {
                let rel = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
                let sz = u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap()) as usize;
                if sz == 0 || off + sz > end {
                    break;
                }
                if rel == 0 && sz >= 48 {
                    let eff = buf[off + 9];
                    let gcount =
                        u16::from_le_bytes(buf[off + 30..off + 32].try_into().unwrap()) as usize;
                    let mut lps = Vec::new();
                    for g in 0..gcount {
                        let base = off + 32 + g * 16;
                        if base + 16 > off + sz {
                            break;
                        }
                        let mask = u64::from_le_bytes(buf[base..base + 8].try_into().unwrap());
                        let group =
                            u16::from_le_bytes(buf[base + 8..base + 10].try_into().unwrap()) as u32;
                        for bit in 0..64u32 {
                            if mask & (1u64 << bit) != 0 {
                                lps.push(group * 64 + bit);
                            }
                        }
                    }
                    cores.push((eff, lps));
                }
                off += sz;
            }
            if !cores.is_empty() {
                return cores;
            }
        }
    }
    let n = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1) as u32;
    (0..n).map(|i| (0u8, vec![i])).collect()
}

#[repr(C)]
struct PowerThrottling {
    version: u32,
    control_mask: u32,
    state_mask: u32,
}

/// Opt the calling thread out of EcoQoS so results do not depend on whether the window is visible.
fn full_speed() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadInformation};
    let st = PowerThrottling {
        version: 1,
        control_mask: 0x1,
        state_mask: 0x0,
    };
    unsafe {
        SetThreadInformation(
            GetCurrentThread(),
            3, // ThreadPowerThrottling
            &st as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<PowerThrottling>() as u32,
        );
    }
}

fn pin(lp: Option<usize>) {
    full_speed();
    if let Some(lp) = lp {
        if lp < 64 {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
            unsafe {
                SetThreadAffinityMask(GetCurrentThread(), 1usize << lp);
            }
        }
    }
}

// ------------------------------------------------------------------ deterministic PRNG + buffers

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng((seed.wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn f64(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
    fn fill(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let b = self.next().to_le_bytes();
            let k = chunk.len();
            chunk.copy_from_slice(&b[..k]);
        }
    }
}

// ------------------------------------------------------------------ CPU benchmark

#[derive(Clone, Copy)]
enum Kernel {
    Sha256,
    Blake2b,
    ZlibC,
    ZlibD,
}

struct CpuData {
    hbuf: Vec<u8>,
    text: Vec<u8>,
    comp: Vec<u8>,
}

impl Kernel {
    fn name(self) -> &'static str {
        match self {
            Kernel::Sha256 => "sha256",
            Kernel::Blake2b => "blake2b",
            Kernel::ZlibC => "zlib_c",
            Kernel::ZlibD => "zlib_d",
        }
    }
    fn nbytes(self) -> u64 {
        match self {
            Kernel::ZlibC | Kernel::ZlibD => (256 * 1024) as u64,
            _ => MB as u64,
        }
    }
    /// One iteration of the kernel; returns a value derived from its output so nothing is elided.
    fn run(self, d: &CpuData) -> u64 {
        match self {
            Kernel::Sha256 => {
                let out = Sha256::digest(&d.hbuf);
                u64::from_le_bytes(out[..8].try_into().unwrap())
            }
            Kernel::Blake2b => {
                let out = Blake2b512::digest(&d.hbuf);
                u64::from_le_bytes(out[..8].try_into().unwrap())
            }
            Kernel::ZlibC => {
                let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(6));
                let _ = enc.write_all(&d.text);
                match enc.finish() {
                    Ok(out) => out.len() as u64,
                    Err(_) => 0,
                }
            }
            Kernel::ZlibD => {
                let mut dec = ZlibDecoder::new(&d.comp[..]);
                let mut out = Vec::with_capacity(d.text.len());
                match dec.read_to_end(&mut out) {
                    Ok(n) => n as u64,
                    Err(_) => 0,
                }
            }
        }
    }
}

fn cpu_data() -> CpuData {
    let mut rng = Rng::new(42);
    let mut hbuf = vec![0u8; MB];
    rng.fill(&mut hbuf);
    let words: Vec<&str> = "orbit nebula comet planet stellar quasar pulsar galaxy photon gravity rocket cosmos signal \
        moon dust light vector matrix kernel thread cache memory engine drive score system window \
        the of and to in is it that for on with as at by from this be or an are"
        .split_whitespace()
        .collect();
    let mut text: Vec<u8> = Vec::with_capacity(256 * 1024 + 64);
    while text.len() < 256 * 1024 {
        let w = words[rng.below(words.len() as u64) as usize];
        text.extend_from_slice(w.as_bytes());
        if rng.f64() < 0.15 {
            text.extend_from_slice(rng.below(1000).to_string().as_bytes());
        }
        text.push(b' ');
    }
    text.truncate(256 * 1024);
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(6));
    let _ = enc.write_all(&text);
    let comp = enc.finish().unwrap_or_default();
    CpuData { hbuf, text, comp }
}

struct RunKernelArgs<'a> {
    job: &'a mut Job,
    kernel: Kernel,
    data: &'a Arc<CpuData>,
    targets: &'a [Option<usize>],
    secs: f64,
    step: usize,
    steps: usize,
    phase: &'static str,
}

/// Runs one kernel on `targets.len()` threads for `secs`. Returns (total MB/s, per-thread MB/s).
fn run_kernel(a: RunKernelArgs<'_>) -> Result<(f64, Vec<f64>), JobError> {
    let n = a.targets.len().max(1);
    let counts: Arc<Vec<AtomicU64>> = Arc::new((0..n).map(|_| AtomicU64::new(0)).collect());
    let stop = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(n + 1));
    let nb = a.kernel.nbytes();
    let mut handles = Vec::new();
    for i in 0..n {
        let data = a.data.clone();
        let counts = counts.clone();
        let stop = stop.clone();
        let barrier = barrier.clone();
        let kernel = a.kernel;
        let lp = a.targets.get(i).copied().flatten();
        let h = std::thread::Builder::new()
            .name("bench-kernel".into())
            .spawn(move || {
                pin(lp);
                barrier.wait();
                let mut c = 0u64;
                let mut sink = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    sink = sink.wrapping_add(kernel.run(&data));
                    c += 1;
                    counts[i].store(c, Ordering::Relaxed);
                }
                std::hint::black_box(sink);
            })
            .map_err(|e| JobError::Failed(format!("Could not start a test thread: {e}")))?;
        handles.push(h);
    }
    let t0 = Instant::now();
    barrier.wait();
    let mut last_t = Instant::now();
    let mut last_c = 0u64;
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let now = Instant::now();
        let tot: u64 = counts.iter().map(|c| c.load(Ordering::Relaxed)).sum();
        let dt = now.duration_since(last_t).as_secs_f64().max(1e-6);
        let rate = (tot - last_c) as f64 * nb as f64 / MB as f64 / dt;
        let el = now.duration_since(t0).as_secs_f64();
        let per: Vec<f64> = counts
            .iter()
            .map(|c| c.load(Ordering::Relaxed) as f64 * nb as f64 / MB as f64 / el.max(1e-6))
            .collect();
        let frac = (el / a.secs).min(1.0);
        let per_json: Value = if a.phase == "multi" {
            json!(per.iter().map(|x| round1(*x)).collect::<Vec<_>>())
        } else {
            Value::Null
        };
        a.job.progress(
            Some((a.step as f64 + frac) / a.steps as f64),
            None,
            json!({
                "phase": a.phase, "kernel": a.kernel.name(), "rate": round1(rate),
                "step": a.step, "steps": a.steps, "perThread": per_json,
            }),
            false,
        );
        last_t = now;
        last_c = tot;
        if a.job.cancelled() || el >= a.secs {
            break;
        }
    }
    stop.store(true, Ordering::Relaxed);
    let dt = t0.elapsed().as_secs_f64().max(1e-6);
    for h in handles {
        let _ = h.join();
    }
    a.job.check()?;
    let per: Vec<f64> = counts
        .iter()
        .map(|c| c.load(Ordering::Relaxed) as f64 * nb as f64 / MB as f64 / dt)
        .collect();
    Ok((per.iter().sum(), per))
}

pub fn cpu(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    full_speed();
    let scale = num(args.first()).unwrap_or(1.0).clamp(0.1, 3.0);
    let cores = topology();
    let lps: Vec<usize> = cores
        .iter()
        .flat_map(|(_, l)| l.iter().map(|&x| x as usize))
        .collect();
    let data = Arc::new(cpu_data());
    let st_secs = 1.25 * scale;
    let mt_secs = 2.0 * scale;
    let steps = KERNELS.len() * 2;
    let t_start = Instant::now();
    let mut single = Map::new();
    let mut multi = Map::new();
    let mut per_thread: Vec<(String, Vec<f64>)> = Vec::new();
    for (phase, secs) in [("single", st_secs), ("multi", mt_secs)] {
        let targets: Vec<Option<usize>> = if phase == "single" {
            vec![None]
        } else {
            lps.iter().map(|&lp| Some(lp)).collect()
        };
        for (i, kernel) in KERNELS.iter().enumerate() {
            let step = if phase == "single" {
                i
            } else {
                KERNELS.len() + i
            };
            let _ = kernel.run(&data); // warm-up
            let (total, per) = run_kernel(RunKernelArgs {
                job,
                kernel: *kernel,
                data: &data,
                targets: &targets,
                secs,
                step,
                steps,
                phase,
            })?;
            let total_r = round1(total);
            if phase == "single" {
                single.insert(kernel.name().to_string(), json!(total_r));
            } else {
                multi.insert(kernel.name().to_string(), json!(total_r));
                per_thread.push((kernel.name().to_string(), per));
            }
            job.progress(
                Some((step + 1) as f64 / steps as f64),
                None,
                json!({
                    "phase": phase, "kernel": kernel.name(), "rate": total_r, "value": total_r,
                    "step": step, "steps": steps,
                }),
                true,
            );
        }
    }
    let s_st = score_cpu_part_map(&single, "st");
    let s_mt = score_cpu_part_map(&multi, "mt");
    let score = score_cpu(s_st.as_f64(), s_mt.as_f64());
    // Each logical processor's speed relative to one thread running alone, averaged over kernels.
    let rel: Vec<f64> = (0..lps.len())
        .map(|i| {
            let mut sum = 0.0;
            for (k, per) in &per_thread {
                let st = num(single.get(k)).unwrap_or(0.0);
                if st != 0.0 {
                    sum += per.get(i).copied().unwrap_or(0.0) / st;
                }
            }
            sum / KERNELS.len() as f64
        })
        .collect();
    let pos: std::collections::HashMap<usize, usize> =
        lps.iter().enumerate().map(|(i, &lp)| (lp, i)).collect();
    let per_core: Vec<Value> = cores
        .iter()
        .map(|(eff, core_lps)| {
            let threads: Vec<f64> = core_lps
                .iter()
                .map(|lp| round3(rel[pos.get(&(*lp as usize)).copied().unwrap_or(0)]))
                .collect();
            let sum: f64 = core_lps
                .iter()
                .map(|lp| rel[pos.get(&(*lp as usize)).copied().unwrap_or(0)])
                .sum();
            json!({ "eff": eff, "rel": round3(sum), "threads": threads })
        })
        .collect();
    let st_sum: f64 = single.values().filter_map(Value::as_f64).sum();
    let mt_sum: f64 = multi.values().filter_map(Value::as_f64).sum();
    let scaling = if st_sum != 0.0 {
        json!(round2(mt_sum / st_sum))
    } else {
        Value::Null
    };
    Ok(json!({
        "single": Value::Object(single), "multi": Value::Object(multi),
        "scoreSingle": s_st, "scoreMulti": s_mt, "score": score,
        "threads": lps.len(), "cores": cores.len(), "scaling": scaling,
        "perCore": per_core, "secs": round1(t_start.elapsed().as_secs_f64()),
    }))
}

// ------------------------------------------------------------------ memory benchmark

#[derive(Clone, Copy)]
struct RawPtr(*mut u8);
unsafe impl Send for RawPtr {}
unsafe impl Sync for RawPtr {}

#[derive(Clone, Copy)]
enum MemMode {
    Copy,
    Read,
    Write,
}

fn mem_op(mode: MemMode, pa: RawPtr, pb: RawPtr, o: usize, n: usize) {
    unsafe {
        match mode {
            MemMode::Copy => std::ptr::copy_nonoverlapping(pa.0.add(o), pb.0.add(o), n),
            MemMode::Read => {
                let a = std::slice::from_raw_parts(pa.0.add(o), n);
                let b = std::slice::from_raw_parts(pb.0.add(o), n);
                std::hint::black_box(a == b);
            }
            MemMode::Write => std::ptr::write_bytes(pb.0.add(o), 0x5A, n),
        }
    }
}

/// Best GB/s over `reps` passes of `mode`, split across `nthreads` threads.
fn mem_par(
    job: &mut Job,
    mode: MemMode,
    size: usize,
    nthreads: usize,
    reps: usize,
    pa: RawPtr,
    pb: RawPtr,
) -> Result<f64, JobError> {
    let sl = (size / nthreads) & !4095usize;
    let mut best = 0.0f64;
    for _ in 0..reps {
        job.check()?;
        let t0 = Instant::now();
        std::thread::scope(|s| {
            for i in 0..nthreads {
                let o = i * sl;
                s.spawn(move || {
                    full_speed();
                    mem_op(mode, pa, pb, o, sl);
                });
            }
        });
        let dt = t0.elapsed().as_secs_f64().max(1e-9);
        best = best.max(sl as f64 * nthreads as f64 / dt / 1e9);
    }
    Ok(best)
}

fn chase_build(nbytes: usize, seed: u64) -> Vec<u64> {
    let n = nbytes / 64;
    let mut order: Vec<u64> = (0..n as u64).collect();
    let mut rng = Rng::new(seed);
    for i in (1..n).rev() {
        let j = rng.below(i as u64 + 1) as usize;
        order.swap(i, j);
    }
    let mut buf = vec![0u64; n * 8];
    for i in 0..n {
        buf[order[i] as usize * 8] = order[(i + 1) % n] * 8;
    }
    buf
}

fn chase(buf: &[u64], steps: usize) -> f64 {
    let t0 = Instant::now();
    let mut p = 0usize;
    for _ in 0..steps {
        p = buf[p] as usize;
        std::hint::black_box(p);
    }
    t0.elapsed().as_secs_f64() / steps as f64 * 1e9
}

pub fn memory(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    full_speed();
    let scale = num(args.first()).unwrap_or(1.0).clamp(0.1, 3.0);
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let avail = sys.available_memory();
    let size = if avail > 3 * 1024 * MB as u64 {
        256 * MB
    } else {
        128 * MB
    };
    let nthreads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8);
    let reps = ((8.0 * scale).round() as usize).max(2);
    let t_start = Instant::now();
    job.progress(
        Some(0.02),
        None,
        json!({"phase": "prepare", "step": 0, "steps": 4, "value": null}),
        false,
    );
    let mut a = vec![0u8; size];
    let mut b = vec![0u8; size];
    a.fill(0x5A);
    b.fill(0x5A);
    let pa = RawPtr(a.as_mut_ptr());
    let pb = RawPtr(b.as_mut_ptr());
    let tests = [
        ("copy", MemMode::Copy, 1.0),
        ("read", MemMode::Read, 2.0),
        ("write", MemMode::Write, 1.0),
    ];
    let mut copy = None;
    let mut read = None;
    let mut write = None;
    for (i, (name, mode, mult)) in tests.iter().enumerate() {
        job.progress(
            Some((i as f64 + 0.1) / 4.0),
            None,
            json!({"phase": name, "step": i, "steps": 4, "value": null}),
            true,
        );
        let v = round2(mem_par(job, *mode, size, nthreads, reps, pa, pb)? * mult);
        match *name {
            "copy" => copy = Some(v),
            "read" => read = Some(v),
            _ => write = Some(v),
        }
        job.progress(
            Some((i + 1) as f64 / 4.0),
            None,
            json!({"phase": name, "step": i, "steps": 4, "value": v}),
            true,
        );
    }
    job.progress(
        Some(0.78),
        None,
        json!({"phase": "latency", "step": 3, "steps": 4, "value": null}),
        true,
    );
    job.check()?;
    let rounds = ((12.0 * scale).round() as usize).max(4);
    let mut latency: Option<f64> = None;
    {
        let big = chase_build(64 * MB, 7);
        let small = chase_build(16 * 1024, 8);
        let mut diffs: Vec<f64> = Vec::new();
        for i in 0..rounds {
            job.check()?;
            let s = chase(&small, 60000);
            let d = chase(&big, 60000) - s;
            diffs.push(d);
            let mut sorted = diffs.clone();
            sorted.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
            let cur = round1(sorted[sorted.len() / 2].max(1.0));
            job.progress(
                Some(0.8 + 0.2 * (i + 1) as f64 / rounds as f64),
                None,
                json!({"phase": "latency", "step": 3, "steps": 4, "value": cur}),
                i == rounds - 1,
            );
            if i == rounds - 1 {
                latency = Some(round1(sorted[sorted.len() / 2].max(1.0)));
            }
        }
    }
    drop(a);
    drop(b);
    let score = score_memory(copy, read, write, latency);
    Ok(json!({
        "copy": copy, "read": read, "write": write, "latency": latency,
        "sizeMb": size / MB, "threads": nthreads, "score": score,
        "secs": round1(t_start.elapsed().as_secs_f64()),
    }))
}

// ------------------------------------------------------------------ disk benchmark

const SIZES_MB: [i64; 4] = [64, 256, 1024, 4096];
const F_NO_BUFFERING: u32 = 0x2000_0000;
const F_WRITE_THROUGH: u32 = 0x8000_0000;
const F_DELETE_ON_CLOSE: u32 = 0x0400_0000;
const ATTR_TEMPORARY: u32 = 0x100;

struct DiskTest {
    key: &'static str,
    block: usize,
    depth: usize,
    rnd: bool,
}

const DISK_TESTS: [DiskTest; 4] = [
    DiskTest {
        key: "seq_q8",
        block: MB,
        depth: 8,
        rnd: false,
    },
    DiskTest {
        key: "seq_q1",
        block: MB,
        depth: 1,
        rnd: false,
    },
    DiskTest {
        key: "rnd_q32",
        block: 4096,
        depth: 32,
        rnd: true,
    },
    DiskTest {
        key: "rnd_q1",
        block: 4096,
        depth: 1,
        rnd: true,
    },
];

const DISK_ERR: &str = "The disk returned an error during the test.";

fn system_drive() -> String {
    std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".into())
        .to_uppercase()
}

fn tmp_dir_for(drive: &str) -> (PathBuf, bool) {
    let temp = std::env::var("TEMP")
        .or_else(|_| std::env::var("TMP"))
        .unwrap_or_default();
    if temp.len() >= 2 && temp[..2].eq_ignore_ascii_case(drive) {
        (PathBuf::from(temp), false)
    } else {
        (
            PathBuf::from(format!("{drive}\\WatchTower benchmark")),
            true,
        )
    }
}

fn sweep_bench_files(folder: &Path) {
    let Ok(rd) = fs::read_dir(folder) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(TMP_PREFIX) && name.ends_with(".tmp") {
            let _ = fs::remove_file(e.path());
        }
    }
}

fn drive_free(drive: &str) -> Option<(u64, u64)> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let root = format!("{drive}\\");
    let w = crate::win::wide(&root);
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    let ok =
        unsafe { GetDiskFreeSpaceExW(w.as_ptr(), std::ptr::null_mut(), &mut total, &mut free) };
    if ok != 0 {
        Some((total, free))
    } else {
        None
    }
}

/// Fixed drives for the disk test dropdown (the same shape `benchmark.drives` returns).
pub fn drives() -> Vec<Value> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};
    let mut out = Vec::new();
    let sysd = system_drive();
    for letter in b'A'..=b'Z' {
        let root = format!("{}:\\", letter as char);
        let root_w = crate::win::wide(&root);
        let kind = unsafe { GetDriveTypeW(root_w.as_ptr()) };
        if kind != 3 {
            continue; // fixed drives only
        }
        let Some((total, free)) = drive_free(&format!("{}:", letter as char)) else {
            continue;
        };
        let mut label_buf = [0u16; 261];
        let mut fs_buf = [0u16; 261];
        let vi = unsafe {
            GetVolumeInformationW(
                root_w.as_ptr(),
                label_buf.as_mut_ptr(),
                261,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs_buf.as_mut_ptr(),
                261,
            )
        };
        let (label, fs_name) = if vi != 0 {
            (
                crate::win::from_wide_until(&label_buf),
                crate::win::from_wide_until(&fs_buf),
            )
        } else {
            (String::new(), String::new())
        };
        let letter_s = format!("{}:", letter as char);
        out.push(json!({
            "letter": letter_s, "label": label, "fs": fs_name,
            "total": total, "free": free, "system": letter_s.eq_ignore_ascii_case(&sysd),
        }));
    }
    out.sort_by_key(|d| {
        let sys = !d["system"].as_bool().unwrap_or(false);
        let letter = d["letter"].as_str().unwrap_or("").to_string();
        (sys, letter)
    });
    out
}

#[allow(clippy::too_many_arguments)]
fn qd_run(
    job: &mut Job,
    file: &fs::File,
    size: u64,
    block: usize,
    depth: usize,
    rnd: bool,
    write: bool,
    secs: f64,
    src: &[u8],
    step: usize,
    steps: usize,
    key: &str,
) -> Result<(f64, f64, Option<f64>), JobError> {
    use std::os::windows::fs::FileExt;
    let nblk = (size / block as u64).max(1);
    let seq = AtomicU64::new(0);
    let ops = AtomicU64::new(0);
    let lat_ns = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let err: Mutex<Option<String>> = Mutex::new(None);
    let kind = if write { "write" } else { "read" };
    let t0 = Instant::now();
    let (seq, ops, lat_ns, stop, err) = (&seq, &ops, &lat_ns, &stop, &err);
    std::thread::scope(|s| {
        for ti in 0..depth {
            let mut rng = Rng::new(1234 + depth as u64 + ti as u64 * 7919);
            let mut buf = if write {
                let mut b = vec![0u8; block];
                // Each block is filled from the 1 MB pattern (block is 4 KiB, 1 MiB or 1 MiB).
                for (c, chunk) in b.chunks_mut(MB).enumerate() {
                    let start = (c * MB) % src.len();
                    let n = chunk.len().min(src.len() - start);
                    chunk[..n].copy_from_slice(&src[start..start + n]);
                }
                b
            } else {
                vec![0u8; block]
            };
            s.spawn(move || {
                full_speed();
                while !stop.load(Ordering::Relaxed) {
                    let off = if rnd {
                        rng.below(nblk) * block as u64
                    } else {
                        seq.fetch_add(1, Ordering::Relaxed) % nblk * block as u64
                    };
                    let t1 = Instant::now();
                    let res = if write {
                        file.seek_write(&buf, off)
                    } else {
                        file.seek_read(&mut buf, off)
                    };
                    let dt = t1.elapsed();
                    match res {
                        Ok(n) if n == block => {
                            ops.fetch_add(1, Ordering::Relaxed);
                            lat_ns.fetch_add(dt.as_nanos() as u64, Ordering::Relaxed);
                        }
                        _ => {
                            let mut e = err.lock().unwrap_or_else(|e| e.into_inner());
                            if e.is_none() {
                                *e = Some(DISK_ERR.to_string());
                            }
                            break;
                        }
                    }
                }
            });
        }
        let mut last_t = Instant::now();
        let mut last_n = 0u64;
        loop {
            std::thread::sleep(Duration::from_millis(40));
            let now = Instant::now();
            let done = ops.load(Ordering::Relaxed);
            let el = now.duration_since(t0).as_secs_f64();
            if now.duration_since(last_t).as_secs_f64() >= 0.2 {
                let dt = now.duration_since(last_t).as_secs_f64().max(1e-6);
                let rate = (done - last_n) as f64 * block as f64 / 1e6 / dt;
                let frac = (el / secs).min(1.0);
                job.progress(
                    Some((step as f64 + frac) / steps as f64),
                    None,
                    json!({"phase": key, "kind": kind, "rate": round1(rate), "step": step, "steps": steps}),
                    false,
                );
                last_t = now;
                last_n = done;
            }
            if job.cancelled() || err.lock().map(|e| e.is_some()).unwrap_or(true) || el >= secs {
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
    });
    if let Some(e) = err.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return Err(JobError::Failed(e));
    }
    job.check()?;
    let dt = t0.elapsed().as_secs_f64().max(1e-9);
    let done = ops.load(Ordering::Relaxed);
    if done == 0 {
        return Err(JobError::Failed(DISK_ERR.into()));
    }
    let mbs = done as f64 * block as f64 / 1e6 / dt;
    let iops = done as f64 / dt;
    let lat_us = lat_ns.load(Ordering::Relaxed) as f64 / done as f64 / 1000.0;
    Ok((mbs, iops, Some(lat_us)))
}

pub fn disk(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    use std::os::windows::fs::OpenOptionsExt;
    full_speed();
    let drive_arg = args
        .first()
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(system_drive);
    let drive: String = drive_arg.to_uppercase().chars().take(2).collect();
    let size_mb: i64 = match args.get(1) {
        None | Some(Value::Null) => 1024,
        Some(v) => v
            .as_i64()
            .or_else(|| v.as_f64().map(|f| f as i64))
            .unwrap_or(0),
    };
    let size_mb = if size_mb == 0 { 1024 } else { size_mb };
    if !SIZES_MB.contains(&size_mb) {
        return Err(JobError::Failed("invalid size".into()));
    }
    let scale = num(args.get(2)).unwrap_or(1.0).clamp(0.1, 3.0);
    let size = size_mb as u64 * MB as u64;
    let need = size + 1024 * MB as u64;
    let Some((_, free)) = drive_free(&drive) else {
        return Err(JobError::Failed(format!("Drive {drive} is not available.")));
    };
    if free < need {
        let gb = round1(need as f64 / (1024.0 * 1024.0 * 1024.0));
        return Err(JobError::Failed(format!(
            "Drive {drive} needs at least {gb} GB free for this test."
        )));
    }
    let (folder, own) = tmp_dir_for(&drive);
    let mut created_dir = false;
    if own && !folder.is_dir() {
        if fs::create_dir_all(&folder).is_err() {
            return Err(JobError::Failed(format!(
                "WatchTower cannot write on drive {drive}."
            )));
        }
        created_dir = true;
    }
    sweep_bench_files(&folder);
    let path = folder.join(format!(
        "{TMP_PREFIX}{}-{}.tmp",
        std::process::id(),
        now_ms()
    ));
    let mut src = vec![0u8; MB];
    Rng::new(9).fill(&mut src);
    let secs = 3.0 * scale;
    let steps = 1 + DISK_TESTS.len() * 2;
    let t_start = Instant::now();

    let outcome: Result<Value, JobError> = (|| {
        let flags = F_NO_BUFFERING | F_WRITE_THROUGH | F_DELETE_ON_CLOSE;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .custom_flags(flags)
            .attributes(ATTR_TEMPORARY)
            .open(&path)
            .map_err(|_| {
                JobError::Failed("Windows did not let WatchTower create the test file.".into())
            })?;
        {
            use std::os::windows::fs::FileExt;
            let nchunks = size / MB as u64;
            let t0 = Instant::now();
            for i in 0..nchunks {
                job.check()?;
                let off = i * MB as u64;
                let n = file
                    .seek_write(&src, off)
                    .map_err(|_| JobError::Failed(DISK_ERR.into()))?;
                if n != MB {
                    return Err(JobError::Failed(DISK_ERR.into()));
                }
                if i % 16 == 0 {
                    let el = t0.elapsed().as_secs_f64();
                    let rate = if el > 0.05 {
                        json!(round1(i as f64 * MB as f64 / 1e6 / el))
                    } else {
                        Value::Null
                    };
                    job.progress(
                        Some((i as f64 / nchunks as f64) / steps as f64),
                        None,
                        json!({"phase": "prepare", "step": 0, "steps": steps, "value": null, "rate": rate}),
                        false,
                    );
                }
            }
        }
        let mut results = Map::new();
        let mut step = 1usize;
        for t in &DISK_TESTS {
            let mut entry = Map::new();
            for write in [false, true] {
                let kind = if write { "write" } else { "read" };
                let (mbs, iops, lat) = qd_run(
                    job, &file, size, t.block, t.depth, t.rnd, write, secs, &src, step, steps,
                    t.key,
                )?;
                entry.insert(kind.to_string(), json!(round1(mbs)));
                if t.rnd {
                    entry.insert(format!("{kind}Iops"), json!(iops.round() as i64));
                }
                if t.depth == 1 {
                    if let Some(l) = lat {
                        entry.insert(format!("{kind}Lat"), json!(round1(l)));
                    }
                }
                job.progress(
                    Some((step + 1) as f64 / steps as f64),
                    None,
                    json!({
                        "phase": t.key, "kind": kind, "step": step, "steps": steps,
                        "value": round1(mbs),
                    }),
                    true,
                );
                step += 1;
            }
            results.insert(t.key.to_string(), Value::Object(entry));
        }
        let score = score_disk(&results);
        Ok(json!({
            "drive": drive, "sizeMb": size_mb, "tests": Value::Object(results),
            "score": score, "secs": round1(t_start.elapsed().as_secs_f64()),
        }))
    })();

    // The delete-on-close flag removes the file when its last handle is dropped; retry once otherwise.
    let _ = fs::remove_file(&path);
    if created_dir {
        let _ = fs::remove_dir(&folder);
    }
    outcome
}

// ------------------------------------------------------------------ CPU stress test

const STRESS_CPU_LIMIT: f64 = 100.0;
const STRESS_MAX_SECONDS: u64 = 3600;
const NO_TEMP_GRACE: f64 = 20.0;

/// Loads every logical processor with SHA-256 and zlib round-trip checks for `seconds`.
/// Stops at the limit, when cancelled, or (with `require_temp`) after 20 s without a temperature
/// reading. This backend has no CPU temperature sensor source, so `cpuTempMax` is always null.
pub fn stress_cpu(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    let seconds = args
        .first()
        .and_then(|v| v.as_f64())
        .map(|v| v as u64)
        .unwrap_or(60)
        .clamp(5, STRESS_MAX_SECONDS);
    let threads_arg = args.get(1).and_then(|v| v.as_u64());
    let require_temp = args.get(2).and_then(Value::as_bool).unwrap_or(false);
    let cores = topology();
    let mut lps: Vec<usize> = cores
        .iter()
        .flat_map(|(_, l)| l.iter().map(|&x| x as usize))
        .collect();
    if let Some(t) = threads_arg {
        lps.truncate((t as usize).max(1));
    }
    if lps.is_empty() {
        lps.push(0);
    }
    let nthreads = lps.len();
    let mut rng = Rng::new(5);
    let mut data = vec![0u8; MB];
    rng.fill(&mut data);
    let want: Vec<u8> = Sha256::digest(&data).to_vec();
    let text: Vec<u8> = {
        let mut r = Rng::new(77);
        let words: Vec<&str> = "orbit nebula comet planet stellar quasar pulsar galaxy photon gravity rocket cosmos signal \
            moon dust light vector matrix kernel thread cache memory engine drive score system window \
            the of and to in is it that for on with as at by from this be or an are"
            .split_whitespace()
            .collect();
        let mut t: Vec<u8> = Vec::with_capacity(128 * 1024 + 32);
        while t.len() < 128 * 1024 {
            t.extend_from_slice(words[r.below(words.len() as u64) as usize].as_bytes());
            if r.f64() < 0.15 {
                t.extend_from_slice(r.below(1000).to_string().as_bytes());
            }
            t.push(b' ');
        }
        t.truncate(128 * 1024);
        t
    };
    let data = Arc::new(data);
    let text = Arc::new(text);
    let counts: Arc<Vec<AtomicU64>> = Arc::new((0..nthreads).map(|_| AtomicU64::new(0)).collect());
    let errors = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for i in 0..nthreads {
        let data = data.clone();
        let text = text.clone();
        let want = want.clone();
        let counts = counts.clone();
        let errors = errors.clone();
        let stop = stop.clone();
        let lp = lps[i];
        let h = std::thread::Builder::new()
            .name("bench-stress".into())
            .spawn(move || {
                pin(Some(lp));
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    if Sha256::digest(data.as_slice()).as_slice() != want.as_slice() {
                        errors.fetch_add(1, Ordering::Relaxed);
                    }
                    if n % 8 == 0 {
                        let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(1));
                        let _ = enc.write_all(&text);
                        if let Ok(comp) = enc.finish() {
                            let mut dec = ZlibDecoder::new(&comp[..]);
                            let mut out = Vec::with_capacity(text.len());
                            if dec.read_to_end(&mut out).is_err() || out != *text {
                                errors.fetch_add(1, Ordering::Relaxed);
                            }
                        } else {
                            errors.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    n += 1;
                    counts[i].store(n, Ordering::Relaxed);
                }
            })
            .map_err(|e| JobError::Failed(format!("Could not start a test thread: {e}")))?;
        handles.push(h);
    }
    let t0 = Instant::now();
    let mut last_t = Instant::now();
    let mut last_c = 0u64;
    let mut rates: Vec<f64> = Vec::new();
    let mut reason: Option<Value> = None;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let now = Instant::now();
        if require_temp && reason.is_none() && now.duration_since(t0).as_secs_f64() >= NO_TEMP_GRACE
        {
            reason = Some(json!({ "part": "notemp" }));
        }
        let tot: u64 = counts.iter().map(|c| c.load(Ordering::Relaxed)).sum();
        let dt = now.duration_since(last_t).as_secs_f64().max(1e-6);
        let rate = (tot - last_c) as f64 * MB as f64 / 1e6 / dt;
        rates.push(rate);
        last_t = now;
        last_c = tot;
        let el = now.duration_since(t0).as_secs_f64();
        job.progress(
            Some((el / seconds as f64).min(1.0)),
            None,
            json!({
                "elapsed": round1(el), "rate": rate.round(),
                "errors": errors.load(Ordering::Relaxed),
            }),
            false,
        );
        if job.cancelled() || el >= seconds as f64 || reason.is_some() {
            break;
        }
    }
    let stopped = job.cancelled() || reason.is_some();
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        let _ = h.join();
    }
    let el = t0.elapsed().as_secs_f64();
    let k = (rates.len() / 6).max(1).min(rates.len().max(1));
    let avg = |s: &[f64]| -> Value {
        if s.is_empty() {
            Value::Null
        } else {
            json!((s.iter().sum::<f64>() / s.len() as f64).round() as i64)
        }
    };
    let first = if rates.is_empty() {
        &rates[..]
    } else {
        &rates[..k]
    };
    let last = if rates.is_empty() {
        &rates[..]
    } else {
        &rates[rates.len() - k..]
    };
    let _ = STRESS_CPU_LIMIT;
    Ok(json!({
        "elapsed": round1(el), "errors": errors.load(Ordering::Relaxed), "threads": nthreads,
        "stopped": stopped, "reason": reason, "cpuTempMax": null,
        "rateStart": avg(first), "rateEnd": avg(last),
    }))
}

// ------------------------------------------------------------------ network benchmark (curl.exe)

fn curl_available() -> bool {
    Command::new("curl.exe")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn net_reason() -> String {
    format!("Could not reach {NET_HOST}. Check your internet connection.")
}

/// Parallel transfers for `secs` with `nconn` curl streams. Returns (Mbit/s after a 1 s ramp-up,
/// bytes moved). Live progress is measured from the growing download files / completed uploads.
fn transfer(
    job: &mut Job,
    direction: &str,
    secs: f64,
    nconn: usize,
    step: usize,
    steps: usize,
) -> Result<(f64, u64), JobError> {
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    let stamp = now_ms();
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicU64::new(0));
    let errors = Arc::new(AtomicU64::new(0));
    let upfile = dir.join(format!("WatchTower-net-{pid}-{stamp}-up.bin"));
    if direction == "up" {
        let mut f = fs::File::create(&upfile).map_err(|_| JobError::Failed(net_reason()))?;
        let zeros = vec![0u8; 64 * 1024];
        let mut left = 8_000_000usize;
        while left > 0 {
            let n = left.min(zeros.len());
            f.write_all(&zeros[..n])
                .map_err(|_| JobError::Failed(net_reason()))?;
            left -= n;
        }
        drop(f);
    }
    let files: Vec<PathBuf> = (0..nconn)
        .map(|i| dir.join(format!("WatchTower-net-{pid}-{stamp}-{direction}-{i}.part")))
        .collect();
    let mut handles = Vec::new();
    for i in 0..nconn {
        let stop = stop.clone();
        let done = done.clone();
        let errors = errors.clone();
        let file = files[i].clone();
        let upfile = upfile.clone();
        let direction = direction.to_string();
        let h = std::thread::Builder::new()
            .name("bench-net".into())
            .spawn(move || {
                full_speed();
                if direction == "down" {
                    let url = format!("https://{NET_HOST}/__down?bytes=25000000");
                    while !stop.load(Ordering::Relaxed) {
                        let _ = fs::remove_file(&file);
                        let mut child = match Command::new("curl.exe")
                            .args([
                                "-sS",
                                "-A",
                                "WatchTower benchmark",
                                "-H",
                                "Accept-Encoding: identity",
                                "-o",
                            ])
                            .arg(&file)
                            .arg(&url)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .creation_flags(0x0800_0000)
                            .spawn()
                        {
                            Ok(c) => c,
                            Err(_) => {
                                errors.fetch_add(1, Ordering::Relaxed);
                                break;
                            }
                        };
                        let mut killed = false;
                        let ok = loop {
                            if stop.load(Ordering::Relaxed) {
                                let _ = child.kill();
                                let _ = child.wait();
                                killed = true;
                                break false;
                            }
                            match child.try_wait() {
                                Ok(Some(st)) => break st.success(),
                                Ok(None) => std::thread::sleep(Duration::from_millis(30)),
                                Err(_) => break false,
                            }
                        };
                        let sz = fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
                        let _ = fs::remove_file(&file);
                        if sz > 0 {
                            done.fetch_add(sz, Ordering::Relaxed);
                        }
                        if killed {
                            break;
                        }
                        if !ok && sz == 0 {
                            errors.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        if done.load(Ordering::Relaxed) >= NET_CAP {
                            break;
                        }
                    }
                } else {
                    let url = format!("https://{NET_HOST}/__up");
                    let up_arg = format!("@{}", upfile.display());
                    while !stop.load(Ordering::Relaxed) {
                        let mut child = match Command::new("curl.exe")
                            .args([
                                "-sS",
                                "-A",
                                "WatchTower benchmark",
                                "-H",
                                "Content-Type: application/octet-stream",
                                "-X",
                                "POST",
                                "--data-binary",
                            ])
                            .arg(&up_arg)
                            .args(["-o", "NUL", "-w", "%{size_upload}"])
                            .arg(&url)
                            .stdin(Stdio::null())
                            .stdout(Stdio::piped())
                            .stderr(Stdio::null())
                            .creation_flags(0x0800_0000)
                            .spawn()
                        {
                            Ok(c) => c,
                            Err(_) => {
                                errors.fetch_add(1, Ordering::Relaxed);
                                break;
                            }
                        };
                        let mut killed = false;
                        loop {
                            if stop.load(Ordering::Relaxed) {
                                let _ = child.kill();
                                let _ = child.wait();
                                killed = true;
                                break;
                            }
                            match child.try_wait() {
                                Ok(Some(_)) => break,
                                Ok(None) => std::thread::sleep(Duration::from_millis(30)),
                                Err(_) => break,
                            }
                        }
                        if killed {
                            break;
                        }
                        let sz: u64 = child
                            .wait_with_output()
                            .ok()
                            .and_then(|o| {
                                String::from_utf8_lossy(&o.stdout)
                                    .trim()
                                    .parse::<u64>()
                                    .ok()
                            })
                            .unwrap_or(0);
                        if sz > 0 {
                            done.fetch_add(sz, Ordering::Relaxed);
                        } else {
                            errors.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        if done.load(Ordering::Relaxed) >= NET_CAP {
                            break;
                        }
                    }
                }
            })
            .map_err(|_| JobError::Failed(net_reason()))?;
        handles.push(h);
    }
    let t0 = Instant::now();
    let mut base: Option<(Instant, u64)> = None;
    let mut last_t = t0;
    let mut last_b = 0u64;
    let mut cancelled = false;
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let now = Instant::now();
        let live: u64 = if direction == "down" {
            files
                .iter()
                .map(|f| fs::metadata(f).map(|m| m.len()).unwrap_or(0))
                .sum()
        } else {
            0
        };
        let tot = done.load(Ordering::Relaxed) + live;
        let el = now.duration_since(t0).as_secs_f64();
        if base.is_none() && el >= 1.0 {
            base = Some((now, tot));
        }
        let dt = now.duration_since(last_t).as_secs_f64().max(1e-6);
        let rate = tot.saturating_sub(last_b) as f64 * 8.0 / 1e6 / dt;
        job.progress(
            Some((step as f64 + (el / secs).min(1.0)) / steps as f64),
            None,
            json!({"phase": direction, "rate": round1(rate), "value": null, "step": step, "steps": steps}),
            false,
        );
        last_t = now;
        last_b = tot;
        let finished = handles.iter().all(|h| h.is_finished());
        if job.cancelled() {
            cancelled = true;
            break;
        }
        if el >= secs || tot >= NET_CAP || finished {
            break;
        }
    }
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        let _ = h.join();
    }
    let end_t = Instant::now();
    let end_b = done.load(Ordering::Relaxed);
    for f in &files {
        let _ = fs::remove_file(f);
    }
    if direction == "up" {
        let _ = fs::remove_file(&upfile);
    }
    if cancelled {
        return Err(JobError::Cancelled);
    }
    if end_b == 0 || (errors.load(Ordering::Relaxed) > 0 && end_b < 1_000_000) {
        return Err(JobError::Failed(net_reason()));
    }
    let (bt, bb) = match base {
        Some((t, b)) if end_t.saturating_duration_since(t).as_secs_f64() >= 0.5 => (t, b),
        _ => (t0, 0),
    };
    if end_b <= bb {
        return Err(JobError::Failed(net_reason()));
    }
    let span = end_t.saturating_duration_since(bt).as_secs_f64().max(1e-6);
    let mbps = (end_b - bb) as f64 * 8.0 / 1e6 / span;
    Ok((mbps, end_b))
}

pub fn network(job: &mut Job, args: &[Value]) -> Result<Value, JobError> {
    use std::net::{TcpStream, ToSocketAddrs};
    full_speed();
    let scale = num(args.first()).unwrap_or(1.0).clamp(0.2, 3.0);
    let t_start = Instant::now();
    job.progress(
        Some(0.01),
        None,
        json!({"phase": "connect", "step": 0, "steps": 3}),
        false,
    );
    if !curl_available() {
        return Err(JobError::Failed(
            "The network test needs curl.exe (included with Windows 10 and later).".into(),
        ));
    }
    // One tiny request to speed.cloudflare.com: confirms reachability and reads the edge colo/city.
    let out = Command::new("curl.exe")
        .args([
            "-sS",
            "-m",
            "10",
            "-A",
            "WatchTower benchmark",
            "-H",
            "Accept-Encoding: identity",
            "-D",
            "-",
            "-o",
            "NUL",
        ])
        .arg(format!("https://{NET_HOST}/__down?bytes=0"))
        .stdin(Stdio::null())
        .creation_flags(0x0800_0000)
        .output();
    let Ok(out) = out else {
        return Err(JobError::Failed(net_reason()));
    };
    if !out.status.success() {
        return Err(JobError::Failed(net_reason()));
    }
    let headers = String::from_utf8_lossy(&out.stdout);
    let mut colo = String::new();
    let mut city = String::new();
    let mut body = String::new();
    // curl -D - prints response headers, then the body (empty here). Handle redirects/1xx blocks too.
    for line in headers.lines() {
        if line.starts_with("HTTP/") {
            body.clear();
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            match k.trim().to_ascii_lowercase().as_str() {
                "colo" => colo = v.trim().to_string(),
                "city" => city = v.trim().to_string(),
                _ => {}
            }
        }
    }
    let addr = (NET_HOST, 443)
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
        .ok_or_else(|| JobError::Failed(net_reason()))?;
    // Latency: time to open a TCP connection, 12 samples, drop the first (cold caches).
    let mut lat: Vec<f64> = Vec::new();
    for i in 0..12 {
        job.check()?;
        let t0 = Instant::now();
        if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            lat.push(t0.elapsed().as_secs_f64() * 1000.0);
            drop(s);
        }
        let last = lat.last().map(|v| round1(*v));
        job.progress(
            Some((i as f64 + 1.0) / 12.0 / 3.0),
            None,
            json!({"phase": "latency", "step": 0, "steps": 3, "rate": null, "value": last}),
            false,
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    if lat.is_empty() {
        return Err(JobError::Failed(net_reason()));
    }
    if lat.len() > 4 {
        lat.remove(0);
    }
    let mut ls = lat.clone();
    ls.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let latency = round1(ls[ls.len() / 2]);
    let jitter = if lat.len() > 1 {
        let mut sum = 0.0;
        for w in lat.windows(2) {
            sum += (w[1] - w[0]).abs();
        }
        round1(sum / (lat.len() - 1) as f64)
    } else {
        0.0
    };
    let mut res = json!({
        "server": {"colo": colo, "city": city}, "host": NET_HOST,
        "latency": latency, "jitter": jitter,
    });
    let (down, down_bytes) = transfer(job, "down", 7.0 * scale, 4, 1, 3)?;
    res["down"] = json!(round1(down));
    res["downMb"] = json!(round1(down_bytes as f64 / 1e6));
    job.progress(
        Some(2.0 / 3.0),
        None,
        json!({"phase": "down", "rate": null, "value": round1(down), "step": 1, "steps": 3}),
        true,
    );
    let (up, up_bytes) = transfer(job, "up", 7.0 * scale, 4, 2, 3)?;
    res["up"] = json!(round1(up));
    res["upMb"] = json!(round1(up_bytes as f64 / 1e6));
    job.progress(
        Some(1.0),
        None,
        json!({"phase": "up", "rate": null, "value": round1(up), "step": 2, "steps": 3}),
        true,
    );
    res["secs"] = json!(round1(t_start.elapsed().as_secs_f64()));
    Ok(res)
}

// ------------------------------------------------------------------ synchronous engine entry points

pub fn score_gpu_call(args: &[Value]) -> Value {
    score_gpu(num(args.first()), num(args.get(1)))
}

pub fn overall_call(args: &[Value]) -> Value {
    match args.first() {
        Some(Value::Object(m)) => overall_map(m),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_scores_are_one_thousand() {
        let st = Map::new();
        let _ = st;
        let pairs = [(Some(1.0), 1.0), (Some(1.0), 1.0)];
        assert_eq!(geo(&pairs), Some(1.0));
        let mut cpu_st = Map::new();
        for (k, v) in REF_CPU_ST {
            cpu_st.insert(k.to_string(), json!(v));
        }
        assert_eq!(score_cpu_part_map(&cpu_st, "st"), json!(1000));
        let mut mem = Map::new();
        let (c, r, w, l) = (REF_MEM[0].1, REF_MEM[1].1, REF_MEM[2].1, REF_MEM[3].1);
        let _ = &mut mem;
        assert_eq!(
            score_memory(Some(c), Some(r), Some(w), Some(l)),
            json!(1000)
        );
        assert_eq!(
            score_gpu(Some(REF_GPU_FILL), Some(REF_GPU_GEO)),
            json!(1000)
        );
        let mut scores = Map::new();
        scores.insert("cpu".into(), json!(1000));
        scores.insert("gpu".into(), json!(1000));
        scores.insert("disk".into(), json!(1000));
        scores.insert("memory".into(), json!(1000));
        assert_eq!(overall_map(&scores), json!(1000));
    }

    #[test]
    fn missing_parts_are_skipped_and_weights_renormalize() {
        let mut scores = Map::new();
        scores.insert("cpu".into(), json!(1200));
        scores.insert("memory".into(), json!(800));
        // geometric mean of 1.2^(.30) * 0.8^(.15)
        let expect = ((0.30f64 * 1.2f64.ln() + 0.15 * 0.8f64.ln()) / 0.45).exp();
        assert_eq!(
            overall_map(&scores),
            json!((expect * 1000.0).round() as i64)
        );
        assert_eq!(score_gpu(None, None), Value::Null);
        assert_eq!(score_memory(None, None, None, None), Value::Null);
    }

    #[test]
    fn disk_score_uses_only_weighted_tests() {
        let mut res = Map::new();
        let mut seq = Map::new();
        seq.insert("read".into(), json!(6000.0));
        seq.insert("write".into(), json!(5000.0));
        let mut r32 = Map::new();
        r32.insert("read".into(), json!(300.0));
        let mut r1 = Map::new();
        r1.insert("read".into(), json!(42.0));
        r1.insert("write".into(), json!(75.0));
        res.insert("seq_q8".into(), Value::Object(seq));
        res.insert("rnd_q32".into(), Value::Object(r32));
        res.insert("rnd_q1".into(), Value::Object(r1));
        assert_eq!(score_disk(&res), json!(1000));
    }

    #[test]
    fn cpu_score_combines_single_and_multi() {
        assert_eq!(score_cpu(Some(1000.0), Some(1000.0)), json!(1000));
        assert_eq!(
            score_cpu(Some(1100.0), Some(1300.0)),
            json!((1100f64.powf(0.35) * 1300f64.powf(0.65)).round() as i64)
        );
        assert_eq!(score_cpu(None, Some(900.0)), json!(900));
        assert_eq!(score_cpu(None, None), Value::Null);
    }

    #[test]
    fn topology_reports_at_least_one_thread() {
        let cores = topology();
        let lps: usize = cores.iter().map(|(_, l)| l.len()).sum();
        assert!(lps >= 1);
        assert!(
            !cfg!(windows)
                || lps
                    == std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(lps)
        );
    }

    #[test]
    fn drives_lists_system_drive_first() {
        let d = drives();
        if let Some(first) = d.first() {
            assert_eq!(first["system"], json!(true));
            assert!(first["letter"].as_str().unwrap_or("").ends_with(':'));
        }
    }

    #[test]
    fn history_roundtrip_is_isolated_by_data_dir() {
        // Uses a process-wide temp data dir; other tests never touch HISTORY_LOCK or the file.
        let dir = tempfile::tempdir().unwrap();
        let saved = std::env::var_os("WATCHTOWER_DATA");
        std::env::set_var("WATCHTOWER_DATA", dir.path());
        let a = save_run(&json!({"kind": "cpu", "score": 1111, "at": 1000})).unwrap();
        let b = save_run(&json!({"kind": "cpu", "score": 1222, "at": 2000})).unwrap();
        assert!(a["id"].as_str().unwrap().starts_with('r'));
        assert_ne!(a["id"], b["id"]);
        let runs = read_history();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0]["at"], json!(2000));
        assert_eq!(delete_run(b["id"].as_str().unwrap()), json!(1));
        assert_eq!(read_history().len(), 1);
        assert_eq!(clear_history(), json!(1));
        assert!(read_history().is_empty());
        match saved {
            Some(v) => std::env::set_var("WATCHTOWER_DATA", v),
            None => std::env::remove_var("WATCHTOWER_DATA"),
        }
    }
}
