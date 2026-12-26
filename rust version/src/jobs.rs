//! Background jobs with progress, logs, cancellation and the `job` event protocol the UI expects.
//!
//! A job message looks like `{id, name, kind: "progress"|"end", state, pct, text, data, log?, result?}`.
//! Workers run on OS threads and push updates to the tao event loop through `EventLoopProxy`.

use crate::UserEvent;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tao::event_loop::EventLoopProxy;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct Running {
    name: String,
    token: Arc<AtomicBool>,
}

fn registry() -> &'static Mutex<HashMap<String, Running>> {
    static RUNNING: OnceLock<Mutex<HashMap<String, Running>>> = OnceLock::new();
    RUNNING.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Jobs still running (`{id, name}`), for `jobs_running` after a page reload.
pub fn running() -> Value {
    let g = registry().lock().unwrap_or_else(|e| e.into_inner());
    let mut items: Vec<(u64, String, String)> = g
        .iter()
        .map(|(id, r)| {
            let n = id.trim_start_matches('j').parse::<u64>().unwrap_or(0);
            (n, id.clone(), r.name.clone())
        })
        .collect();
    items.sort_by_key(|x| x.0);
    Value::Array(
        items
            .into_iter()
            .map(|(_, id, name)| json!({ "id": id, "name": name }))
            .collect(),
    )
}

/// Ask a running job to stop (`job_cancel`). Returns true when the job exists.
pub fn cancel(id: &str) -> bool {
    let g = registry().lock().unwrap_or_else(|e| e.into_inner());
    match g.get(id) {
        Some(r) => {
            r.token.store(true, Ordering::SeqCst);
            true
        }
        None => false,
    }
}

#[derive(Debug)]
pub enum JobError {
    Cancelled,
    Failed(String),
}

impl From<String> for JobError {
    fn from(s: String) -> Self {
        JobError::Failed(s)
    }
}

impl From<&str> for JobError {
    fn from(s: &str) -> Self {
        JobError::Failed(s.to_string())
    }
}

pub struct Job {
    pub id: String,
    pub name: String,
    proxy: EventLoopProxy<UserEvent>,
    cancelled: Arc<AtomicBool>,
    pct: f64,
    text: String,
    data: Map<String, Value>,
    logs: Mutex<Vec<String>>,
    last_sent: Instant,
}

impl Job {
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Cancel state of this job as a shared flag (for worker threads that only need to stop).
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    pub fn check(&self) -> Result<(), JobError> {
        if self.cancelled() {
            Err(JobError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Update progress (`pct` is 0..1) and merge extra data fields. Sends at most every 100 ms
    /// unless `force` is set (or the job reached 100 %).
    pub fn progress(&mut self, pct: Option<f64>, text: Option<&str>, data: Value, force: bool) {
        if let Some(p) = pct {
            self.pct = p.clamp(0.0, 1.0);
        }
        if let Some(t) = text {
            self.text = t.to_string();
        }
        if let Value::Object(map) = data {
            for (k, v) in map {
                // `null` means "not measured in this update": keep the last real value only for
                // keys the UI treats as sticky (perThread is explicitly cleared with null).
                if v.is_null() && k == "perThread" {
                    self.data.insert(k, Value::Null);
                } else if v.is_null() {
                    self.data.insert(k, Value::Null);
                } else {
                    self.data.insert(k, v);
                }
            }
        }
        let now = Instant::now();
        if force
            || now.duration_since(self.last_sent) >= Duration::from_millis(100)
            || self.pct >= 1.0
        {
            self.last_sent = now;
            self.send_progress();
        }
    }

    #[allow(dead_code)]
    pub fn log(&mut self, line: impl Into<String>) {
        if let Ok(mut logs) = self.logs.lock() {
            logs.push(line.into().trim_end_matches(['\r', '\n']).to_string());
        }
        let now = Instant::now();
        if now.duration_since(self.last_sent) >= Duration::from_millis(100) {
            self.last_sent = now;
            self.send_progress();
        }
    }

    fn send_progress(&self) {
        let logs: Vec<String> = self
            .logs
            .lock()
            .map(|mut l| std::mem::take(&mut *l))
            .unwrap_or_default();
        let mut msg = json!({
            "id": self.id,
            "name": self.name,
            "kind": "progress",
            "state": "running",
            "pct": self.pct,
            "text": self.text,
            "data": Value::Object(self.data.clone()),
        });
        if !logs.is_empty() {
            msg["log"] = json!(logs);
        }
        let script = format!(
            "window.SH && window.SH.emit && window.SH.emit('job', {});",
            msg
        );
        let _ = self.proxy.send_event(UserEvent::Eval(script));
    }

    fn new(
        id: String,
        name: String,
        proxy: EventLoopProxy<UserEvent>,
        cancelled: Arc<AtomicBool>,
    ) -> Self {
        Job {
            id,
            name,
            proxy,
            cancelled,
            pct: 0.0,
            text: String::new(),
            data: Map::new(),
            logs: Mutex::new(Vec::new()),
            last_sent: Instant::now() - Duration::from_secs(1),
        }
    }

    fn finish(&mut self, state: &str, result: Value) {
        if state == "done" {
            self.pct = 1.0;
        }
        let logs: Vec<String> = self
            .logs
            .lock()
            .map(|mut l| std::mem::take(&mut *l))
            .unwrap_or_default();
        let mut msg = json!({
            "id": self.id,
            "name": self.name,
            "kind": "end",
            "state": state,
            "pct": self.pct,
            "text": self.text,
            "data": Value::Object(self.data.clone()),
            "result": result,
        });
        if !logs.is_empty() {
            msg["log"] = json!(logs);
        }
        let script = format!(
            "window.SH && window.SH.emit && window.SH.emit('job', {});",
            msg
        );
        let _ = self.proxy.send_event(UserEvent::Eval(script));
    }
}

/// Start a job on a background thread. The closure receives a `&mut Job`; its `Ok` value is
/// delivered as the job result, `Err(JobError::Cancelled)` ends the job as cancelled and any
/// failure (or panic) ends it as an error carrying the message.
pub fn spawn<F>(proxy: EventLoopProxy<UserEvent>, name: &str, f: F) -> String
where
    F: FnOnce(&mut Job) -> Result<Value, JobError> + Send + 'static,
{
    let id = format!("j{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
    let cancelled = Arc::new(AtomicBool::new(false));
    {
        let mut g = registry().lock().unwrap_or_else(|e| e.into_inner());
        g.insert(
            id.clone(),
            Running {
                name: name.to_string(),
                token: cancelled.clone(),
            },
        );
    }
    let job_cancel = cancelled.clone();
    let job_id = id.clone();
    let job_name = name.to_string();
    let reg_id = id.clone();
    let spawn_result = std::thread::Builder::new()
        .name(format!("job-{name}"))
        .spawn(move || {
            let mut job = Job::new(job_id, job_name, proxy, job_cancel);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut job)));
            match outcome {
                Ok(Ok(result)) => job.finish("done", result),
                Ok(Err(JobError::Cancelled)) => job.finish("cancelled", Value::Null),
                Ok(Err(JobError::Failed(msg))) => job.finish("error", json!({ "error": msg })),
                Err(payload) => {
                    let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                        (*s).to_string()
                    } else if let Some(s) = payload.downcast_ref::<String>() {
                        s.clone()
                    } else {
                        "the task panicked".to_string()
                    };
                    job.finish("error", json!({ "error": msg }));
                }
            }
            registry()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&reg_id);
        });
    if spawn_result.is_err() {
        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_unknown_job_is_false() {
        assert!(!cancel("j-does-not-exist"));
    }

    #[test]
    fn progress_merges_data_and_clamps_pct() {
        // Construct a Job without running an event loop: messages are queued, never processed.
        use tao::platform::windows::EventLoopBuilderExtWindows;
        let el = tao::event_loop::EventLoopBuilder::<UserEvent>::with_user_event()
            .with_any_thread(true)
            .build();
        let proxy = el.create_proxy();
        let mut job = Job::new(
            "j1".into(),
            "test.job".into(),
            proxy,
            Arc::new(AtomicBool::new(false)),
        );
        job.progress(Some(1.7), Some("hello"), json!({"a": 1, "b": 2}), true);
        assert_eq!(job.pct, 1.0);
        assert_eq!(job.data["a"], 1);
        job.progress(Some(-0.5), None, json!({"b": 3}), true);
        assert_eq!(job.pct, 0.0);
        assert_eq!(job.data["a"], 1);
        assert_eq!(job.data["b"], 3);
    }
}
