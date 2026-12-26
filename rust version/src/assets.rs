use include_dir::{include_dir, Dir};
use std::borrow::Cow;

static UI: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/assets/ui");

fn mime(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        "map" => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn pct_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Extract the requested UI path from a custom-protocol URI.
pub fn path_from_uri(uri: &str) -> String {
    let mut rest = uri;
    for prefix in [
        "sh://localhost",
        "http://sh.localhost",
        "https://sh.localhost",
    ] {
        if let Some(r) = rest.strip_prefix(prefix) {
            rest = r;
            break;
        }
    }
    // also tolerate plain "sh://"
    if let Some(r) = rest.strip_prefix("sh://") {
        // drop host if any
        rest = r.find('/').map(|i| &r[i..]).unwrap_or("/");
    }
    let path = rest.split(['?', '#']).next().unwrap_or("/");
    let mut path = pct_decode(path);
    if path.is_empty() || path == "/" {
        path = "/index.html".to_string();
    }
    // normalize slashes and block traversal
    let clean: Vec<&str> = path
        .split('/')
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .collect();
    if clean.is_empty() {
        "index.html".to_string()
    } else {
        clean.join("/")
    }
}

pub fn get(path: &str) -> Option<&'static [u8]> {
    UI.get_file(path).map(|f| f.contents())
}

/// Every embedded file under `prefix` (relative path and bytes). Used for the engine's translation tables.
pub fn files_under(prefix: &str) -> Vec<(String, &'static [u8])> {
    let mut out = Vec::new();
    let Some(dir) = UI.get_dir(prefix) else {
        return out;
    };
    fn walk(dir: &'static Dir<'static>, out: &mut Vec<(String, &'static [u8])>) {
        for f in dir.files() {
            out.push((f.path().to_string_lossy().replace('\\', "/"), f.contents()));
        }
        for d in dir.dirs() {
            walk(d, out);
        }
    }
    walk(dir, &mut out);
    out
}

pub fn response_for(uri: &str) -> (u16, &'static str, Vec<u8>) {
    let path = path_from_uri(uri);
    if let Some(bytes) = get(&path) {
        return (200, mime(&path), bytes.to_vec());
    }
    // SPA/file fallback: if it looks like a directory, try index.html
    let index = format!("{}/index.html", path.trim_end_matches('/'));
    if let Some(bytes) = get(&index) {
        return (200, "text/html; charset=utf-8", bytes.to_vec());
    }
    (
        404,
        "text/plain; charset=utf-8",
        format!("Not found: {path}").into_bytes(),
    )
}

pub fn http_response(uri: &str) -> wry::http::Response<Cow<'static, [u8]>> {
    let (status, mime, body) = response_for(uri);
    wry::http::Response::builder()
        .status(status)
        .header("Content-Type", mime)
        .header("Access-Control-Allow-Origin", "*")
        .header("Cache-Control", "no-cache")
        .body(Cow::Owned(body))
        .unwrap_or_else(|_| {
            wry::http::Response::builder()
                .status(500)
                .header("Content-Type", "text/plain; charset=utf-8")
                .body(Cow::Borrowed(b"internal error".as_slice()))
                .unwrap()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_root_to_index() {
        assert_eq!(path_from_uri("sh://localhost/"), "index.html");
        assert_eq!(path_from_uri("sh://localhost"), "index.html");
        assert_eq!(path_from_uri("http://sh.localhost/"), "index.html");
    }

    #[test]
    fn decodes_and_sanitizes_paths() {
        assert_eq!(path_from_uri("sh://localhost/js/core.js?v=1"), "js/core.js");
        assert_eq!(path_from_uri("sh://localhost/css%2Fapp.css"), "css/app.css");
        assert_eq!(path_from_uri("sh://localhost/../secret.txt"), "secret.txt");
        // traversal segments are dropped (never resolved upward)
        assert_eq!(path_from_uri("sh://localhost/a/../../b.png"), "a/b.png");
    }

    #[test]
    fn serves_embedded_index() {
        let (status, mime, body) = response_for("sh://localhost/index.html");
        assert_eq!(status, 200);
        assert!(mime.contains("html"));
        assert!(body.len() > 1000);
    }

    #[test]
    fn missing_file_is_404() {
        let (status, _, _) = response_for("sh://localhost/nope.txt");
        assert_eq!(status, 404);
    }
}
