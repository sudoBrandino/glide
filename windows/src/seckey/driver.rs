//! The viewer's ssh-agent forwarding for one session (SECURITY_KEYS.md §3.3 and §9 phase 5;
//! PROTOCOL.md §7, kind 1), sans-IO: it owns the session's `ViewerChannels`, one `AgentFilter`
//! per channel and the `ConfirmPolicy`, and tells the I/O side (`win::seckey` on Windows) what to
//! do: connect each channel to the local agent, write a request and read its answer, show or
//! cancel the dialog (`Work`), and what to tell the user (`Notice`). Time is passed in.
//!
//! - **Off at the start of every session** (requirement 1): one `Driver` per connection, created
//!   with nothing enabled. The session menu shows the switch once the host offers ssh-agent
//!   (`offered`), and `set_forwarding` turns it on (`SkEnable`) or off.
//! - **One agent connection per channel** (§7.4 "Opening"): `Work::Connect` as soon as the host
//!   opens a channel; the host's bytes wait in the channel until it is connected. No agent: the
//!   channel is refused with reason 3. When the agent closes the connection while a request is in
//!   flight (the Windows agent does that instead of answering some requests, spike S4), the host
//!   gets `SSH_AGENT_FAILURE`, the filter forgets the connection's bindings, and the next request
//!   goes to a fresh connection.
//! - **Flow control both ways** (§7.5): the host's bytes are consumed only as far as the filter
//!   takes them (`host_room`), and only while nothing for the host waits for window room. An
//!   answer larger than the window (an identity list may be up to `AGENT_ANSWER_MAX` plus its
//!   length) goes out in parts as the host acknowledges; meanwhile nothing more is read from the
//!   host, so nothing more is asked of the agent either. One request at a time per channel, so at
//!   most one answer (`AGENT_ANSWER_MAX`) is buffered per channel.
//! - **Confirmation** (requirements 2 and 7): every sign request goes through `ConfirmPolicy`.
//!   One dialog at a time: a request that would need a second one gets `SSH_AGENT_FAILURE` and the
//!   channel stays open. The dialog's "Requested by" is the viewer's own record of the host
//!   (`host_label`: its saved name or address), never the `SkOpen` label. Past the rate limits the
//!   channel closes with reason 8 and forwarding turns off for the session.
//! - **Visible state** (requirement 6): `forwarding` drives the key indicator; every allowed
//!   signature makes a toast (`Notice::Toast`).
//!
//! Bounded whatever the host sends: the channel queues are bounded by `ViewerChannels`, `Work`
//! holds at most one dialog and one `Disconnect` per channel the I/O side connected, and
//! `Notice`s are capped (`MAX_NOTICES`).

use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

use super::agent::{Action, AgentFilter, Purpose, SignRequest};
use super::channel::{Event, ViewerChannels};
use super::confirm::{display_safe, Answer, ConfirmPolicy, ConfirmText, Decision, Scope};
use super::proto::*;

/// The kinds this driver forwards.
const AGENT: u32 = kind_bit(SK_KIND_SSH_AGENT);
/// Notices kept for the UI before the oldest are dropped.
const MAX_NOTICES: usize = 32;

/// What the I/O side does next (`Driver::take_work`), in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Work {
    /// Open a new connection to the local agent for `channel`, then report `connected`.
    Connect { channel: u32 },
    /// Write `bytes` (one framed request) to the channel's agent connection and read one answer:
    /// its uint32 length, then that many bytes, all of it reported with `agent_answer` (only the
    /// length when it is 0 or over `agent::AGENT_ANSWER_MAX`: the filter refuses it). If the
    /// connection ends or fails first, report `agent_closed`.
    Request { channel: u32, bytes: Vec<u8> },
    /// Close the channel's agent connection, cancelling what is in flight. Nothing is reported.
    Disconnect { channel: u32 },
    /// Show the confirmation dialog on a thread of its own and report `answered(id, ..)`.
    Ask { id: u64, text: ConfirmText },
    /// Dialog `id`'s request went away: close the dialog (it answers `Answer::Cancelled`).
    CancelAsk { id: u64 },
}

/// What the user is told (`Driver::take_notices`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// A toast line in the viewer window.
    Toast(String),
    /// `offered` or `forwarding` changed: refresh the menu and the key indicator.
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Endpoint {
    /// Needs a (new) agent connection: `Work::Connect` next.
    Wanted,
    /// `Work::Connect` was handed out; waiting for `connected`.
    Connecting,
    Ready,
}

struct Chan {
    filter: AgentFilter,
    endpoint: Endpoint,
    /// The request the filter forwarded, until the I/O side takes it (`Work::Request`).
    to_agent: Option<Vec<u8>>,
    /// Bytes for the host that didn't fit the channel's window yet.
    to_host: VecDeque<u8>,
}

/// The dialog that is showing.
struct Dialog {
    id: u64,
    channel: u32,
    scope: Option<Scope>,
    req: SignRequest,
}

/// One session's security-key forwarding (see the module comment).
pub struct Driver {
    ch: ViewerChannels,
    policy: ConfirmPolicy,
    host_label: String,
    known_hosts: Box<dyn Fn() -> Option<String> + Send>,
    chans: BTreeMap<u32, Chan>,
    dialog: Option<Dialog>,
    next_id: u64,
    /// `Disconnect`, `Ask` and `CancelAsk`; `Connect` and `Request` come from `chans`.
    work: VecDeque<Work>,
    notices: VecDeque<Notice>,
    /// (`offered`, `forwarding`) as last reported with `Notice::Changed`.
    shown: (bool, bool),
}

impl Driver {
    /// `usable`: the kinds this viewer may enable in this session (`seckey::usable_kinds`; only
    /// ssh-agent is forwarded here). `host_label`: the viewer's own record of the host, for the
    /// dialog. `known_hosts`: reads the PC's `known_hosts`, to name destination host keys.
    pub fn new(usable: u32, host_label: impl Into<String>, known_hosts: impl Fn() -> Option<String> + Send + 'static) -> Driver {
        Driver {
            ch: ViewerChannels::new(usable & AGENT),
            policy: ConfirmPolicy::new(),
            host_label: host_label.into(),
            known_hosts: Box::new(known_hosts),
            chans: BTreeMap::new(),
            dialog: None,
            next_id: 1,
            work: VecDeque::new(),
            notices: VecDeque::new(),
            shown: (false, false),
        }
    }

    /// The host offers ssh-agent forwarding and this viewer may use it: the menu shows the switch.
    pub fn offered(&self) -> bool {
        self.ch.offered() & AGENT != 0
    }

    /// The user switched forwarding on for this session (and the host still offers it).
    pub fn forwarding(&self) -> bool {
        self.ch.user_kinds() & AGENT != 0
    }

    /// The viewer's name for the host (the menu item, the dialog).
    pub fn host_label(&self) -> &str {
        &self.host_label
    }

    /// Open channels.
    pub fn channels(&self) -> usize {
        self.chans.len()
    }

    /// The session menu's switch. Turning it on needs the host's offer; either way the allow
    /// windows and the rate limits start over (`ConfirmPolicy::reset`). Off closes every channel
    /// (reason 1) and the dialog.
    pub fn set_forwarding(&mut self, on: bool, now: Instant) {
        if on == self.forwarding() || (on && !self.offered()) {
            return;
        }
        self.policy.reset();
        self.ch.set_user_kinds(if on { AGENT } else { 0 });
        crate::viewer_log!("security keys: forwarding {} for this session", if on { "on" } else { "off" });
        self.shown.1 = self.forwarding(); // the user's own change: no toast about it here
        self.notify(Notice::Changed);
        self.after(now);
    }

    /// A §7 message from the host (the receive thread).
    pub fn host(&mut self, msg: SkMsg, now: Instant) {
        let channel = msg.channel();
        self.ch.receive(msg);
        self.after(now);
        if let Some(c) = channel {
            self.pump(c, now);
        }
    }

    /// The I/O side connected `channel`'s agent (`Work::Connect`), or couldn't (`ok` false: no
    /// agent running, or it refused the connection): the channel is refused with reason 3.
    pub fn connected(&mut self, channel: u32, ok: bool, now: Instant) {
        let Some(c) = self.chans.get_mut(&channel).filter(|c| c.endpoint == Endpoint::Connecting) else { return };
        if ok {
            c.endpoint = Endpoint::Ready;
            self.pump(channel, now);
        } else {
            crate::viewer_log!("security keys: channel {channel}: no SSH agent on this PC");
            self.chans.remove(&channel);
            self.ch.close(channel, SK_CLOSE_UNAVAILABLE, "no SSH agent on the PC");
        }
        self.after(now);
    }

    /// The answer the agent gave to `channel`'s request (`Work::Request`).
    pub fn agent_answer(&mut self, channel: u32, bytes: &[u8], now: Instant) {
        let Some(c) = self.chans.get_mut(&channel) else { return };
        c.filter.push_agent(bytes);
        self.pump(channel, now);
        self.after(now);
    }

    /// `channel`'s agent connection ended before it answered (or a write failed): the request
    /// gets `SSH_AGENT_FAILURE` and the next one a fresh connection (`AgentFilter::agent_closed`).
    pub fn agent_closed(&mut self, channel: u32, now: Instant) {
        let Some(c) = self.chans.get_mut(&channel) else { return };
        crate::viewer_log!("security keys: channel {channel}: the SSH agent closed the connection; reconnecting for the next request");
        c.filter.agent_closed();
        c.endpoint = Endpoint::Wanted;
        c.to_agent = None;
        self.pump(channel, now);
        self.after(now);
    }

    /// The user's answer to dialog `id` (`Work::Ask`).
    pub fn answered(&mut self, id: u64, answer: Answer, now: Instant) {
        let Some(d) = self.dialog.take_if(|d| d.id == id) else { return };
        let tripped = self.policy.answer(d.scope.as_ref(), answer, now);
        crate::viewer_log!("security keys: channel {}: {answer:?}", d.channel);
        if tripped {
            self.rate_limited(d.channel, true, now);
        } else if self.chans.contains_key(&d.channel) {
            if answer.allows() {
                self.notify(Notice::Toast(allowed_toast(&d.req, false)));
            }
            self.decide(d.channel, answer.allows(), now);
        }
        self.after(now);
    }

    /// What the I/O side does next.
    pub fn take_work(&mut self) -> Vec<Work> {
        let mut out: Vec<Work> = self.work.drain(..).collect();
        for (&channel, c) in self.chans.iter_mut() {
            match c.endpoint {
                Endpoint::Wanted => {
                    c.endpoint = Endpoint::Connecting;
                    out.push(Work::Connect { channel });
                }
                Endpoint::Ready => {
                    if let Some(bytes) = c.to_agent.take() {
                        out.push(Work::Request { channel, bytes });
                    }
                }
                Endpoint::Connecting => {}
            }
        }
        out
    }

    pub fn take_notices(&mut self) -> Vec<Notice> {
        self.notices.drain(..).collect()
    }

    /// The next small message for the host (`SkEnable`, `SkClose`, `SkAck`): written with the
    /// control messages (§7.5 "Priority").
    pub fn poll_control(&mut self) -> Option<SkMsg> {
        self.ch.poll_control()
    }

    /// The next `SkData`: written only when no input or control message waits (§7.5).
    pub fn poll_data(&mut self) -> Option<SkMsg> {
        self.ch.poll_data()
    }

    fn notify(&mut self, n: Notice) {
        if self.notices.len() >= MAX_NOTICES {
            self.notices.pop_front();
        }
        self.notices.push_back(n);
    }

    /// Act on the channels' events and report a change of what the menu shows.
    fn after(&mut self, now: Instant) {
        while let Some(e) = self.ch.poll_event() {
            match e {
                Event::Offered { kinds } => crate::viewer_log!("security keys: the host offers {kinds:#x}"),
                Event::Opened { channel, kind, label } => {
                    // The label is the host's description of its client: logs only (§7.3).
                    crate::viewer_log!("security keys: channel {channel} opened ({:?})", display_safe(&label, 64));
                    if kind == SK_KIND_SSH_AGENT {
                        self.chans.insert(channel, Chan { filter: AgentFilter::new(), endpoint: Endpoint::Wanted, to_agent: None, to_host: VecDeque::new() });
                    } else {
                        self.ch.close(channel, SK_CLOSE_POLICY, "kind not implemented");
                    }
                }
                Event::Readable { channel } => self.pump(channel, now),
                Event::Closed { channel, reason, by_host, .. } => {
                    crate::viewer_log!("security keys: channel {channel} closed by the {} (reason {reason})", if by_host { "host" } else { "viewer" });
                    self.drop_chan(channel);
                }
            }
        }
        let shown = (self.offered(), self.forwarding());
        if shown != self.shown {
            if self.shown.1 && !shown.1 {
                // Not the user's switch (`set_forwarding` updates `shown` first): the host
                // withdrew its offer.
                self.notify(Notice::Toast(format!("Security keys: {} stopped offering them; forwarding is off", display_safe(&self.host_label, 40))));
            }
            self.shown = shown;
            self.notify(Notice::Changed);
        }
    }

    /// Forget a closed channel: its agent connection closes, its dialog is cancelled.
    fn drop_chan(&mut self, channel: u32) {
        if let Some(c) = self.chans.remove(&channel) {
            if c.endpoint != Endpoint::Wanted {
                self.work.push_back(Work::Disconnect { channel });
            }
        }
        if let Some(d) = self.dialog.as_ref().filter(|d| d.channel == channel) {
            self.work.push_back(Work::CancelAsk { id: d.id });
        }
    }

    /// Move `channel`'s bytes as far as they go: answers to the host within its window, the
    /// filter's actions, and the host's next bytes into the filter.
    fn pump(&mut self, channel: u32, now: Instant) {
        loop {
            let Some(c) = self.chans.get_mut(&channel) else { return };
            if !c.to_host.is_empty() {
                let n = self.ch.send_room(channel).min(c.to_host.len());
                if n > 0 {
                    let part: Vec<u8> = c.to_host.drain(..n).collect();
                    self.ch.send(channel, &part);
                }
                if !c.to_host.is_empty() {
                    return; // the rest when the host acknowledges (`SkAck`)
                }
            }
            if let Some(action) = c.filter.poll() {
                match action {
                    Action::ToAgent(bytes) => c.to_agent = Some(bytes),
                    Action::ToHost(bytes) => c.to_host.extend(bytes),
                    Action::Confirm(req) => self.confirm(channel, req, now),
                    Action::Close { reason, detail } => {
                        crate::viewer_log!("security keys: channel {channel}: {detail}");
                        self.ch.close(channel, reason, &detail);
                        self.drop_chan(channel);
                        return;
                    }
                }
                continue;
            }
            if c.endpoint == Endpoint::Ready {
                let n = self.ch.pending(channel).min(c.filter.host_room());
                if n > 0 {
                    let bytes = self.ch.consume(channel, n);
                    c.filter.push_host(&bytes);
                    continue;
                }
            }
            return;
        }
    }

    fn decide(&mut self, channel: u32, allow: bool, now: Instant) {
        if let Some(c) = self.chans.get_mut(&channel) {
            c.filter.decide(allow);
            self.pump(channel, now);
        }
    }

    /// A sign request: forward it inside an allow window, ask, or refuse it.
    fn confirm(&mut self, channel: u32, req: SignRequest, now: Instant) {
        let scope = Scope::for_sign(&req);
        match self.policy.check(scope.as_ref(), now) {
            Decision::Allow => {
                self.notify(Notice::Toast(allowed_toast(&req, true)));
                if let Some(c) = self.chans.get_mut(&channel) {
                    c.filter.decide(true);
                }
            }
            Decision::Ask => {
                let id = self.next_id;
                self.next_id += 1;
                let text = ConfirmText::for_sign(&self.host_label, &req, (self.known_hosts)().as_deref());
                self.dialog = Some(Dialog { id, channel, scope, req });
                self.work.push_back(Work::Ask { id, text });
            }
            Decision::Busy => {
                // One dialog at a time: this request fails, the client's connection stays usable.
                crate::viewer_log!("security keys: channel {channel}: another confirmation is open; refused this request");
                if let Some(c) = self.chans.get_mut(&channel) {
                    c.filter.decide(false);
                }
            }
            Decision::RateLimited { just_now } => self.rate_limited(channel, just_now, now),
        }
    }

    /// Past the rate limits (requirement 7): close the channel (reason 8); the first time, turn
    /// forwarding off for the session and say so.
    fn rate_limited(&mut self, channel: u32, just_now: bool, now: Instant) {
        if self.chans.contains_key(&channel) {
            self.ch.close(channel, SK_CLOSE_RATE_LIMITED, "too many requests or denials");
            self.drop_chan(channel);
        }
        if just_now {
            crate::viewer_log!("security keys: rate limits reached; forwarding off for this session");
            self.ch.set_user_kinds(0);
            self.shown.1 = false;
            self.notify(Notice::Toast("Security keys turned off for this session: too many requests or denials. Turn them on again in the Glide menu.".into()));
            self.notify(Notice::Changed);
            self.after(now);
        }
    }
}

/// The toast for an allowed signature: what was signed, in a few words.
fn allowed_toast(req: &SignRequest, by_window: bool) -> String {
    let what = match &req.purpose {
        Purpose::Login { user, .. } => format!("SSH login as {}", display_safe(user, 32)),
        Purpose::Sshsig { namespace } if namespace == "git" => "git signature".into(),
        Purpose::Sshsig { namespace } => format!("signature for \"{}\"", display_safe(namespace, 32)),
        Purpose::Other { .. } => "signature".into(),
    };
    let touch = if req.key.is_security_key() { " (touch your key)" } else { "" };
    format!("\u{1F511} Security key: {what}{}{touch}", if by_window { ", allowed for 5 minutes" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seckey::agent::{FAILURE, SSH_AGENTC_REQUEST_IDENTITIES, SSH_AGENT_IDENTITIES_ANSWER, WRAPPED_SUCCESS};
    use std::time::Duration;

    /// (request, answer) pairs of a captured conversation (`agent-fixtures.json`).
    fn pairs(name: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
        let v = crate::seckey::agent::tests::fixtures();
        let e: Vec<Vec<u8>> = v["conversations"][name].as_array().unwrap().iter().map(|e| crate::util::unhex(e["hex"].as_str().unwrap())).collect();
        e.chunks(2).map(|p| (p[0].clone(), p[1].clone())).collect()
    }

    fn data(channel: u32, bytes: &[u8]) -> SkMsg {
        SkMsg::Data { channel, data: bytes.to_vec() }
    }

    fn open(channel: u32) -> SkMsg {
        SkMsg::Open { channel, kind: SK_KIND_SSH_AGENT, label: "ssh (pid 42) — trust me, github.com".into() }
    }

    struct T {
        d: Driver,
        now: Instant,
    }

    impl T {
        /// ssh-agent offered and switched on; control queue drained.
        fn new() -> T {
            let now = Instant::now();
            let mut d = Driver::new(AGENT, "Studio Mac", || None);
            d.host(SkMsg::Caps { kinds: AGENT }, now);
            d.set_forwarding(true, now);
            let mut t = T { d, now };
            assert_eq!(t.control(), vec![SkMsg::Enable { kinds: AGENT }]);
            t.d.take_notices();
            t
        }
        fn host(&mut self, m: SkMsg) {
            self.d.host(m, self.now);
        }
        fn control(&mut self) -> Vec<SkMsg> {
            std::iter::from_fn(|| self.d.poll_control()).collect()
        }
        /// Every byte the host would receive on `channel` now.
        fn host_gets(&mut self, channel: u32) -> Vec<u8> {
            let mut out = Vec::new();
            while let Some(m) = self.d.poll_data() {
                match m {
                    SkMsg::Data { channel: c, data } if c == channel => out.extend(data),
                    other => panic!("unexpected {other:?}"),
                }
            }
            out
        }
        /// Open `channel` and connect its agent.
        fn open(&mut self, channel: u32) {
            self.host(open(channel));
            assert_eq!(self.d.take_work(), vec![Work::Connect { channel }]);
            self.d.connected(channel, true, self.now);
        }
        /// The host sends `req`; returns the work it causes.
        fn request(&mut self, channel: u32, req: &[u8]) -> Vec<Work> {
            self.host(data(channel, req));
            self.d.take_work()
        }
    }

    #[test]
    fn off_until_offered_and_switched_on() {
        let now = Instant::now();
        let mut d = Driver::new(AGENT, "Studio Mac", || None);
        d.set_forwarding(true, now);
        assert!(!d.forwarding() && d.poll_control().is_none(), "nothing before SkCaps");
        d.host(SkMsg::Caps { kinds: AGENT }, now);
        assert!(d.offered() && !d.forwarding());
        assert_eq!(d.take_notices(), vec![Notice::Changed]);
        assert_eq!(d.poll_control(), None, "off at the start of the session");
        d.host(open(1), now);
        assert!(matches!(d.poll_control(), Some(SkMsg::Close { channel: 1, reason: SK_CLOSE_NOT_ENABLED, .. })));
        // A viewer that may not use it (switch off, no grant) offers nothing.
        let mut none = Driver::new(0, "x", || None);
        none.host(SkMsg::Caps { kinds: AGENT }, now);
        none.set_forwarding(true, now);
        assert!(!none.offered() && !none.forwarding() && none.poll_control().is_none());
    }

    #[test]
    fn a_git_signature_end_to_end() {
        let conv = pairs("sshsig_git");
        let mut t = T::new();
        t.host(open(1));
        assert_eq!(t.d.take_work(), vec![Work::Connect { channel: 1 }]);
        // Data waits in the channel while the agent connects: nothing consumed, nothing acked.
        assert_eq!(t.request(1, &conv[0].0), vec![]);
        assert_eq!(t.control(), vec![]);
        t.d.connected(1, true, t.now);
        assert_eq!(t.d.take_work(), vec![Work::Request { channel: 1, bytes: conv[0].0.clone() }]);
        assert_eq!(t.control(), vec![SkMsg::Ack { channel: 1, bytes: conv[0].0.len() as u64 }]);
        t.d.agent_answer(1, &conv[0].1, t.now);
        assert_eq!(t.host_gets(1), conv[0].1);
        // The sign request asks; the dialog names the host by the viewer's own record.
        let work = t.request(1, &conv[1].0);
        let [Work::Ask { id, text }] = &work[..] else { panic!("{work:?}") };
        assert!(text.body.starts_with("Requested by: Studio Mac\n"), "{}", text.body);
        assert!(!text.body.contains("trust me"), "never the SkOpen label");
        assert!(text.offer_window);
        t.d.answered(*id, Answer::AllowOnce, t.now);
        assert_eq!(t.d.take_work(), vec![Work::Request { channel: 1, bytes: conv[1].0.clone() }]);
        let n = t.d.take_notices();
        assert!(matches!(&n[..], [Notice::Toast(s)] if s.contains("git signature")), "{n:?}");
        t.d.agent_answer(1, &conv[1].1, t.now);
        assert_eq!(t.host_gets(1), conv[1].1);
        // The client hangs up: the agent connection closes.
        t.host(SkMsg::Close { channel: 1, reason: SK_CLOSE_CLOSED, detail: String::new() });
        assert_eq!(t.d.take_work(), vec![Work::Disconnect { channel: 1 }]);
        assert_eq!(t.d.channels(), 0);
    }

    #[test]
    fn no_agent_refuses_with_reason_3() {
        let mut t = T::new();
        t.host(open(1));
        t.d.take_work();
        t.d.connected(1, false, t.now);
        assert_eq!(t.control(), vec![SkMsg::Close { channel: 1, reason: SK_CLOSE_UNAVAILABLE, detail: "no SSH agent on the PC".into() }]);
        assert_eq!(t.d.take_work(), vec![], "nothing to disconnect");
        t.d.connected(1, true, t.now); // late: ignored
        assert_eq!(t.d.channels(), 0);
    }

    #[test]
    fn a_second_dialog_fails_that_request_only() {
        let sign = pairs("sshsig_git")[1].clone();
        let mut t = T::new();
        t.open(1);
        t.open(2);
        let w = t.request(1, &sign.0);
        assert!(matches!(&w[..], [Work::Ask { .. }]));
        assert_eq!(t.request(2, &sign.0), vec![], "no second dialog");
        assert_eq!(t.host_gets(2), FAILURE, "SSH_AGENT_FAILURE, not a closed channel");
        assert_eq!(t.control().iter().filter(|m| matches!(m, SkMsg::Close { .. })).count(), 0);
        // The channel stays usable: its next request goes on.
        let w = t.request(2, &[0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES]);
        assert_eq!(w, vec![Work::Request { channel: 2, bytes: vec![0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES] }]);
    }

    #[test]
    fn allow_window_and_toasts() {
        let sign = pairs("sshsig_git")[1].clone();
        let mut t = T::new();
        t.open(1);
        let [Work::Ask { id, .. }] = &t.request(1, &sign.0)[..] else { panic!() };
        t.d.answered(*id, Answer::AllowWindow, t.now);
        t.d.take_work();
        t.d.agent_answer(1, &sign.1, t.now);
        t.host_gets(1);
        t.d.take_notices();
        // The same signature again within 5 minutes: no dialog, still a toast.
        t.now += Duration::from_secs(60);
        assert_eq!(t.request(1, &sign.0), vec![Work::Request { channel: 1, bytes: sign.0.clone() }]);
        let n = t.d.take_notices();
        assert!(matches!(&n[..], [Notice::Toast(s)] if s.contains("allowed for 5 minutes")), "{n:?}");
        // A new session (a new driver) asks again.
        let mut t2 = T::new();
        t2.open(1);
        assert!(matches!(&t2.request(1, &sign.0)[..], [Work::Ask { .. }]));
    }

    #[test]
    fn three_denials_turn_it_off() {
        let sign = pairs("sshsig_git")[1].clone();
        let mut t = T::new();
        t.open(1);
        t.open(2);
        for i in 0..3 {
            let [Work::Ask { id, .. }] = &t.request(1, &sign.0)[..] else { panic!() };
            t.d.answered(*id, if i == 1 { Answer::TimedOut } else { Answer::Deny }, t.now);
            if i < 2 {
                assert_eq!(t.host_gets(1), FAILURE);
            }
        }
        let ctl = t.control();
        assert!(ctl.contains(&SkMsg::Close { channel: 1, reason: SK_CLOSE_RATE_LIMITED, detail: "too many requests or denials".into() }), "{ctl:?}");
        assert!(ctl.contains(&SkMsg::Enable { kinds: 0 }));
        assert!(ctl.contains(&SkMsg::Close { channel: 2, reason: SK_CLOSE_NOT_ENABLED, detail: "kind not enabled".into() }));
        assert!(!t.d.forwarding() && t.d.offered());
        let n = t.d.take_notices();
        assert!(n.iter().any(|n| matches!(n, Notice::Toast(s) if s.contains("turned off for this session"))));
        assert!(n.contains(&Notice::Changed));
        let mut work = t.d.take_work();
        work.sort_by_key(|w| format!("{w:?}"));
        assert_eq!(work, vec![Work::Disconnect { channel: 1 }, Work::Disconnect { channel: 2 }]);
        // The user turns it on again: it starts over.
        t.d.set_forwarding(true, t.now);
        assert_eq!(t.control(), vec![SkMsg::Enable { kinds: AGENT }]);
        t.open(3);
        assert!(matches!(&t.request(3, &sign.0)[..], [Work::Ask { .. }]));
    }

    #[test]
    fn closing_cancels_the_dialog_and_switching_off_closes_everything() {
        let sign = pairs("sshsig_git")[1].clone();
        let mut t = T::new();
        t.open(1);
        let [Work::Ask { id, .. }] = &t.request(1, &sign.0)[..] else { panic!() };
        let id = *id;
        t.host(SkMsg::Close { channel: 1, reason: SK_CLOSE_CLOSED, detail: String::new() });
        assert_eq!(t.d.take_work(), vec![Work::Disconnect { channel: 1 }, Work::CancelAsk { id }]);
        // Until the dialog is gone, another request can't open one.
        t.open(2);
        assert_eq!(t.request(2, &sign.0), vec![]);
        assert_eq!(t.host_gets(2), FAILURE);
        t.d.answered(id, Answer::Cancelled, t.now);
        assert!(matches!(&t.request(2, &sign.0)[..], [Work::Ask { .. }]));
        // The user switches it off: every channel closes (reason 1), the dialog with it.
        t.d.take_notices();
        t.d.set_forwarding(false, t.now);
        assert_eq!(t.control(), vec![SkMsg::Enable { kinds: 0 }, SkMsg::Close { channel: 2, reason: SK_CLOSE_NOT_ENABLED, detail: "kind not enabled".into() }]);
        let w = t.d.take_work();
        assert!(w.contains(&Work::Disconnect { channel: 2 }) && w.iter().any(|w| matches!(w, Work::CancelAsk { .. })));
        assert_eq!(t.d.take_notices(), vec![Notice::Changed], "no toast for the user's own switch");
    }

    #[test]
    fn host_withdrawing_the_offer_turns_it_off_with_a_toast() {
        let mut t = T::new();
        t.open(1);
        t.host(SkMsg::Caps { kinds: 0 });
        assert!(!t.d.offered() && !t.d.forwarding());
        let n = t.d.take_notices();
        assert!(matches!(&n[..], [Notice::Toast(s), Notice::Changed] if s.contains("Studio Mac stopped offering")), "{n:?}");
        assert_eq!(t.d.take_work(), vec![Work::Disconnect { channel: 1 }]);
    }

    /// Spike S4: the Windows agent closes the pipe instead of answering a binding it rejects.
    #[test]
    fn agent_closing_mid_request_fails_it_and_reconnects() {
        let login = pairs("login");
        let mut t = T::new();
        t.open(1);
        // A binding the agent accepts, answered with its wrapped SUCCESS.
        assert_eq!(t.request(1, &login[0].0), vec![Work::Request { channel: 1, bytes: login[0].0.clone() }]);
        t.d.agent_answer(1, &WRAPPED_SUCCESS, t.now);
        assert_eq!(t.host_gets(1), [0, 0, 0, 1, 6], "a plain SUCCESS for the host");
        // A second binding the agent rejects: no answer, the pipe closes.
        let bind2 = pairs("login_via_forwarded_hop")[0].0.clone();
        assert_eq!(t.request(1, &bind2), vec![Work::Request { channel: 1, bytes: bind2.clone() }]);
        t.d.agent_closed(1, t.now);
        assert_eq!(t.host_gets(1), FAILURE);
        assert_eq!(t.d.take_work(), vec![Work::Connect { channel: 1 }], "a fresh pipe connection");
        // The client's next request waits for it, then goes on; the login is shown unbound.
        assert_eq!(t.request(1, &login[1].0), vec![]);
        t.d.connected(1, true, t.now);
        assert_eq!(t.d.take_work(), vec![Work::Request { channel: 1, bytes: login[1].0.clone() }]);
        t.d.agent_answer(1, &login[1].1, t.now);
        t.host_gets(1);
        let w = t.request(1, &login[2].0);
        let [Work::Ask { text, .. }] = &w[..] else { panic!("{w:?}") };
        assert!(text.body.contains("unknown destination") && !text.offer_window, "{}", text.body);
    }

    #[test]
    fn answers_larger_than_the_window_go_in_parts() {
        let mut t = T::new();
        t.open(1);
        t.request(1, &[0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES]);
        // The largest identity list: 4 + AGENT_ANSWER_MAX bytes, 4 more than SK_WINDOW.
        let max = crate::seckey::agent::AGENT_ANSWER_MAX;
        let mut answer = (max as u32).to_be_bytes().to_vec();
        answer.push(SSH_AGENT_IDENTITIES_ANSWER);
        answer.extend([0, 0, 0, 0]);
        answer.resize(4 + max, 0);
        assert!(answer.len() as u64 > SK_WINDOW);
        t.d.agent_answer(1, &answer, t.now);
        let first = t.host_gets(1);
        assert_eq!(first.len() as u64, SK_WINDOW, "the window's worth");
        // Meanwhile the client's next request isn't read: nothing goes to the agent or is acked.
        t.control();
        t.host(data(1, &[0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES]));
        assert_eq!((t.d.take_work(), t.control()), (vec![], vec![]));
        // The host acks: the rest goes, then the next request.
        t.host(SkMsg::Ack { channel: 1, bytes: SK_WINDOW });
        assert_eq!(t.host_gets(1), answer[SK_WINDOW as usize..]);
        assert_eq!(t.d.take_work(), vec![Work::Request { channel: 1, bytes: vec![0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES] }]);
    }

    #[test]
    fn refused_requests_never_reach_the_agent_and_stay_bounded() {
        let lock = pairs("lock")[0].0.clone();
        let mut t = T::new();
        t.open(1);
        // A flood of refused requests while the host never acks: answers wait for the window,
        // and the host's bytes stop being consumed.
        let mut sent = 0usize;
        for _ in 0..200_000 {
            t.host(data(1, &lock));
            sent += lock.len();
            t.control(); // acks are written: the host stays within its window while we consume
            if !t.d.chans.contains_key(&1) {
                break;
            }
        }
        assert_eq!(t.d.take_work(), vec![Work::Disconnect { channel: 1 }], "nothing ever went to the agent");
        assert!(sent as u64 > 2 * SK_WINDOW, "our window filled, then the host overran its own: {sent}");
        assert!(!t.d.chans.contains_key(&1), "and was closed for it (reason 6)");
    }
}
