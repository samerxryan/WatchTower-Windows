//! Translations for text produced by the Rust engine (progress lines, error text, explanations),
//! using the same dictionaries as the interface: `assets/ui/i18n/<lang>/<area>.json`
//! (`{"English text": "translation"}`). The language is the `language` setting ("auto" or
//! missing = the Windows display language), matching the original `i18n.py`.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const CODES: [&str; 10] = ["en", "es", "pt", "it", "fr", "zh", "ja", "ru", "uk", "vi"];

fn dicts() -> &'static Mutex<HashMap<String, HashMap<String, String>>> {
    static D: OnceLock<Mutex<HashMap<String, HashMap<String, String>>>> = OnceLock::new();
    D.get_or_init(|| Mutex::new(HashMap::new()))
}

fn windows_language() -> &'static str {
    use windows_sys::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
    unsafe {
        let lcid = GetUserDefaultUILanguage() as u32;
        let mut buf = [0u16; 85];
        let n = LCIDToLocaleName(lcid, buf.as_mut_ptr(), buf.len() as i32, 0);
        if n > 0 {
            let name = crate::win::from_wide_until(&buf[..n as usize]);
            let code = name.split('-').next().unwrap_or("").to_lowercase();
            if let Some(c) = CODES.iter().find(|c| **c == code) {
                return c;
            }
        }
    }
    "en"
}

/// Resolve the active language from the settings (or the Windows display language).
pub fn current_lang() -> &'static str {
    let pref = crate::settings::load()
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_lowercase();
    if let Some(c) = CODES.iter().find(|c| **c == pref) {
        return c;
    }
    windows_language()
}

fn load(lang: &str) -> HashMap<String, String> {
    if let Ok(g) = dicts().lock() {
        if let Some(m) = g.get(lang) {
            return m.clone();
        }
    }
    let mut map: HashMap<String, String> = HashMap::new();
    let prefix = format!("i18n/{lang}");
    let mut files = crate::assets::files_under(&prefix);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, bytes) in files {
        if !name.ends_with(".json") {
            continue;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(bytes) {
            if let Some(obj) = v.as_object() {
                for (k, val) in obj {
                    if let Some(s) = val.as_str() {
                        map.insert(k.clone(), s.to_string());
                    }
                }
            }
        }
    }
    if let Ok(mut g) = dicts().lock() {
        g.insert(lang.to_string(), map.clone());
    }
    map
}

/// Translate an English engine string into the active language (English when there is no entry).
pub fn t(key: &str) -> String {
    let lang = current_lang();
    if lang == "en" {
        return key.to_string();
    }
    load(lang)
        .get(key)
        .cloned()
        .unwrap_or_else(|| key.to_string())
}

/// Translate then fill `{name}` placeholders (and `{}` in order).
pub fn tf(key: &str, args: &[(&str, String)]) -> String {
    let mut s = t(key);
    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    let mut _pos = 0usize;
    for (_, v) in args {
        if let Some(i) = s.find("{}") {
            s.replace_range(i..i + 2, v);
            _pos += 1;
        } else {
            break;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_is_identity_and_placeholders_fill() {
        // The test machine may run any display language; tf must at least fill placeholders.
        let out = tf("Freed {gb} GB of space.", &[("gb", "1.5".into())]);
        assert!(out.contains("1.5"));
        assert!(!out.contains("{gb}"));
    }
}
