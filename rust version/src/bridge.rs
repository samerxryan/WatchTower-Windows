//! JavaScript <-> Rust bridge.
//!
//! The original UI talks to Python via `window.pywebview.api.<method>(...args)` (pywebview).
//! We recreate that surface: an init script installs a Proxy that posts JSON calls over the
//! WebView2 IPC channel, and Rust answers by evaluating `window.__shBridge.resolve(...)`.

use serde_json::Value;

pub const INIT_SCRIPT: &str = r#"(function(){
  if (window.__shBridge) return;
  const pending = new Map();
  let seq = 0;
  function post(msg){
    const payload = JSON.stringify(msg);
    if (window.chrome && window.chrome.webview && window.chrome.webview.postMessage) {
      window.chrome.webview.postMessage(payload);
    } else if (window.ipc && window.ipc.postMessage) {
      window.ipc.postMessage(payload);
    }
  }
  window.__shBridge = {
    resolve(id, ok, payloadJson){
      const p = pending.get(String(id));
      if (!p) return;
      pending.delete(String(id));
      let v = payloadJson;
      try { v = JSON.parse(payloadJson); } catch (_) {}
      if (ok) p.resolve(v);
      else {
        const msg = (v && typeof v === 'object' && v.error) ? v.error : (typeof v === 'string' ? v : 'error');
        p.reject(new Error(String(msg)));
      }
    },
    emit(name, data){
      try {
        if (window.SH && typeof window.SH.emit === 'function') window.SH.emit(name, data);
      } catch (e) { console.error(e); }
    },
    pushTelemetry(sample){
      try {
        if (window.SH && window.SH.tele && typeof window.SH.tele.push === 'function') window.SH.tele.push(sample);
      } catch (e) { console.error(e); }
    }
  };
  const api = new Proxy({}, {
    get(_, name){
      if (name === '__is_sh_bridge') return true;
      if (name === 'then') return undefined;
      return (...args) => new Promise((resolve, reject) => {
        const id = String(++seq);
        pending.set(id, {resolve, reject});
        try { post({type:'call', id, method:String(name), args}); }
        catch (e) { pending.delete(id); reject(e); }
      });
    }
  });
  window.pywebview = window.pywebview || {};
  window.pywebview.api = api;
  window.dispatchEvent(new Event('pywebviewready'));
})();"#;

#[derive(Debug, Clone)]
pub struct Call {
    pub id: String,
    pub method: String,
    pub args: Vec<Value>,
}

pub fn parse_call(text: &str) -> Option<Call> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v.get("type").and_then(Value::as_str) != Some("call") {
        return None;
    }
    let id = v.get("id")?.as_str()?.to_string();
    let method = v.get("method")?.as_str()?.to_string();
    let args = match v.get("args") {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    Some(Call { id, method, args })
}

fn js_string_literal(s: &str) -> String {
    // JSON string literal is a valid JS string literal, but U+2028/U+2029 are line
    // separators in JS and must not appear raw inside a string literal.
    let mut out = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
    if out.contains('\u{2028}') || out.contains('\u{2029}') {
        out = out
            .replace('\u{2028}', "\\u{2028}")
            .replace('\u{2029}', "\\u{2029}");
    }
    out
}

pub fn resolve_script(id: &str, ok: bool, payload: &Value) -> String {
    let payload_json = serde_json::to_string(payload).unwrap_or_else(|_| "null".to_string());
    format!(
        "window.__shBridge&&window.__shBridge.resolve({},{},{});",
        js_string_literal(id),
        if ok { "true" } else { "false" },
        js_string_literal(&payload_json)
    )
}

pub fn emit_script(name: &str, data: &Value) -> String {
    format!(
        "window.__shBridge&&window.__shBridge.emit({},{});",
        js_string_literal(name),
        serde_json::to_string(data).unwrap_or_else(|_| "null".to_string())
    )
}

pub fn telemetry_script(sample: &Value) -> String {
    format!(
        "window.__shBridge&&window.__shBridge.pushTelemetry({});",
        serde_json::to_string(sample).unwrap_or_else(|_| "null".to_string())
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_call() {
        let c = parse_call(
            r#"{"type":"call","id":"7","method":"engine","args":["system","health",[]]}"#,
        )
        .unwrap();
        assert_eq!(c.id, "7");
        assert_eq!(c.method, "engine");
        assert_eq!(c.args.len(), 3);
        assert!(parse_call(r#"{"type":"nope"}"#).is_none());
    }

    #[test]
    fn resolve_script_escapes_payload() {
        let s = resolve_script(
            "a\"b",
            true,
            &json!({"ok": true, "text": "x</script>\n\u{2028}\u{2029}"}),
        );
        assert!(s.contains("window.__shBridge"));
        assert!(s.contains("\\n"));
        // Raw JS line separators must not appear.
        assert!(!s.contains('\u{2028}'));
        assert!(!s.contains('\u{2029}'));
    }

    #[test]
    fn emit_script_is_valid_shape() {
        let s = emit_script("job", &json!({"id":"j1","kind":"end","state":"done"}));
        assert!(s.starts_with("window.__shBridge&&window.__shBridge.emit("));
    }
}
