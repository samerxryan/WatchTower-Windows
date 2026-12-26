//! Extra `system` calls: inventory counts and a JPEG screen thumbnail captured through Windows' own
//! GDI (System.Drawing) from PowerShell. Both return real data; nothing is sampled or fabricated.

use super::util;
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static COUNTS_CACHE: Mutex<Option<(Instant, Value)>> = Mutex::new(None);

fn uninstall_count(hive: util::RegHive, sub: &str) -> Vec<(String, String)> {
    let root = hive.root();
    let mut out = Vec::new();
    let Ok(key) = winreg::RegKey::predef(root).open_subkey(sub) else {
        return out;
    };
    for name in key.enum_keys().flatten() {
        let Ok(k) = key.open_subkey(&name) else {
            continue;
        };
        let disp: String = match k.get_value("DisplayName") {
            Ok(v) => v,
            Err(_) => continue,
        };
        let sys: u32 = k.get_value("SystemComponent").unwrap_or(0);
        if sys == 1 || disp.trim().is_empty() {
            continue;
        }
        let ver: String = k.get_value("DisplayVersion").unwrap_or_default();
        out.push((disp.trim().to_lowercase(), ver.to_lowercase()));
    }
    out
}

fn programs_count() -> usize {
    let mut seen = std::collections::HashSet::new();
    const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    const UNINSTALL_WOW: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";
    for h in [util::RegHive::Hklm, util::RegHive::Hkcu] {
        for sub in [UNINSTALL, UNINSTALL_WOW] {
            for e in uninstall_count(h, sub) {
                seen.insert(e);
            }
        }
    }
    let mut n = seen.len();
    // Microsoft Store apps (cached for 10 minutes by the caller; this PS call can take a second).
    if let Some(v) = util::run_ps(
        "(Get-AppxPackage -ErrorAction SilentlyContinue | Measure-Object).Count",
        25,
    ) {
        n += v.as_i64().unwrap_or(0).max(0) as usize;
    }
    n
}

fn drivers_count() -> usize {
    let dir = std::path::Path::new(r"C:\Windows\System32\DriverStore\FileRepository");
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter(|e| e.path().is_dir()).count())
        .unwrap_or(0)
}

fn system_drive_free_gb() -> f64 {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let root = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let root_w = crate::win::wide(format!("{root}\\"));
    let mut avail: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            root_w.as_ptr(),
            &mut avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return 0.0;
    }
    (avail as f64 / 1e9 * 10.0).round() / 10.0
}

/// `system.counts`: `{programs, drivers, freeC}`.
pub fn counts() -> Value {
    if let Ok(g) = COUNTS_CACHE.lock() {
        if let Some((t, v)) = g.as_ref() {
            if t.elapsed() < Duration::from_secs(600) {
                return v.clone();
            }
        }
    }
    let v = json!({
        "programs": programs_count(),
        "drivers": drivers_count(),
        "freeC": system_drive_free_gb(),
    });
    if let Ok(mut g) = COUNTS_CACHE.lock() {
        *g = Some((Instant::now(), v.clone()));
    }
    v
}

/// `system.screen_thumb(index=0, width=480)`: a JPEG data URL of what that display shows now.
pub fn screen_thumb(index: i64, width: i64) -> Value {
    let idx = index.max(0);
    let w = width.clamp(120, 960);
    let script = format!(
        r#"$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
try {{
  $s = [System.Windows.Forms.Screen]::AllScreens[{idx}]
  if ($null -eq $s) {{ $s = [System.Windows.Forms.Screen]::PrimaryScreen }}
  $b = $s.Bounds
  $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $g.CopyFromScreen($b.X, $b.Y, 0, 0, $bmp.Size)
  $g.Dispose()
  $tw = {w}
  if ($bmp.Width -gt $tw) {{
    $th = [int]([math]::Max(1, [math]::Round($bmp.Height * $tw / $bmp.Width)))
    $small = New-Object System.Drawing.Bitmap $tw, $th
    $g2 = [System.Drawing.Graphics]::FromImage($small)
    $g2.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g2.DrawImage($bmp, 0, 0, $tw, $th)
    $g2.Dispose(); $bmp.Dispose(); $bmp = $small
  }}
  $ms = New-Object System.IO.MemoryStream
  $enc = [System.Drawing.Imaging.ImageCodecInfo]::GetImageEncoders() | Where-Object {{ $_.MimeType -eq 'image/jpeg' }}
  $ep = New-Object System.Drawing.Imaging.EncoderParameters 1
  $ep.Param[0] = New-Object System.Drawing.Imaging.EncoderParameter ([System.Drawing.Imaging.Encoder]::Quality, [long]70)
  $bmp.Save($ms, $enc, $ep)
  $b64 = [Convert]::ToBase64String($ms.ToArray())
  $bmp.Dispose(); $ms.Dispose()
  [pscustomobject]@{{ data = $b64 }} | ConvertTo-Json -Compress
}} catch {{
  [pscustomobject]@{{ error = $_.Exception.Message }} | ConvertTo-Json -Compress
}}"#
    );
    match util::run_ps(&script, 20) {
        Some(v) => match v.get("data").and_then(Value::as_str) {
            Some(b64) if !b64.is_empty() => json!(format!("data:image/jpeg;base64,{b64}")),
            _ => Value::Null,
        },
        None => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_and_counts_are_real() {
        let c = counts();
        assert!(c["freeC"].as_f64().unwrap_or(0.0) > 0.0);
        assert!(c["programs"].as_u64().unwrap_or(0) > 0);
        assert!(c["drivers"].as_u64().unwrap_or(0) > 0);
    }
}
