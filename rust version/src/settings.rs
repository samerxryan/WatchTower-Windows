//! Persistent settings and data locations.
//!
//! Settings live in `%APPDATA%\WatchTower\settings.json`, matching the original Python build.
//! The UI sends partial patches through `settings_set`; the backend merges them and keeps
//! every unknown key intact so newer UI settings never get dropped by an older backend.

use serde_json::{Map, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// `%APPDATA%\WatchTower`, or a directory next to the executable when `WATCHTOWER_DATA` is set.
pub fn data_dir() -> PathBuf {
    if let Ok(p) = std::env::var("WATCHTOWER_DATA") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir());
    base.join("WatchTower")
}

pub fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn ensure_data_dir() -> std::io::Result<PathBuf> {
    let d = data_dir();
    fs::create_dir_all(&d)?;
    Ok(d)
}

/// An empty object means "no saved settings yet"; the UI fills in its own defaults.
pub fn load() -> Map<String, Value> {
    load_at(&settings_path())
}

/// Write JSON atomically: write a sibling temp file, then rename over the target.
pub fn write_json_atomic(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(serde_json::to_string_pretty(value)?.as_bytes())?;
    f.sync_all().ok();
    drop(f);
    if path.exists() {
        // Windows rename fails when the destination exists; remove it first (same folder, same volume).
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)
}

pub fn save(map: &Map<String, Value>) -> std::io::Result<()> {
    write_json_atomic(&settings_path(), &Value::Object(map.clone()))
}

fn load_at(path: &Path) -> Map<String, Value> {
    let Ok(text) = fs::read_to_string(path) else {
        return Map::new();
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn save_at(path: &Path, map: &Map<String, Value>) -> std::io::Result<()> {
    write_json_atomic(path, &Value::Object(map.clone()))
}

/// Merge a partial patch into saved settings. Keys that could poison a JavaScript object
/// prototype are dropped; everything else (including newer UI keys) is preserved.
pub fn apply_patch(saved: &mut Map<String, Value>, patch: &Value) {
    if let Value::Object(obj) = patch {
        for (k, v) in obj {
            if matches!(k.as_str(), "__proto__" | "constructor" | "prototype") {
                continue;
            }
            saved.insert(k.clone(), v.clone());
        }
    }
}

/// Merge a partial patch into the saved settings and persist the result.
pub fn merge_patch(patch: &Value) -> Map<String, Value> {
    let mut saved = load();
    apply_patch(&mut saved, patch);
    let _ = save(&saved);
    saved
}

pub fn reset() {
    let _ = fs::remove_file(settings_path());
}

/// Write the current settings to `path` (the UI's "Export settings").
pub fn export_to(path: &Path) -> std::io::Result<bool> {
    let saved = load();
    write_json_atomic(path, &Value::Object(saved))?;
    Ok(true)
}

/// Parse a settings file: only a JSON object is accepted.
fn parse_settings(path: &Path) -> Option<Map<String, Value>> {
    let text = fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Value>(&text).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn import_into(src: &Path, dest: &Path) -> Option<Map<String, Value>> {
    let map = parse_settings(src)?;
    save_at(dest, &map).ok()?;
    Some(map)
}

/// Import a JSON object; returns the loaded map when the file is valid, `None` otherwise.
pub fn import_from(path: &Path) -> Option<Map<String, Value>> {
    import_into(path, &settings_path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn atomic_json_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("settings.json");
        write_json_atomic(&path, &json!({"theme": "deep", "starCount": 400})).unwrap();
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed["theme"], "deep");
        assert_eq!(parsed["starCount"], 400);
        write_json_atomic(&path, &json!({"theme": "dusk"})).unwrap();
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed["theme"], "dusk");
    }

    #[test]
    fn import_rejects_non_object_and_writes_object() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("import.json");
        let dest = dir.path().join("settings.json");
        fs::write(&src, "[1,2,3]").unwrap();
        assert!(import_into(&src, &dest).is_none());
        assert!(!dest.exists());
        fs::write(&src, "{\"a\":1}").unwrap();
        let loaded = import_into(&src, &dest).unwrap();
        assert_eq!(loaded["a"], 1);
        assert_eq!(load_at(&dest)["a"], 1);
    }

    #[test]
    fn patch_merges_and_keeps_unknown_keys() {
        let mut saved = Map::new();
        saved.insert("theme".into(), json!("deep"));
        apply_patch(
            &mut saved,
            &json!({"theme": "dusk", "newKey": [1, 2], "__proto__": {"x": 1}}),
        );
        assert_eq!(saved["theme"], "dusk");
        assert_eq!(saved["newKey"], json!([1, 2]));
        assert!(!saved.contains_key("__proto__"));
    }

    #[test]
    fn missing_or_damaged_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        assert!(load_at(&p).is_empty());
        fs::write(&p, "{not json").unwrap();
        assert!(load_at(&p).is_empty());
        fs::write(&p, "[1]").unwrap();
        assert!(load_at(&p).is_empty());
    }

    #[test]
    fn save_at_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        let mut m = Map::new();
        m.insert("language".into(), json!("en"));
        save_at(&p, &m).unwrap();
        assert_eq!(load_at(&p)["language"], "en");
    }
}
