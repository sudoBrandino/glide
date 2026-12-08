//! Client audit events (docs/ENTERPRISE.md §9), batched to `POST /v1/audit` (≤ 100 events and
//! ≤ 256 KiB per batch, §12): files sent / received (counts, bytes, names unless the org turned
//! `audit_file_names` off), clipboard transfers (direction, kind, size, never contents), a session
//! ended by the local user, and client errors.

use super::api::{audit_type, AuditBatch, AuditEvent};
use super::client::{CloudClient, CloudError};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const BATCH_EVENTS: usize = 100;
pub const BATCH_BYTES: usize = 256 << 10;
/// Events kept while the cloud is unreachable (oldest dropped first).
pub const QUEUE_MAX: usize = 1000;
/// File names reported per event.
const MAX_NAMES: usize = 50;

#[derive(Default)]
struct Queue {
    events: VecDeque<AuditEvent>,
    /// Batches taken but not yet sent or put back, plus flush threads `flush_bounded` started
    /// that haven't finished: while nonzero, "the queue is empty" doesn't mean "all sent".
    in_flight: usize,
}

pub struct AuditQueue {
    q: Mutex<Queue>,
    /// Notified whenever `in_flight` drops.
    settled: Condvar,
    /// The org's `audit_file_names`.
    file_names: AtomicBool,
}

impl Default for AuditQueue {
    fn default() -> Self {
        AuditQueue { q: Mutex::new(Queue::default()), settled: Condvar::new(), file_names: AtomicBool::new(true) }
    }
}

fn now() -> String {
    crate::config::rfc3339_utc(std::time::SystemTime::now())
}

fn event(kind: &str, session_id: Option<&str>, detail: serde_json::Value) -> AuditEvent {
    AuditEvent { kind: kind.into(), ts: now(), session_id: session_id.map(str::to_string), detail }
}

impl AuditQueue {
    pub fn set_file_names(&self, on: bool) {
        self.file_names.store(on, Ordering::SeqCst);
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.q.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn push(&self, e: AuditEvent) {
        let q = &mut self.lock().events;
        if q.len() >= QUEUE_MAX {
            q.pop_front();
        }
        q.push_back(e);
    }

    pub fn len(&self) -> usize {
        self.lock().events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `session.file_sent` (sent) or `session.file_received`.
    pub fn files(&self, session_id: &str, sent: bool, count: u32, bytes: u64, names: &[String]) {
        let mut d = json!({ "count": count, "bytes": bytes });
        if self.file_names.load(Ordering::SeqCst) && !names.is_empty() {
            d["names"] = json!(names.iter().take(MAX_NAMES).map(|n| n.chars().take(255).collect::<String>()).collect::<Vec<_>>());
        }
        self.push(event(if sent { audit_type::FILE_SENT } else { audit_type::FILE_RECEIVED }, Some(session_id), d));
    }

    /// `session.clipboard`: `to_host` = viewer → host; `image` = PNG, else text. Never contents.
    pub fn clipboard(&self, session_id: &str, to_host: bool, image: bool, bytes: usize) {
        let d = json!({ "direction": if to_host { "to_host" } else { "to_viewer" }, "kind": if image { "image" } else { "text" }, "bytes": bytes });
        self.push(event(audit_type::CLIPBOARD, Some(session_id), d));
    }

    /// `session.local_end`: `host_user` = ended at the host, else at the viewer.
    pub fn local_end(&self, session_id: &str, host_user: bool) {
        self.push(event(audit_type::LOCAL_END, Some(session_id), json!({ "by": if host_user { "host_user" } else { "viewer_user" } })));
    }

    pub fn client_error(&self, session_id: Option<&str>, code: &str, message: &str) {
        self.push(event(audit_type::CLIENT_ERROR, session_id, json!({ "code": code, "message": message.chars().take(500).collect::<String>() })));
    }

    /// Takes the next batch (≤ `BATCH_EVENTS`, ≤ `BATCH_BYTES` serialized).
    pub fn take_batch(&self) -> Vec<AuditEvent> {
        Self::batch_from(&mut self.lock().events)
    }

    fn batch_from(q: &mut VecDeque<AuditEvent>) -> Vec<AuditEvent> {
        let mut out = Vec::new();
        let mut size = 16; // {"events":[]}
        while let Some(e) = q.front() {
            let n = serde_json::to_vec(e).map(|v| v.len() + 1).unwrap_or(usize::MAX);
            if n > BATCH_BYTES {
                q.pop_front(); // can't ever be sent
                continue;
            }
            if out.len() >= BATCH_EVENTS || size + n > BATCH_BYTES {
                break;
            }
            size += n;
            out.push(q.pop_front().unwrap());
        }
        out
    }

    /// The next batch, counted in flight in the same step (so a waiter never sees it neither
    /// queued nor in flight).
    fn take_in_flight(&self) -> Vec<AuditEvent> {
        let mut q = self.lock();
        let b = Self::batch_from(&mut q.events);
        if !b.is_empty() {
            q.in_flight += 1;
        }
        b
    }

    /// A taken batch is done: sent or dropped (`back` empty) or put back in front.
    fn settle(&self, back: Vec<AuditEvent>) {
        let mut q = self.lock();
        for e in back.into_iter().rev() {
            if q.events.len() >= QUEUE_MAX {
                break;
            }
            q.events.push_front(e);
        }
        q.in_flight -= 1;
        drop(q);
        self.settled.notify_all();
    }

    /// Quitting: send what is queued (on another thread) and wait, at most `wait`, until nothing
    /// is queued or in flight: also a batch the periodic flusher took just before (a
    /// `session.local_end` in an unfinished POST would otherwise be cut off by the exit). True
    /// when everything was sent in time; false once it can't be (the network is down: no
    /// sender left and events still queued) or the time is up.
    pub fn flush_bounded(self: &Arc<Self>, client: &CloudClient, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let mut q = self.lock();
        if !q.events.is_empty() {
            q.in_flight += 1; // this flush thread, until it ends
            let (me, c) = (self.clone(), client.clone());
            std::thread::spawn(move || {
                let _ = me.flush(&c);
                let mut q = me.lock();
                q.in_flight -= 1;
                drop(q);
                me.settled.notify_all();
            });
        }
        loop {
            if q.in_flight == 0 {
                return q.events.is_empty();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            q = self.settled.wait_timeout(q, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// Sends everything queued. On a transport or server error the batch goes back (sent later);
    /// a 4xx (other than 401/429) drops it, since resending the same batch would fail again.
    pub fn flush(&self, client: &CloudClient) -> Result<usize, CloudError> {
        let mut sent = 0;
        loop {
            let batch = self.take_in_flight();
            if batch.is_empty() {
                return Ok(sent);
            }
            let n = batch.len();
            // Settled even if the send panics, so a waiter isn't held until its deadline.
            struct Guard<'a>(&'a AuditQueue, Option<Vec<AuditEvent>>);
            impl Drop for Guard<'_> {
                fn drop(&mut self) {
                    self.0.settle(self.1.take().unwrap_or_default());
                }
            }
            let mut g = Guard(self, Some(batch));
            let body = AuditBatch { events: g.1.clone().unwrap_or_default() };
            match client.audit(&body) {
                Ok(()) => {
                    g.1 = None;
                    sent += n;
                }
                Err(e @ CloudError::Api { status, .. }) if (400..500).contains(&status) && status != 401 && status != 429 => {
                    g.1 = None;
                    crate::host::log(&format!("cloud audit: dropped {n} events the cloud refused: {e}"));
                }
                Err(e) => return Err(e), // the guard puts the batch back
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::client::fake::FakeHttp;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn event_shapes() {
        let q = AuditQueue::default();
        q.files("ses_1", true, 2, 300, &["a.txt".into(), "b.txt".into()]);
        q.set_file_names(false);
        q.files("ses_1", false, 1, 5, &["secret.pdf".into()]);
        q.clipboard("ses_1", true, false, 12);
        q.local_end("ses_1", false);
        q.client_error(None, "relay", "boom");
        let b = q.take_batch();
        let v = serde_json::to_value(&b).unwrap();
        assert_eq!(v[0]["type"], "session.file_sent");
        assert_eq!(v[0]["detail"], json!({"count":2,"bytes":300,"names":["a.txt","b.txt"]}));
        assert_eq!(v[1]["type"], "session.file_received");
        assert_eq!(v[1]["detail"], json!({"count":1,"bytes":5}), "audit_file_names off: no names");
        assert_eq!(v[2]["detail"], json!({"direction":"to_host","kind":"text","bytes":12}));
        assert_eq!(v[3]["detail"], json!({"by":"viewer_user"}));
        assert_eq!(v[4]["type"], "client.error");
        assert!(v[4].get("session_id").is_none());
        assert_eq!(v[0]["session_id"], "ses_1");
        assert!(crate::connections::parse_rfc3339(v[0]["ts"].as_str().unwrap()).is_some());
    }

    #[test]
    fn batching_limits() {
        let q = AuditQueue::default();
        for _ in 0..250 {
            q.local_end("ses_1", true);
        }
        assert_eq!(q.take_batch().len(), BATCH_EVENTS);
        assert_eq!(q.take_batch().len(), BATCH_EVENTS);
        assert_eq!(q.take_batch().len(), 50);
        assert!(q.take_batch().is_empty());
        // Big events: the byte limit cuts the batch.
        let big = "x".repeat(400);
        for _ in 0..100 {
            q.client_error(None, &big, &big);
        }
        let b = q.take_batch();
        assert!(serde_json::to_vec(&AuditBatch { events: b.clone() }).unwrap().len() <= BATCH_BYTES);
        // Bounded while offline.
        let q = AuditQueue::default();
        for _ in 0..QUEUE_MAX + 10 {
            q.local_end("s", true);
        }
        assert_eq!(q.len(), QUEUE_MAX);
    }

    #[test]
    fn flush_bounded_sends_or_gives_up_in_time() {
        let http = Arc::new(FakeHttp::default());
        let c = CloudClient::new("https://c.example.com", http.clone()).with_device("gd_x");
        let q = Arc::new(AuditQueue::default());
        assert!(q.flush_bounded(&c, Duration::from_millis(10)), "nothing queued");
        q.local_end("ses_1", true);
        http.on("POST /v1/audit", 202, "");
        assert!(q.flush_bounded(&c, Duration::from_secs(5)));
        assert!(q.is_empty());
        assert_eq!(http.count("POST /v1/audit"), 1);
    }

    /// A batch the periodic flusher took (the queue looks empty) is waited for, within the bound.
    #[test]
    fn flush_bounded_waits_for_a_batch_in_flight() {
        let http = Arc::new(FakeHttp::default());
        let c = CloudClient::new("https://c.example.com", http.clone()).with_device("gd_x");
        let q = Arc::new(AuditQueue::default());
        http.on("POST /v1/audit", 202, "");
        let gate = http.hold("POST /v1/audit");
        q.local_end("ses_1", true);
        let (q2, c2) = (q.clone(), c.clone());
        let periodic = std::thread::spawn(move || q2.flush(&c2).unwrap());
        while http.count("POST /v1/audit") == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(q.is_empty(), "taken: nothing queued, one batch in flight");
        // The POST is held at the gate: the bounded flush must wait for it, not report "sent"
        // because the queue looks empty.
        let (q3, c3) = (q.clone(), c.clone());
        let waiter = std::thread::spawn(move || q3.flush_bounded(&c3, Duration::from_secs(60)));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiter.is_finished(), "returned while the batch was still in flight");
        gate.release();
        assert!(waiter.join().unwrap(), "true once the batch in flight was sent");
        assert_eq!(http.completed("POST /v1/audit"), 1);
        assert_eq!(periodic.join().unwrap(), 1);
        // A POST that doesn't answer within the bound (held until released): false at the
        // deadline; only the bound can end this wait.
        let gate = http.hold("POST /v1/audit");
        q.local_end("ses_2", true);
        let t = Instant::now();
        assert!(!q.flush_bounded(&c, Duration::from_millis(200)));
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
        assert_eq!(http.completed("POST /v1/audit"), 1, "returned before the second POST answered");
        gate.release();
    }

    /// The network is down: false as soon as the send failed, the events stay queued.
    #[test]
    fn flush_bounded_gives_up_when_the_send_fails() {
        let http = Arc::new(FakeHttp::default()); // no route: a transport error
        let c = CloudClient::new("https://c.example.com", http.clone()).with_device("gd_x");
        let q = Arc::new(AuditQueue::default());
        q.local_end("ses_1", true);
        let t = Instant::now();
        assert!(!q.flush_bounded(&c, Duration::from_secs(30)));
        assert!(t.elapsed() < Duration::from_secs(15), "as soon as the send failed, not at the bound: {:?}", t.elapsed());
        assert_eq!(q.len(), 1, "kept for later");
    }

    #[test]
    fn flush_requeues_on_failure() {
        let http = Arc::new(FakeHttp::default());
        let c = CloudClient::new("https://c.example.com", http.clone()).with_device("gd_x");
        let q = AuditQueue::default();
        for _ in 0..150 {
            q.local_end("s", true);
        }
        http.on("POST /v1/audit", 503, "");
        assert!(q.flush(&c).is_err());
        assert_eq!(q.len(), 150, "kept for later");
        http.routes.lock().unwrap().clear();
        http.on("POST /v1/audit", 202, "");
        assert_eq!(q.flush(&c), Ok(150));
        assert!(q.is_empty());
        assert_eq!(http.count("POST /v1/audit"), 3);
        let body: serde_json::Value = serde_json::from_slice(http.requests.lock().unwrap()[1].body.as_ref().unwrap()).unwrap();
        assert_eq!(body["events"].as_array().unwrap().len(), 100);
    }

    #[test]
    fn flush_drops_batches_refused_with_4xx_but_keeps_401_and_429() {
        // 400 / 403 / 404 / 413 / 422: dropped (resending the same batch would fail again).
        for status in [400, 403, 404, 413, 422] {
            let http = Arc::new(FakeHttp::default());
            let c = CloudClient::new("https://c.example.com", http.clone()).with_device("gd_x");
            let q = AuditQueue::default();
            for _ in 0..150 {
                q.local_end("s", true);
            }
            http.on("POST /v1/audit", status, r#"{"error":{"code":"invalid_request","message":"x"}}"#);
            assert_eq!(q.flush(&c), Ok(0), "{status}");
            assert!(q.is_empty(), "{status}: dropped, not retried");
            assert_eq!(http.count("POST /v1/audit"), 2, "both batches tried once");
        }
        // 401, 429, 5xx and no answer: kept for later.
        for status in [401, 429, 500, 503] {
            let http = Arc::new(FakeHttp::default());
            let c = CloudClient::new("https://c.example.com", http.clone()).with_device("gd_x");
            let q = AuditQueue::default();
            q.client_error(Some("ses_1"), "handshake", "x");
            http.on("POST /v1/audit", status, "");
            assert!(q.flush(&c).is_err(), "{status}");
            assert_eq!(q.len(), 1, "{status}: kept");
        }
        let q = AuditQueue::default();
        q.client_error(None, "relay", "x");
        assert!(q.flush(&CloudClient::new("https://c.example.com", Arc::new(FakeHttp::default()))).is_err());
        assert_eq!(q.len(), 1);
    }
}
