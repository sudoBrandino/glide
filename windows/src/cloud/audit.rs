//! Client audit events (docs/ENTERPRISE.md §9), batched to `POST /v1/audit` (≤ 100 events and
//! ≤ 256 KiB per batch, §12): files sent / received (counts, bytes, names unless the org turned
//! `audit_file_names` off), clipboard transfers (direction, kind, size, never contents), a session
//! ended by the local user, and client errors.
//!
//! The other end of the session decides how many events there are and what the names look like, so
//! neither may cost other events (the same rules as `AuditReporter.swift` on the Mac):
//! - an event always fits the cloud's limit on `detail`: long names are shortened, not refused;
//! - an event the cloud refuses is found by halving the batch, and only that one is dropped;
//! - with a full batch waiting, repeats are merged into one event (`events`, `last_ts`);
//! - at `QUEUE_MAX`, errors go first, then file events are folded together (their counts and sizes
//!   stay right), then clipboard events go. What was dropped is counted and reported.

use super::api::{audit_type, AuditBatch, AuditEvent};
use super::client::{CloudClient, CloudError};
use crate::util::StopFlag;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

pub const BATCH_EVENTS: usize = 100;
pub const BATCH_BYTES: usize = 256 << 10;
/// Events kept while the cloud is unreachable (see `make_room`).
pub const QUEUE_MAX: usize = 1000;
/// File names reported per event; the rest are counted in `names_omitted`.
const MAX_NAMES: usize = 50;
/// Encoded bytes of `names` per event, and of one name. The cloud takes 4096 bytes of `detail`
/// and strings of up to 1024 UTF-16 units; the other keys need less than 300.
const NAMES_BYTES: usize = 3600;
const NAME_BYTES: usize = 1000;
/// Encoded bytes of a `client.error`'s `code` and `message` (at most 500 characters).
const CODE_BYTES: usize = 200;
const MESSAGE_BYTES: usize = 3000;
/// The periodic flush: every `FLUSH_EVERY`, or as soon as a batch is full, but `FLUSH_GAP` apart
/// (the cloud allows 60 requests a minute per address).
pub const FLUSH_EVERY: Duration = Duration::from_secs(10);
const FLUSH_GAP: Duration = Duration::from_secs(2);
/// After a failed send, a full batch doesn't cut the wait for the next periodic flush short.
const RETRY_AFTER: Duration = Duration::from_secs(8);
/// Refusals in one flush, before the rest waits for `REFUSED_PAUSE`.
const MAX_REFUSALS: u32 = 16;
const REFUSED_PAUSE: Duration = Duration::from_secs(20);

/// Events that were dropped and not yet reported.
#[derive(Default)]
struct Dropped {
    /// Event type → how many.
    by_kind: BTreeMap<String, u64>,
    /// `ts` of the first one.
    since: Option<String>,
}

impl Dropped {
    fn total(&self) -> u64 {
        self.by_kind.values().sum()
    }

    fn add(&mut self, e: &AuditEvent) {
        *self.by_kind.entry(e.kind.clone()).or_default() += times(e);
        self.since.get_or_insert_with(|| e.ts.clone());
    }

    fn merge(&mut self, earlier: Dropped) {
        for (k, n) in earlier.by_kind {
            *self.by_kind.entry(k).or_default() += n;
        }
        self.since = earlier.since.or(self.since.take());
    }

    /// The report, as an event the cloud accepts: a `client.error` with the numbers.
    fn event(&self) -> AuditEvent {
        let what: Vec<String> = self.by_kind.iter().map(|(k, n)| format!("{n} {k}")).collect();
        let mut d = json!({
            "code": "audit_dropped",
            "message": format!("{} audit events were dropped: {}", self.total(), what.join(", ")),
            "dropped": self.total(),
        });
        for (k, n) in &self.by_kind {
            d[k.replace('.', "_")] = json!(n);
        }
        if let Some(t) = &self.since {
            d["since"] = json!(t);
        }
        event(audit_type::CLIENT_ERROR, None, d)
    }
}

/// A waiting event.
struct Waiting {
    event: AuditEvent,
    /// `names_len` of its names (`fold_files` asks for it often).
    names: usize,
}

impl From<AuditEvent> for Waiting {
    fn from(event: AuditEvent) -> Self {
        let names = names_len(names_of(&event).iter().map(|v| v.as_str().map_or(0, json_str_len)));
        Waiting { event, names }
    }
}

#[derive(Default)]
struct Queue {
    events: VecDeque<Waiting>,
    dropped: Dropped,
    /// The cloud refused a batch, and the event it refused is among this many at the front.
    suspect: usize,
    /// Nothing is sent early before this (a failed send, or many refusals).
    paused_until: Option<Instant>,
    /// Batches taken but not yet sent or put back, plus flush threads `flush_bounded` started
    /// that haven't finished: while nonzero, "the queue is empty" doesn't mean "all sent".
    in_flight: usize,
}

/// Events taken for one `POST`, with the report of what was dropped, if one is due.
#[derive(Default)]
struct Batch {
    events: Vec<AuditEvent>,
    dropped: Option<Dropped>,
}

pub struct AuditQueue {
    q: Mutex<Queue>,
    /// Notified whenever `in_flight` drops.
    settled: Condvar,
    /// The org's `audit_file_names`.
    file_names: AtomicBool,
    /// Nudged when a batch is full (`run`).
    flusher: OnceLock<Arc<StopFlag>>,
}

impl Default for AuditQueue {
    fn default() -> Self {
        AuditQueue { q: Mutex::new(Queue::default()), settled: Condvar::new(), file_names: AtomicBool::new(true), flusher: OnceLock::new() }
    }
}

fn now() -> String {
    crate::config::rfc3339_utc(std::time::SystemTime::now())
}

fn event(kind: &str, session_id: Option<&str>, detail: Value) -> AuditEvent {
    AuditEvent { kind: kind.into(), ts: now(), session_id: session_id.map(str::to_string), detail }
}

/// Bytes `c` takes in a JSON string as the cloud measures it (`JSON.stringify`, UTF-8).
fn json_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
        c if c < ' ' => 6,
        c => c.len_utf8(),
    }
}

fn json_str_len(s: &str) -> usize {
    s.chars().map(json_len).sum()
}

/// `s` in at most `max` encoded bytes: the middle goes, so a name keeps its extension.
fn shorten(s: &str, max: usize) -> String {
    if json_str_len(s) <= max {
        return s.to_string();
    }
    let room = max.saturating_sub('…'.len_utf8());
    let take = |chars: &mut dyn Iterator<Item = char>, room: usize| {
        let mut used = 0;
        chars.take_while(|c| (used += json_len(*c), used <= room).1).collect::<Vec<char>>()
    };
    let head = take(&mut s.chars(), room - room / 3);
    let tail = take(&mut s.chars().rev(), room / 3);
    head.into_iter().chain(['…']).chain(tail.into_iter().rev()).collect()
}

/// Encoded bytes of a list of names (quotes and commas included).
fn names_len(lens: impl Iterator<Item = usize>) -> usize {
    lens.map(|n| n + 3).sum()
}

/// The names to report and how many were left out: the first `MAX_NAMES`, the longest ones
/// shortened until all of them fit.
fn fit_names(names: &[String]) -> (Vec<String>, usize) {
    let kept = &names[..names.len().min(MAX_NAMES)];
    let lens: Vec<usize> = kept.iter().map(|n| json_str_len(n)).collect();
    let fits = |cap: usize| names_len(lens.iter().map(|n| *n.min(&cap))) <= NAMES_BYTES;
    // With `MAX_NAMES` names, 69 bytes each always fit.
    let (mut lo, mut hi) = (NAMES_BYTES / MAX_NAMES - 3, NAME_BYTES);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    (kept.iter().map(|n| shorten(n, lo)).collect(), names.len() - kept.len())
}

/// How many events `e` stands for (repeats merged into it included).
fn times(e: &AuditEvent) -> u64 {
    e.detail["events"].as_u64().unwrap_or(1)
}

fn is_file(e: &AuditEvent) -> bool {
    e.kind == audit_type::FILE_SENT || e.kind == audit_type::FILE_RECEIVED
}

/// The same thing again: only the amounts and times differ.
fn is_repeat(a: &AuditEvent, b: &AuditEvent) -> bool {
    let within = |x: &AuditEvent, y: &AuditEvent| x.detail.as_object().is_some_and(|d| d.iter().all(|(k, v)| matches!(k.as_str(), "count" | "bytes" | "events" | "last_ts") || y.detail[k] == *v));
    a.kind == b.kind && a.session_id == b.session_id && within(a, b) && within(b, a)
}

/// Adds the amounts of the later event `b` to `a`.
fn add_up(a: &mut AuditEvent, b: &AuditEvent) {
    for k in ["count", "bytes"] {
        if let (Some(x), Some(y)) = (a.detail[k].as_u64(), b.detail[k].as_u64()) {
            a.detail[k] = json!(x.saturating_add(y));
        }
    }
    a.detail["events"] = json!(times(a) + times(b));
    a.detail["last_ts"] = if b.detail["last_ts"].is_string() { b.detail["last_ts"].clone() } else { json!(b.ts) };
}

fn names_of(e: &AuditEvent) -> &[Value] {
    e.detail["names"].as_array().map_or(&[], |a| a)
}

/// The later file event `b` becomes part of `a`: amounts added, names together as far as they fit.
fn fold(a: &mut Waiting, b: &AuditEvent) {
    let mut names = names_of(&a.event).to_vec();
    let d = &mut a.event.detail;
    let mut omitted = d["names_omitted"].as_u64().unwrap_or(0) + b.detail["names_omitted"].as_u64().unwrap_or(0);
    for n in names_of(b) {
        if names.contains(n) {
            continue;
        }
        let len = names_len(n.as_str().map(json_str_len).into_iter());
        if names.len() < MAX_NAMES && a.names + len <= NAMES_BYTES {
            a.names += len;
            names.push(n.clone());
        } else {
            omitted += 1;
        }
    }
    if !names.is_empty() {
        d["names"] = json!(names);
    }
    if omitted > 0 {
        d["names_omitted"] = json!(omitted);
    }
    add_up(&mut a.event, b);
}

impl Queue {
    fn push(&mut self, e: AuditEvent) {
        if self.events.len() >= BATCH_EVENTS {
            if let Some(a) = self.events.iter_mut().rev().find(|a| is_repeat(&a.event, &e)) {
                return add_up(&mut a.event, &e);
            }
        }
        self.events.push_back(e.into());
        self.make_room();
    }

    /// Down to `QUEUE_MAX`, losing as little as possible: the oldest errors go first; then file
    /// events of the same session are folded together (nothing is lost but the detail of each);
    /// then clipboard and "ended by" events go, and a file event only if there is nothing else.
    fn make_room(&mut self) {
        while self.events.len() > QUEUE_MAX {
            if self.drop_oldest(|e| e.kind == audit_type::CLIENT_ERROR) || self.fold_files() {
                continue;
            }
            let _ = self.drop_oldest(|e| e.kind == audit_type::CLIPBOARD) || self.drop_oldest(|e| !is_file(e)) || self.drop_oldest(|_| true);
        }
    }

    fn drop_oldest(&mut self, which: impl Fn(&AuditEvent) -> bool) -> bool {
        let Some(e) = self.events.iter().position(|w| which(&w.event)).and_then(|i| self.events.remove(i)) else { return false };
        self.dropped.add(&e.event);
        true
    }

    /// Folds two consecutive file events of the same session, direction and `partial`: the oldest
    /// two whose names fit in one event, else the oldest two.
    fn fold_files(&mut self) -> bool {
        let mut last: HashMap<(&str, Option<&str>, bool), usize> = HashMap::new();
        let mut any = None;
        let mut found = None;
        for (i, w) in self.events.iter().enumerate().filter(|(_, w)| is_file(&w.event)) {
            let e = &w.event;
            let Some(j) = last.insert((&e.kind, e.session_id.as_deref(), e.detail["partial"] == true), i) else { continue };
            let a = &self.events[j];
            if names_of(&a.event).len() + names_of(e).len() <= MAX_NAMES && a.names + w.names <= NAMES_BYTES {
                found = Some((j, i));
                break;
            }
            any = any.or(Some((j, i)));
        }
        let Some((j, i)) = found.or(any) else { return false };
        let b = self.events.remove(i).unwrap();
        fold(&mut self.events[j], &b.event);
        true
    }

    fn batch(&mut self) -> Batch {
        let limit = if self.suspect > 0 { self.suspect.div_ceil(2) } else { BATCH_EVENTS };
        // Not while a refused event is being looked for, so its batch has nothing else to blame.
        let report = self.dropped.total() > 0 && (self.suspect == 0 || self.events.is_empty());
        let dropped = report.then(|| std::mem::take(&mut self.dropped));
        let limit = limit.min(BATCH_EVENTS - report as usize);
        let mut events = Vec::new();
        let mut size = if report { 2048 } else { 16 }; // {"events":[]}
        while let Some(Waiting { event: e, .. }) = self.events.front() {
            let n = serde_json::to_vec(e).map(|v| v.len() + 1).unwrap_or(usize::MAX);
            if n > BATCH_BYTES - 2048 {
                let e = self.events.pop_front().unwrap(); // can't ever be sent
                self.dropped.add(&e.event);
                continue;
            }
            if events.len() >= limit || size + n > BATCH_BYTES {
                break;
            }
            size += n;
            events.push(self.events.pop_front().unwrap().event);
        }
        Batch { events, dropped }
    }

    /// A batch that wasn't sent goes back in front.
    fn put_back(&mut self, b: Batch) {
        for e in b.events.into_iter().rev() {
            self.events.push_front(e.into());
        }
        if let Some(d) = b.dropped {
            self.dropped.merge(d);
        }
        self.make_room();
    }
}

impl AuditQueue {
    pub fn set_file_names(&self, on: bool) {
        self.file_names.store(on, Ordering::SeqCst);
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.q.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn push(&self, e: AuditEvent) {
        let mut q = self.lock();
        q.push(e);
        let full = q.events.len() >= BATCH_EVENTS && q.paused_until.is_none_or(|t| Instant::now() >= t);
        drop(q);
        if let Some(f) = self.flusher.get().filter(|_| full) {
            f.nudge();
        }
    }

    pub fn len(&self) -> usize {
        self.lock().events.len()
    }

    /// Nothing to send: no events, and none dropped that weren't reported.
    pub fn is_empty(&self) -> bool {
        let q = self.lock();
        q.events.is_empty() && q.dropped.total() == 0
    }

    /// `session.file_sent` (sent) or `session.file_received`. `partial`: one file that was cut
    /// short, `bytes` being the part that went out.
    pub fn files(&self, session_id: &str, sent: bool, count: u32, bytes: u64, names: &[String], partial: bool) {
        let mut d = json!({ "count": count, "bytes": bytes });
        if self.file_names.load(Ordering::SeqCst) && !names.is_empty() {
            let (names, omitted) = fit_names(names);
            d["names"] = json!(names);
            if omitted > 0 {
                d["names_omitted"] = json!(omitted);
            }
        }
        if partial {
            d["partial"] = json!(true);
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

    /// `session.power`: the host accepted this command (`Action::audit_name`).
    pub fn power(&self, session_id: &str, action: &str) {
        self.push(event(audit_type::POWER, Some(session_id), json!({ "action": action })));
    }

    /// `session.privacy_screen`: the host's screens went black, or show something again (`ended`: why).
    pub fn privacy_screen(&self, session_id: &str, ended: Option<&str>) {
        let d = ended.map_or_else(|| json!({ "on": true }), |why| json!({ "on": false, "reason": why }));
        self.push(event(audit_type::PRIVACY_SCREEN, Some(session_id), d));
    }

    pub fn client_error(&self, session_id: Option<&str>, code: &str, message: &str) {
        let message: String = message.chars().take(500).collect();
        self.push(event(audit_type::CLIENT_ERROR, session_id, json!({ "code": shorten(code, CODE_BYTES), "message": shorten(&message, MESSAGE_BYTES) })));
    }

    /// The next batch, counted in flight in the same step (so a waiter never sees it neither
    /// queued nor in flight).
    fn take_in_flight(&self) -> Option<Batch> {
        let mut q = self.lock();
        let b = q.batch();
        if b.events.is_empty() && b.dropped.is_none() {
            return None;
        }
        q.in_flight += 1;
        Some(b)
    }

    /// A taken batch is done: sent or dropped (None) or put back in front.
    fn settle(&self, back: Option<Batch>) {
        let mut q = self.lock();
        if let Some(b) = back {
            q.put_back(b);
        }
        q.in_flight -= 1;
        drop(q);
        self.settled.notify_all();
    }

    /// Sends events until `stop`: every `FLUSH_EVERY`, and at once when a batch is full. `also`
    /// runs with every round.
    pub fn run(&self, client: &CloudClient, stop: &Arc<StopFlag>, mut also: impl FnMut()) {
        let _ = self.flusher.set(stop.clone());
        loop {
            also();
            let paused = self.lock().paused_until.is_some_and(|t| Instant::now() < t);
            if !paused {
                let _ = self.flush(client);
            }
            if !stop.sleep(FLUSH_GAP) || !stop.nap(FLUSH_EVERY - FLUSH_GAP) {
                return;
            }
        }
    }

    /// Quitting: send what is queued (on another thread) and wait, at most `wait`, until nothing
    /// is queued or in flight: also a batch the periodic flusher took just before (a
    /// `session.local_end` in an unfinished POST would otherwise be cut off by the exit). True
    /// when everything was sent in time; false once it can't be (the network is down: no
    /// sender left and events still queued) or the time is up.
    pub fn flush_bounded(self: &Arc<Self>, client: &CloudClient, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let mut q = self.lock();
        if !q.events.is_empty() || q.dropped.total() > 0 {
            q.in_flight += 1; // this flush thread, until it ends
            let (me, c) = (self.clone(), client.clone());
            std::thread::spawn(move || {
                let _ = me.send_queued(&c, true);
                let mut q = me.lock();
                q.in_flight -= 1;
                drop(q);
                me.settled.notify_all();
            });
        }
        loop {
            if q.in_flight == 0 {
                return q.events.is_empty() && q.dropped.total() == 0;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            q = self.settled.wait_timeout(q, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// Sends what is queued now. On a transport or server error the batch goes back (sent later).
    /// A 4xx (other than 401/429) refuses the batch for something in it: it is halved until the
    /// event at fault is alone, and that one is dropped (and counted), since it would be refused
    /// again.
    pub fn flush(&self, client: &CloudClient) -> Result<usize, CloudError> {
        self.send_queued(client, false)
    }

    /// `all`: also what is queued meanwhile, however many refusals that takes.
    fn send_queued(&self, client: &CloudClient, all: bool) -> Result<usize, CloudError> {
        let (mut sent, mut refusals) = (0, 0);
        let mut left = self.len();
        loop {
            if !all && left == 0 {
                let q = self.lock();
                if q.dropped.total() == 0 {
                    return Ok(sent);
                }
            }
            let Some(batch) = self.take_in_flight() else { return Ok(sent) };
            let n = batch.events.len();
            // Settled even if the send panics, so a waiter isn't held until its deadline.
            struct Guard<'a>(&'a AuditQueue, Option<Batch>);
            impl Drop for Guard<'_> {
                fn drop(&mut self) {
                    self.0.settle(self.1.take());
                }
            }
            let mut events = batch.events.clone();
            events.extend(batch.dropped.as_ref().map(Dropped::event));
            let mut g = Guard(self, Some(batch));
            match client.audit(&AuditBatch { events }) {
                Ok(()) => {
                    g.1 = None;
                    let mut q = self.lock();
                    q.suspect = q.suspect.saturating_sub(n);
                    q.paused_until = None;
                    sent += n;
                    left = left.saturating_sub(n);
                }
                Err(e @ CloudError::Api { status, .. }) if (400..500).contains(&status) && status != 401 && status != 429 => {
                    if n > 1 {
                        self.lock().suspect = n;
                    } else {
                        // Alone. (A report that was with it goes back and is sent with the next.)
                        let mut b = g.1.take().unwrap_or_default();
                        let mut q = self.lock();
                        q.suspect = 0;
                        if let Some(bad) = b.events.pop() {
                            crate::host::log(&format!("cloud audit: dropped a {} event the cloud refused: {e}", bad.kind));
                            q.dropped.add(&bad);
                            q.put_back(b);
                        } else {
                            crate::host::log(&format!("cloud audit: the cloud refused the report of dropped events: {e}"));
                        }
                        left = left.saturating_sub(n);
                    }
                    refusals += 1;
                    if !all && refusals >= MAX_REFUSALS {
                        self.lock().paused_until = Some(Instant::now() + REFUSED_PAUSE);
                        return Ok(sent);
                    }
                }
                Err(e) => {
                    self.lock().paused_until = Some(Instant::now() + RETRY_AFTER);
                    return Err(e); // the guard puts the batch back
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::cloud::client::fake::FakeHttp;
    use crate::cloud::transport::{Http, Request, Response, WebSocket, WsConnectError};
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    pub(crate) fn take(q: &AuditQueue) -> Vec<AuditEvent> {
        q.lock().batch().events
    }

    #[test]
    fn event_shapes() {
        let q = AuditQueue::default();
        q.files("ses_1", true, 2, 300, &["a.txt".into(), "b.txt".into()], false);
        q.set_file_names(false);
        q.files("ses_1", false, 1, 5, &["secret.pdf".into()], false);
        q.clipboard("ses_1", true, false, 12);
        q.local_end("ses_1", false);
        q.client_error(None, "relay", "boom");
        let b = take(&q);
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
        for i in 0..250 {
            q.local_end(&format!("ses_{i}"), true);
        }
        assert_eq!(take(&q).len(), BATCH_EVENTS);
        assert_eq!(take(&q).len(), BATCH_EVENTS);
        assert_eq!(take(&q).len(), 50);
        assert!(take(&q).is_empty());
        // Big events: the byte limit cuts the batch.
        let big = "x".repeat(400);
        for _ in 0..100 {
            q.push(event(audit_type::CLIENT_ERROR, None, json!({ "x": big.repeat(20) })));
        }
        let b = take(&q);
        assert!(!b.is_empty() && b.len() < 100, "{}", b.len());
        assert!(serde_json::to_vec(&AuditBatch { events: b.clone() }).unwrap().len() <= BATCH_BYTES);
        // Bounded while offline.
        let q = AuditQueue::default();
        for i in 0..QUEUE_MAX + 10 {
            q.local_end(&format!("ses_{i}"), true);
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

    #[test]
    fn flush_bounded_sends_also_if_nobody_waits() {
        let http = Arc::new(FakeHttp::default());
        http.on("POST /v1/audit", 202, "");
        let c = CloudClient::new("https://c.example.com", http.clone()).with_device("gd_x");
        let q = Arc::new(AuditQueue::default());
        q.local_end("ses_1", true);
        q.flush_bounded(&c, Duration::ZERO);
        assert!(q.flush_bounded(&c, Duration::from_secs(5)), "waits for the first one");
        assert_eq!(http.count("POST /v1/audit"), 1, "sent once");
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
        for i in 0..150 {
            q.local_end(&format!("ses_{i}"), true);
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
    fn flush_keeps_batches_on_401_429_and_server_errors() {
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
    /// A cloud that applies glide-cloud's checks on `POST /v1/audit`: one bad event refuses the
    /// whole batch with `400`.
    #[derive(Default)]
    struct StrictCloud {
        accepted: Mutex<Vec<AuditEvent>>,
        posts: AtomicUsize,
        /// Session ids that aren't this device's.
        foreign: Mutex<Vec<String>>,
        /// No answer at all.
        down: AtomicBool,
    }

    impl StrictCloud {
        fn problem(&self, events: &[AuditEvent], body: usize) -> Option<&'static str> {
            let string = |v: &serde_json::Value| v.as_str().is_some_and(|s| s.encode_utf16().count() <= 1024);
            if events.len() > 100 || body > 256 << 10 {
                return Some("batch");
            }
            for e in events {
                let d = e.detail.as_object().unwrap();
                let shapes = d.iter().all(|(k, v)| {
                    k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                        && (v.is_number() || v.is_boolean() || string(v) || v.as_array().is_some_and(|a| a.len() <= 100 && a.iter().all(string)))
                });
                if d.len() > 32 || !shapes || serde_json::to_vec(&e.detail).unwrap().len() > 4096 {
                    return Some("detail");
                }
                if e.session_id.as_ref().is_some_and(|s| self.foreign.lock().unwrap().contains(s)) {
                    return Some("session");
                }
            }
            None
        }
        fn accepted(&self, kind: &str) -> Vec<serde_json::Value> {
            self.accepted.lock().unwrap().iter().filter(|e| e.kind == kind).map(|e| e.detail.clone()).collect()
        }
    }

    impl Http for StrictCloud {
        fn request(&self, req: &Request) -> Result<Response, String> {
            if self.down.load(Ordering::SeqCst) {
                return Err("no network".into());
            }
            self.posts.fetch_add(1, Ordering::SeqCst);
            let raw = req.body.as_ref().unwrap();
            let b: AuditBatch = serde_json::from_slice(raw).unwrap();
            if let Some(p) = self.problem(&b.events, raw.len()) {
                let body = json!({"error": {"code": "invalid_request", "message": p}}).to_string().into_bytes();
                return Ok(Response { status: 400, body });
            }
            self.accepted.lock().unwrap().extend(b.events);
            Ok(Response { status: 202, body: Vec::new() })
        }
        fn websocket(&self, _: &str, _: &[(String, String)]) -> Result<Arc<dyn WebSocket>, WsConnectError> {
            unreachable!()
        }
    }

    fn strict() -> (Arc<StrictCloud>, CloudClient) {
        let http = Arc::new(StrictCloud::default());
        (http.clone(), CloudClient::new("https://c.example.com", http).with_device("gd_x"))
    }

    /// Any names a file system allows give an event the cloud accepts.
    #[test]
    fn long_names_always_fit_the_clouds_limit() {
        let names = |c: &str, len: usize, n: usize| -> Vec<String> { (0..n).map(|i| format!("{i:03}{}.pdf", c.repeat(len - 7))).collect() };
        for (what, names) in [("ascii", names("x", 255, 50)), ("cjk", names("\u{65e5}", 255, 50)), ("emoji", names("\u{1f4c4}", 130, 60)), ("escaped", names("\u{1}", 255, 50)), ("quotes", names("\"", 255, 200)), ("one", names("\u{1}", 255, 1))] {
            let (http, c) = strict();
            let q = AuditQueue::default();
            q.files("ses_1", true, names.len() as u32, 7, &names, false);
            q.local_end("ses_1", true);
            let _ = q.flush(&c);
            let got = http.accepted("session.file_sent");
            assert_eq!(got.len(), 1, "{what}: the file event reaches the cloud");
            assert_eq!(got[0]["count"], names.len(), "{what}");
            assert!(got[0]["names"][0].as_str().unwrap().starts_with("000"), "{what}: {}", got[0]["names"][0]);
            assert_eq!(http.accepted("session.local_end").len(), 1, "{what}: and doesn't take others with it");
        }
    }

    /// An event the cloud refuses takes no other with it.
    #[test]
    fn a_refused_event_goes_alone() {
        let (http, c) = strict();
        http.foreign.lock().unwrap().push("ses_other".into());
        let q = AuditQueue::default();
        for i in 0..100 {
            q.files(if i == 63 { "ses_other" } else { "ses_1" }, true, 1, i, &[format!("{i}.txt")], false);
        }
        let _ = q.flush(&c);
        assert_eq!(http.accepted("session.file_sent").len(), 99);
        assert!(q.is_empty());
    }

    /// A flood of other events while the cloud can't be reached pushes no file event out, the
    /// queue stays bounded, and the totals of what was merged are right.
    #[test]
    fn a_flood_never_pushes_file_events_out() {
        let (http, c) = strict();
        let q = AuditQueue::default();
        http.down.store(true, Ordering::SeqCst);
        q.files("ses_1", true, 3, 300, &["plans.pdf".into()], false);
        for i in 0..5000usize {
            q.clipboard("ses_1", i % 2 == 0, false, 1);
            q.client_error(Some("ses_1"), "relay", &format!("error {i}"));
            if i % 1000 == 0 {
                assert!(q.flush(&c).is_err());
            }
        }
        q.files("ses_1", false, 1, 10, &["last.txt".into()], false);
        assert!(q.len() <= QUEUE_MAX, "bounded: {}", q.len());
        http.down.store(false, Ordering::SeqCst);
        while !q.is_empty() {
            let _ = q.flush(&c);
        }
        assert_eq!(http.accepted("session.file_sent"), [json!({"count": 3, "bytes": 300, "names": ["plans.pdf"]})]);
        assert_eq!(http.accepted("session.file_received").len(), 1);
        let clip: u64 = http.accepted("session.clipboard").iter().map(|d| d["bytes"].as_u64().unwrap()).sum();
        assert_eq!(clip, 5000, "clipboard totals");
    }


    /// A cloud that refuses everything: nothing loops, the events that were dropped are counted,
    /// and the flusher leaves the cloud alone for a while.
    #[test]
    fn a_cloud_that_refuses_everything_is_asked_a_bounded_number_of_times() {
        for status in [400, 403, 404, 413, 422] {
            let http = Arc::new(FakeHttp::default());
            let c = CloudClient::new("https://c.example.com", http.clone()).with_device("gd_x");
            let q = Arc::new(AuditQueue::default());
            for i in 0..150 {
                q.local_end(&format!("ses_{i}"), true);
            }
            http.on("POST /v1/audit", status, r#"{"error":{"code":"invalid_request","message":"x"}}"#);
            assert_eq!(q.flush(&c), Ok(0), "{status}");
            assert_eq!(http.count("POST /v1/audit"), MAX_REFUSALS as usize, "{status}");
            let dropped = q.lock().dropped.total() as usize;
            assert_eq!(dropped + q.len(), 150, "{status}: each event is waiting or counted");
            assert!(q.lock().paused_until.is_some());
            assert!(q.flush_bounded(&c, Duration::from_secs(20)), "{status}: gets to an end when quitting");
        }
    }

    /// Several refused events in one queue: each is found, the others arrive in order, and the
    /// report says how many were dropped.
    #[test]
    fn dropped_events_are_reported() {
        let (http, c) = strict();
        http.foreign.lock().unwrap().push("ses_other".into());
        let q = Arc::new(AuditQueue::default());
        for i in 0..350u64 {
            q.files(if i % 70 == 5 { "ses_other" } else { "ses_1" }, true, 1, i, &[format!("{i}.txt")], false);
        }
        assert!(q.flush_bounded(&c, Duration::from_secs(20)));
        let sizes: Vec<u64> = http.accepted("session.file_sent").iter().map(|d| d["bytes"].as_u64().unwrap()).collect();
        assert_eq!(sizes, (0..350).filter(|i| i % 70 != 5).collect::<Vec<u64>>());
        let reports = http.accepted("client.error");
        assert!(reports.iter().all(|r| r["code"] == "audit_dropped"));
        assert_eq!(reports.iter().map(|r| r["session_file_sent"].as_u64().unwrap()).sum::<u64>(), 5);
        assert_eq!(reports.iter().map(|r| r["dropped"].as_u64().unwrap()).sum::<u64>(), 5);
        assert!(http.posts.load(Ordering::SeqCst) < 80, "{}", http.posts.load(Ordering::SeqCst));
    }

    /// More transfers than the queue holds: none is lost, they are folded together.
    #[test]
    fn a_flood_of_transfers_keeps_every_byte() {
        let (http, c) = strict();
        let q = Arc::new(AuditQueue::default());
        q.local_end("ses_0", true);
        let mut listed = 0;
        for i in 0..3000u64 {
            // Small ones, which fit together, then ones that don't.
            let names: Vec<String> = (0..if i < 1500 { 1 } else { 12 }).map(|n| format!("{i} {n}{}.txt", if i < 1500 { "" } else { "x" }.repeat(240))).collect();
            listed += names.len() as u64;
            q.files("ses_1", i % 3 != 0, 1, 2, &names, i % 2 == 0);
            assert!(q.len() <= QUEUE_MAX);
        }
        assert!(q.flush_bounded(&c, Duration::from_secs(20)));
        let all: Vec<_> = http.accepted("session.file_sent").into_iter().chain(http.accepted("session.file_received")).collect();
        let sum = |k: &str| all.iter().map(|d| d[k].as_u64().unwrap_or(0)).sum::<u64>();
        assert_eq!((sum("count"), sum("bytes")), (3000, 6000));
        assert_eq!(all.iter().map(|d| d["events"].as_u64().unwrap_or(1)).sum::<u64>(), 3000);
        let names: usize = all.iter().map(|d| d["names"].as_array().unwrap().len()).sum();
        assert_eq!(names as u64 + sum("names_omitted"), listed, "each name is listed or counted");
        assert!(sum("names_omitted") > 0);
        assert!(all[0]["last_ts"].is_string());
        assert_eq!(http.accepted("session.local_end").len(), 1, "nothing had to be dropped");
        assert!(http.accepted("client.error").is_empty());
    }

    /// The queue is full of sessions' only file events: errors and clipboard go first, and the
    /// report counts them, merged ones included.
    #[test]
    fn the_least_important_events_go_first() {
        let (http, c) = strict();
        let q = Arc::new(AuditQueue::default());
        q.clipboard("ses_1", true, false, 5);
        for i in 0..QUEUE_MAX - 1 {
            q.files(&format!("ses_{i}"), true, 1, 1, &[], false);
        }
        for i in 0..7 {
            q.client_error(None, "relay", &format!("{i}"));
        }
        for _ in 0..2 {
            q.clipboard("ses_1", true, false, 5);
        }
        q.local_end("ses_1", true);
        assert_eq!(q.len(), QUEUE_MAX);
        assert!(q.flush_bounded(&c, Duration::from_secs(20)));
        assert_eq!(http.accepted("session.file_sent").len(), QUEUE_MAX - 1);
        assert_eq!(http.accepted("session.local_end").len(), 1);
        let r = &http.accepted("client.error")[0];
        assert_eq!((&r["dropped"], &r["client_error"], &r["session_clipboard"]), (&json!(10), &json!(7), &json!(3)));
        assert_eq!(r["message"], "10 audit events were dropped: 7 client.error, 3 session.clipboard");
        assert!(crate::connections::parse_rfc3339(r["since"].as_str().unwrap()).is_some());
    }

    /// Names that don't fit are shortened evenly, short ones not at all, and keep their ending.
    #[test]
    fn long_names_are_shortened_in_the_middle() {
        let mut names: Vec<String> = (0..49).map(|i| format!("{i}{}.pdf", "é".repeat(200))).collect();
        names.push("short.txt".into());
        let (got, omitted) = fit_names(&names);
        assert_eq!((got.len(), omitted, got[49].as_str()), (50, 0, "short.txt"));
        assert!(got[..49].iter().all(|n| n.ends_with(".pdf") && n.contains('…')), "{got:?}");
        assert!(got[48].starts_with("48é"));
        let used = names_len(got.iter().map(|n| json_str_len(n)));
        assert!((NAMES_BYTES - 200..=NAMES_BYTES).contains(&used), "{used}");
        assert_eq!(fit_names(&["a".into()]), (vec!["a".to_string()], 0));
    }

    /// A full batch is sent at once, not at the next period, and not while the cloud is down.
    #[test]
    fn a_full_batch_is_sent_at_once() {
        let (http, c) = strict();
        let (q, stop) = (Arc::new(AuditQueue::default()), StopFlag::new());
        let (q2, stop2) = (q.clone(), stop.clone());
        let flusher = std::thread::spawn(move || q2.run(&c, &stop2, || {}));
        std::thread::sleep(FLUSH_GAP + Duration::from_millis(300)); // waiting for the next period
        let t = Instant::now();
        for i in 0..BATCH_EVENTS {
            q.local_end(&format!("ses_{i}"), true);
        }
        while !q.is_empty() && t.elapsed() < FLUSH_EVERY {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
        http.down.store(true, Ordering::SeqCst);
        q.local_end("ses_x", true);
        stop.stop();
        flusher.join().unwrap();
    }

}
