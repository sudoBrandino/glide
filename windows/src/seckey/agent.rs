//! The ssh-agent kind's filter (SECURITY_KEYS.md §3.3, §7.2–7.3; PROTOCOL.md §7.1 kind 1), sans-IO:
//! it sits between a channel's stream from the host (an `ssh` process on the Mac talking to the
//! socket Glide exposes there) and the local agent on the PC (the Windows OpenSSH agent), and
//! decides what reaches the agent.
//!
//! - **Allowed through:** `REQUEST_IDENTITIES`, `SIGN_REQUEST` (after the PC's user confirms it,
//!   `Action::Confirm`), and the extensions `session-bind@openssh.com` (recorded once the agent
//!   accepts it, for the dialog) and `query`.
//! - **Answered here with `SSH_AGENT_FAILURE`**, never forwarded: add, remove and remove-all
//!   identities, smartcard add/remove, lock and unlock, the protocol-1 messages, any other
//!   extension, unknown types, and sign requests it can't parse. A login whose session id or
//!   host key doesn't match the connection's last binding is not refused (OpenSSH's agent checks
//!   that only for destination-constrained keys, and a jump host older than OpenSSH 8.9 sends no
//!   `session-bind`): it is shown with an unknown destination and no allow window.
//! - **Bounded:** a request over `AGENT_REQUEST_MAX` or an answer over `AGENT_ANSWER_MAX`
//!   closes the channel; at most one request is with the agent or the user at a time (the next
//!   one waits in the buffer), so the answers keep the requests' order.
//! - **The Windows OpenSSH agent** (OpenSSH_for_Windows 10.4p1, measured in SECURITY_KEYS.md
//!   spike S4): it verifies `session-bind@openssh.com` (so a binding it accepted can be trusted
//!   for the dialog), but answers it with a SUCCESS wrapped in a second length prefix
//!   (`WRAPPED_SUCCESS`), which is taken as SUCCESS and passed on as a plain one; and on a binding
//!   it rejects, an extension it doesn't know or `query` it sends no answer and closes the pipe
//!   connection. The driver reports that with `agent_closed`: the request in flight gets
//!   `SSH_AGENT_FAILURE`, and the bindings, which belonged to that pipe connection, are forgotten
//!   before the driver connects a fresh one for the next request.
//!
//! What the confirmation shows comes only from the stream, never from the host's `SkOpen` label
//! (PROTOCOL.md §7.3): the key (type, SHA-256 fingerprint, and the comment from this connection's
//! identity list), what is being signed (an SSH login and its user, or an `SSHSIG` signature and
//! its namespace, e.g. `git`), and the destination host key the agent verified through
//! `session-bind@openssh.com`, with the forwarding hops before it. `known_host_names` names a host
//! key from the PC's own `known_hosts`.
//!
//! Message numbers and formats: draft-ietf-sshm-ssh-agent and OpenSSH's `PROTOCOL.agent`;
//! the userauth request is RFC 4252 §7, the `SSHSIG` blob OpenSSH's `PROTOCOL.sshsig`.

use std::collections::VecDeque;
use std::fmt;

use sha2::{Digest, Sha256};

use super::proto::{SK_CLOSE_IO, SK_CLOSE_POLICY};

pub const SSH_AGENT_FAILURE: u8 = 5;
pub const SSH_AGENT_SUCCESS: u8 = 6;
pub const SSH_AGENTC_REQUEST_IDENTITIES: u8 = 11;
pub const SSH_AGENT_IDENTITIES_ANSWER: u8 = 12;
pub const SSH_AGENTC_SIGN_REQUEST: u8 = 13;
pub const SSH_AGENT_SIGN_RESPONSE: u8 = 14;
pub const SSH_AGENTC_ADD_IDENTITY: u8 = 17;
pub const SSH_AGENTC_REMOVE_IDENTITY: u8 = 18;
pub const SSH_AGENTC_REMOVE_ALL_IDENTITIES: u8 = 19;
pub const SSH_AGENTC_ADD_SMARTCARD_KEY: u8 = 20;
pub const SSH_AGENTC_REMOVE_SMARTCARD_KEY: u8 = 21;
pub const SSH_AGENTC_LOCK: u8 = 22;
pub const SSH_AGENTC_UNLOCK: u8 = 23;
pub const SSH_AGENTC_ADD_ID_CONSTRAINED: u8 = 25;
pub const SSH_AGENTC_ADD_SMARTCARD_KEY_CONSTRAINED: u8 = 26;
pub const SSH_AGENTC_EXTENSION: u8 = 27;
pub const SSH_AGENT_EXTENSION_FAILURE: u8 = 28;
pub const SSH_AGENT_EXTENSION_RESPONSE: u8 = 29;

/// The extension that binds an agent connection to an SSH session (OpenSSH agent restriction).
pub const EXT_SESSION_BIND: &str = "session-bind@openssh.com";
/// The extension that lists the agent's extensions.
pub const EXT_QUERY: &str = "query";

/// Largest request (length field) from the host. Generous: a sign request for a login or an
/// `SSHSIG` is well under 2 KiB; key material, which can be larger, is never forwarded anyway.
pub const AGENT_REQUEST_MAX: usize = 64 << 10;
/// Largest answer (length field) from the agent: OpenSSH's own limit (`AGENT_MAX_LEN`), room for
/// a long identity list with certificates.
pub const AGENT_ANSWER_MAX: usize = 256 << 10;
/// Bindings kept per connection (OpenSSH's agent keeps 16, `AGENT_MAX_SESSION_IDS`); more are
/// refused.
pub const MAX_BINDINGS: usize = 16;
/// Identities remembered from an identity list, for comments.
const MAX_IDENTITIES: usize = 256;

/// The `SSH_AGENT_FAILURE` message, framed.
pub const FAILURE: [u8; 5] = [0, 0, 0, 1, SSH_AGENT_FAILURE];
/// The `SSH_AGENT_SUCCESS` message, framed.
pub const SUCCESS: [u8; 5] = [0, 0, 0, 1, SSH_AGENT_SUCCESS];
/// How the Windows OpenSSH agent (10.4p1) answers an accepted `session-bind@openssh.com`: a frame
/// of length 5 holding a framed `SSH_AGENT_SUCCESS` (an extra uint32 length in front of it).
/// Accepted as SUCCESS for a binding or `query`, and passed on to the host as plain `SUCCESS`.
pub const WRAPPED_SUCCESS: [u8; 9] = [0, 0, 0, 5, 0, 0, 0, 1, SSH_AGENT_SUCCESS];

/// A public key as the agent protocol carries it (the SSH wire blob).
#[derive(Clone, PartialEq, Eq)]
pub struct KeyId {
    /// The key's type string, e.g. `ssh-ed25519`, `sk-ssh-ed25519@openssh.com`,
    /// `ecdsa-sha2-nistp256-cert-v01@openssh.com`.
    pub key_type: String,
    /// The blob.
    pub blob: Vec<u8>,
}

impl KeyId {
    /// None if `blob` doesn't start with a type string.
    pub fn from_blob(blob: &[u8]) -> Option<KeyId> {
        let key_type = Wire::new(blob).string()?;
        Some(KeyId { key_type: String::from_utf8_lossy(key_type).into_owned(), blob: blob.to_vec() })
    }

    /// `SHA256:` + unpadded base64 of the blob's SHA-256, as `ssh-keygen -l` prints it.
    pub fn fingerprint(&self) -> String {
        format!("SHA256:{}", base64(&Sha256::digest(&self.blob), false))
    }

    /// A security key (FIDO) key type: signing it needs a touch on the key, as configured.
    pub fn is_security_key(&self) -> bool {
        self.key_type.starts_with("sk-")
    }
}

impl fmt::Debug for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.key_type, self.fingerprint())
    }
}

/// One `session-bind@openssh.com` the agent accepted on this connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hop {
    /// The server's host key: the agent checked the server signed the session id with it.
    pub host_key: KeyId,
    /// The SSH session's id (exchange hash).
    pub session_id: Vec<u8>,
    /// Bound for agent forwarding to that server (`ssh -A`), not for logging in to it.
    pub forwarding: bool,
}

/// What a sign request signs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// An SSH login (an RFC 4252 `publickey` userauth request).
    Login {
        /// The user it logs in as (unchecked text from the request).
        user: String,
        /// The request names the server's host key (`publickey-hostbound-v00@openssh.com`).
        hostbound: bool,
        /// The request's session id matches the connection's last binding, so the destination is
        /// that binding's host key.
        bound: bool,
    },
    /// An `SSHSIG` signature (`ssh-keygen -Y sign`, git commit signing) in this namespace.
    Sshsig { namespace: String },
    /// Data in neither format (e.g. `ssh-keygen -s` certifying with an agent key).
    Other { len: usize },
}

/// A sign request waiting for the PC's user (`Action::Confirm`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignRequest {
    pub key: KeyId,
    /// The key's comment from this connection's identity list, if it listed the key.
    pub comment: Option<String>,
    pub purpose: Purpose,
    /// This connection's bindings, oldest first: a forwarding hop to each server, then (for a
    /// login) the server being logged in to. Empty when the client didn't bind the connection or
    /// the agent doesn't support it: the destination is unknown.
    pub hops: Vec<Hop>,
    /// `SSH_AGENT_RSA_SHA2_256` (2) / `_512` (4).
    pub flags: u32,
}

impl SignRequest {
    /// The server a login goes to, as verified through `session-bind`: the last binding, when the
    /// login's session id matches it.
    pub fn destination(&self) -> Option<&KeyId> {
        match self.purpose {
            Purpose::Login { bound: true, .. } => self.hops.last().map(|h| &h.host_key),
            _ => None,
        }
    }

    /// The forwarding hops the request came through (servers holding a forwarded agent), oldest
    /// first: every binding but a login's own destination.
    pub fn via(&self) -> &[Hop] {
        match self.destination() {
            Some(_) => &self.hops[..self.hops.len() - 1],
            None => &self.hops,
        }
    }
}

/// What the driver does next (`AgentFilter::poll`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Write this framed message to the local agent.
    ToAgent(Vec<u8>),
    /// Send this framed message back to the host (on the channel).
    ToHost(Vec<u8>),
    /// Ask the user (through `confirm::ConfirmPolicy` and the dialog), then call `decide`.
    Confirm(SignRequest),
    /// Close the channel with this reason (`SK_CLOSE_*`); the filter is done.
    Close { reason: u8, detail: String },
}

#[derive(Debug)]
enum State {
    /// No request outstanding: the next one from the host is processed.
    Idle,
    /// A sign request waits for `decide`; the framed request is kept to forward.
    Confirming(Vec<u8>),
    /// A request is with the agent; its answer must be one of these.
    Agent(Expect),
    /// Closed: everything is ignored.
    Closed,
}

#[derive(Debug)]
enum Expect {
    Identities,
    Sign,
    Bind(Hop),
    Query,
}

/// One agent connection's filter (see the module comment).
pub struct AgentFilter {
    from_host: Vec<u8>,
    from_agent: Vec<u8>,
    state: State,
    out: VecDeque<Action>,
    /// (blob, comment) from this connection's identity lists.
    identities: Vec<(Vec<u8>, String)>,
    hops: Vec<Hop>,
}

impl Default for AgentFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentFilter {
    pub fn new() -> AgentFilter {
        AgentFilter { from_host: Vec::new(), from_agent: Vec::new(), state: State::Idle, out: VecDeque::new(), identities: Vec::new(), hops: Vec::new() }
    }

    /// How many more bytes from the host the filter takes now (its buffer holds one request, plus
    /// what the next one has sent so far). The driver consumes the channel only this far, so the
    /// host's window stalls while a request waits, and while a reply the filter wrote itself
    /// (`SSH_AGENT_FAILURE`) is still queued, so a flood of refused requests can't pile up replies.
    pub fn host_room(&self) -> usize {
        if self.out.iter().any(|a| matches!(a, Action::ToHost(_))) {
            return 0;
        }
        match self.state {
            State::Closed => 0,
            _ => (4 + AGENT_REQUEST_MAX).saturating_sub(self.from_host.len()),
        }
    }

    /// How many more bytes from the agent the filter takes now.
    pub fn agent_room(&self) -> usize {
        match self.state {
            State::Closed => 0,
            _ => (4 + AGENT_ANSWER_MAX).saturating_sub(self.from_agent.len()),
        }
    }

    /// Stream bytes from the host (at most `host_room`; the rest is dropped).
    pub fn push_host(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(self.host_room());
        self.from_host.extend_from_slice(&bytes[..n]);
        self.process();
    }

    /// Bytes the local agent wrote (at most `agent_room`; the rest is dropped).
    pub fn push_agent(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(self.agent_room());
        self.from_agent.extend_from_slice(&bytes[..n]);
        self.process();
    }

    /// The user's answer to the pending `Action::Confirm`: forward the request, or refuse it with
    /// `SSH_AGENT_FAILURE`. Ignored when nothing is pending.
    pub fn decide(&mut self, allow: bool) {
        let State::Confirming(req) = std::mem::replace(&mut self.state, State::Idle) else { return };
        if allow {
            self.out.push_back(Action::ToAgent(req));
            self.state = State::Agent(Expect::Sign);
        } else {
            self.out.push_back(Action::ToHost(FAILURE.to_vec()));
        }
        self.process();
    }

    /// The local agent closed the connection (end of file or a broken pipe), or it can't be
    /// written any more. The Windows OpenSSH agent does that instead of answering a binding it
    /// rejects, an unknown extension or `query` (spike S4). A request in flight gets
    /// `SSH_AGENT_FAILURE`, and a binding it carried is not recorded; the bindings the agent
    /// accepted before are forgotten too, since they belonged to the closed connection (the next
    /// one starts unbound, so a login is shown with an unknown destination). The driver connects
    /// a fresh agent connection for the next request. Ignored once the filter is closed.
    pub fn agent_closed(&mut self) {
        match self.state {
            State::Closed => return,
            State::Agent(_) => {
                self.state = State::Idle;
                self.out.push_back(Action::ToHost(FAILURE.to_vec()));
            }
            State::Idle | State::Confirming(_) => {}
        }
        self.from_agent.clear();
        self.hops.clear();
        self.process();
    }

    /// A request is with the agent (forwarded, its answer not in yet).
    pub fn with_agent(&self) -> bool {
        matches!(self.state, State::Agent(_))
    }

    /// A request is with the user or the agent.
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Confirming(_) | State::Agent(_))
    }

    pub fn poll(&mut self) -> Option<Action> {
        self.out.pop_front()
    }

    fn close(&mut self, reason: u8, detail: &str) {
        self.state = State::Closed;
        self.from_host = Vec::new();
        self.from_agent = Vec::new();
        self.out.push_back(Action::Close { reason, detail: detail.into() });
    }

    fn process(&mut self) {
        loop {
            match self.state {
                State::Closed => return,
                State::Confirming(_) => {
                    if !self.from_agent.is_empty() {
                        self.close(SK_CLOSE_IO, "unexpected agent answer");
                    }
                    return;
                }
                State::Agent(_) => match take_frame(&mut self.from_agent, AGENT_ANSWER_MAX) {
                    Frame::Incomplete => return,
                    Frame::Bad => return self.close(SK_CLOSE_IO, "bad agent answer"),
                    Frame::Ok(frame) => self.on_answer(frame),
                },
                State::Idle => {
                    if !self.from_agent.is_empty() {
                        return self.close(SK_CLOSE_IO, "unexpected agent answer");
                    }
                    match take_frame(&mut self.from_host, AGENT_REQUEST_MAX) {
                        Frame::Incomplete => return,
                        Frame::Bad => return self.close(SK_CLOSE_POLICY, "agent request too large"),
                        Frame::Ok(frame) => self.on_request(frame),
                    }
                }
            }
        }
    }

    fn on_request(&mut self, frame: Vec<u8>) {
        let body = &frame[5..];
        match frame[4] {
            SSH_AGENTC_REQUEST_IDENTITIES => self.forward(frame, Expect::Identities),
            SSH_AGENTC_SIGN_REQUEST => match self.sign_request(body) {
                Some(req) => {
                    self.out.push_back(Action::Confirm(req));
                    self.state = State::Confirming(frame);
                }
                None => self.refuse(),
            },
            SSH_AGENTC_EXTENSION => {
                let mut w = Wire::new(body);
                match w.string() {
                    Some(name) if name == EXT_SESSION_BIND.as_bytes() => match parse_bind(&mut w) {
                        Some(hop) if self.hops.len() < MAX_BINDINGS => self.forward(frame, Expect::Bind(hop)),
                        _ => self.refuse(),
                    },
                    Some(name) if name == EXT_QUERY.as_bytes() => self.forward(frame, Expect::Query),
                    _ => self.refuse(),
                }
            }
            // Key management, lock/unlock, protocol 1 and anything unknown never reach the agent.
            _ => self.refuse(),
        }
    }

    fn forward(&mut self, frame: Vec<u8>, expect: Expect) {
        self.out.push_back(Action::ToAgent(frame));
        self.state = State::Agent(expect);
    }

    fn refuse(&mut self) {
        self.out.push_back(Action::ToHost(FAILURE.to_vec()));
    }

    fn on_answer(&mut self, mut frame: Vec<u8>) {
        let State::Agent(expect) = std::mem::replace(&mut self.state, State::Idle) else { unreachable!() };
        if matches!(expect, Expect::Bind(_)) && frame == WRAPPED_SUCCESS {
            frame = SUCCESS.to_vec(); // the Windows agent's SUCCESS (spike S4), passed on plain
        }
        let t = frame[4];
        let ok = match expect {
            Expect::Identities => {
                if t == SSH_AGENT_IDENTITIES_ANSWER {
                    self.remember_identities(&frame[5..]);
                }
                matches!(t, SSH_AGENT_IDENTITIES_ANSWER | SSH_AGENT_FAILURE)
            }
            Expect::Sign => matches!(t, SSH_AGENT_SIGN_RESPONSE | SSH_AGENT_FAILURE),
            Expect::Bind(hop) => {
                // OpenSSH accepts a repeated bind (same session and key) without recording it again.
                if t == SSH_AGENT_SUCCESS && !self.hops.iter().any(|h| h.session_id == hop.session_id && h.host_key.blob == hop.host_key.blob) {
                    self.hops.push(hop);
                }
                matches!(t, SSH_AGENT_SUCCESS | SSH_AGENT_FAILURE | SSH_AGENT_EXTENSION_FAILURE)
            }
            Expect::Query => matches!(t, SSH_AGENT_SUCCESS | SSH_AGENT_FAILURE | SSH_AGENT_EXTENSION_FAILURE | SSH_AGENT_EXTENSION_RESPONSE),
        };
        if ok {
            self.out.push_back(Action::ToHost(frame));
        } else {
            self.close(SK_CLOSE_IO, "unexpected agent answer");
        }
    }

    fn remember_identities(&mut self, body: &[u8]) {
        let mut w = Wire::new(body);
        let Some(n) = w.u32() else { return };
        for _ in 0..n.min(MAX_IDENTITIES as u32) {
            let (Some(blob), Some(comment)) = (w.string(), w.string()) else { return };
            if self.identities.len() >= MAX_IDENTITIES {
                self.identities.remove(0);
            }
            self.identities.retain(|(b, _)| b != blob);
            self.identities.push((blob.to_vec(), String::from_utf8_lossy(comment).into_owned()));
        }
    }

    /// Parse a `SIGN_REQUEST` body (string key blob, string data, uint32 flags). None (refused)
    /// if it doesn't parse. A login is `bound` only when its session id (and host key, if it
    /// names one) match the connection's last binding; otherwise its destination is unknown.
    fn sign_request(&self, body: &[u8]) -> Option<SignRequest> {
        let mut w = Wire::new(body);
        let key = KeyId::from_blob(w.string()?)?;
        let data = w.string()?;
        let flags = w.u32()?;
        let purpose = match parse_userauth(data, &key) {
            Some((session_id, user, host_key)) => {
                let bound = self.hops.last().is_some_and(|last| {
                    last.session_id == session_id && host_key.as_ref().is_none_or(|k| k.blob == last.host_key.blob)
                });
                Purpose::Login { user, hostbound: host_key.is_some(), bound }
            }
            None => match parse_sshsig(data) {
                Some(namespace) => Purpose::Sshsig { namespace },
                None => Purpose::Other { len: data.len() },
            },
        };
        let comment = self.identities.iter().find(|(b, _)| *b == key.blob).map(|(_, c)| c.clone());
        Some(SignRequest { key, comment, purpose, hops: self.hops.clone(), flags })
    }
}

enum Frame {
    Ok(Vec<u8>),
    Incomplete,
    /// Length 0 or over the cap.
    Bad,
}

/// The next whole `u32 length || type || body` message in `buf`, taken out of it.
fn take_frame(buf: &mut Vec<u8>, max: usize) -> Frame {
    let Some(len) = buf.get(..4).map(|b| u32::from_be_bytes(b.try_into().unwrap()) as usize) else { return Frame::Incomplete };
    if len == 0 || len > max {
        return Frame::Bad;
    }
    if buf.len() < 4 + len {
        return Frame::Incomplete;
    }
    Frame::Ok(buf.drain(..4 + len).collect())
}

/// `session-bind@openssh.com` after its name: string hostkey, string session identifier,
/// string signature, bool is_forwarding.
fn parse_bind(w: &mut Wire) -> Option<Hop> {
    let host_key = KeyId::from_blob(w.string()?)?;
    let session_id = w.string()?.to_vec();
    w.string()?;
    let forwarding = w.u8()? != 0;
    Some(Hop { host_key, session_id, forwarding })
}

/// An RFC 4252 §7 `publickey` userauth request for `key`: (session id, user, the host key of
/// `publickey-hostbound-v00@openssh.com`).
fn parse_userauth(data: &[u8], key: &KeyId) -> Option<(Vec<u8>, String, Option<KeyId>)> {
    const SSH2_MSG_USERAUTH_REQUEST: u8 = 50;
    let mut w = Wire::new(data);
    let session_id = w.string()?.to_vec();
    if w.u8()? != SSH2_MSG_USERAUTH_REQUEST {
        return None;
    }
    let user = String::from_utf8_lossy(w.string()?).into_owned();
    w.string()?; // service, "ssh-connection"
    let method = w.string()?;
    let hostbound = match method {
        b"publickey" => false,
        b"publickey-hostbound-v00@openssh.com" => true,
        _ => return None,
    };
    if w.u8()? == 0 {
        return None; // a query without a signature is never sent to an agent
    }
    w.string()?; // algorithm
    if w.string()? != key.blob {
        return None;
    }
    let host_key = if hostbound { Some(KeyId::from_blob(w.string()?)?) } else { None };
    w.done().then_some((session_id, user, host_key))
}

/// The namespace of an `SSHSIG` signed-data blob: "SSHSIG", string namespace, string reserved,
/// string hash_algorithm, string H(message).
fn parse_sshsig(data: &[u8]) -> Option<String> {
    let rest = data.strip_prefix(b"SSHSIG")?;
    let mut w = Wire::new(rest);
    let namespace = String::from_utf8_lossy(w.string()?).into_owned();
    w.string()?;
    w.string()?;
    w.string()?;
    w.done().then_some(namespace)
}

/// The host names `known_hosts` gives `host_key` (plain entries only: hashed ones can't be read
/// back, `@revoked` and `@cert-authority` lines are skipped). The viewer reads the PC's own file,
/// which the host can't influence.
pub fn known_host_names(known_hosts: &str, host_key: &KeyId) -> Vec<String> {
    let mut names = Vec::new();
    for line in known_hosts.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('@') {
            continue;
        }
        let mut f = line.split_whitespace();
        let (Some(hosts), Some(_key_type), Some(b64)) = (f.next(), f.next(), f.next()) else { continue };
        if hosts.starts_with("|1|") || unbase64(b64).as_deref() != Some(&host_key.blob[..]) {
            continue;
        }
        for h in hosts.split(',') {
            if !h.is_empty() && !h.starts_with('!') && !names.iter().any(|n| n == h) {
                names.push(h.to_string());
            }
        }
    }
    names
}

/// A reader of SSH wire types (RFC 4251 §5).
struct Wire<'a> {
    b: &'a [u8],
}

impl<'a> Wire<'a> {
    fn new(b: &'a [u8]) -> Self {
        Wire { b }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.b.len() < n {
            return None;
        }
        let (h, t) = self.b.split_at(n);
        self.b = t;
        Some(h)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn string(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn done(&self) -> bool {
        self.b.is_empty()
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64, with or without `=` padding.
pub(crate) fn base64(b: &[u8], pad: bool) -> String {
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..=c.len() {
            s.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
        if pad {
            s.extend(std::iter::repeat_n('=', 3 - c.len()));
        }
    }
    s
}

/// Standard base64 (padding optional); None on anything else.
fn unbase64(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for ch in s.bytes() {
        let v = B64.iter().position(|&c| c == ch)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    (bits < 6).then_some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::Value;

    pub(crate) fn fixtures() -> Value {
        serde_json::from_str(include_str!("agent-fixtures.json")).unwrap()
    }

    /// A captured conversation: (request bytes, answer bytes) per round trip, in order.
    fn conversation(name: &str) -> Vec<(bool, Vec<u8>)> {
        fixtures()["conversations"][name].as_array().unwrap().iter().map(|e| (e["dir"] == "request", crate::util::unhex(e["hex"].as_str().unwrap()))).collect()
    }

    fn requests(name: &str) -> Vec<Vec<u8>> {
        conversation(name).into_iter().filter(|(r, _)| *r).map(|(_, b)| b).collect()
    }

    fn answers(name: &str) -> Vec<Vec<u8>> {
        conversation(name).into_iter().filter(|(r, _)| !*r).map(|(_, b)| b).collect()
    }

    fn drain(f: &mut AgentFilter) -> Vec<Action> {
        std::iter::from_fn(|| f.poll()).collect()
    }

    /// Replay a captured conversation through the filter, allowing every sign request; returns
    /// the confirmations it asked for. Asserts the filter forwards each request unchanged and
    /// passes each answer back unchanged.
    fn replay(name: &str) -> (AgentFilter, Vec<SignRequest>) {
        let mut f = AgentFilter::new();
        let mut asked = Vec::new();
        for (request, bytes) in conversation(name) {
            if request {
                f.push_host(&bytes);
                let mut acts = drain(&mut f);
                if let [Action::Confirm(req)] = &acts[..] {
                    asked.push(req.clone());
                    f.decide(true);
                    acts = drain(&mut f);
                }
                assert_eq!(acts, vec![Action::ToAgent(bytes.clone())], "{name}: request forwarded as is");
            } else {
                f.push_agent(&bytes);
                assert_eq!(drain(&mut f), vec![Action::ToHost(bytes.clone())], "{name}: answer passed back as is");
            }
            assert!(!f.busy() || request);
        }
        (f, asked)
    }

    fn user_key() -> (String, String) {
        let v = fixtures();
        (v["user_key"]["fingerprint"].as_str().unwrap().into(), v["user_key"]["comment"].as_str().unwrap().into())
    }

    #[test]
    fn identity_list_passes_and_names_the_key() {
        let (f, asked) = replay("list");
        assert!(asked.is_empty());
        let (fp, comment) = user_key();
        assert_eq!(f.identities.len(), 1);
        assert_eq!(f.identities[0].1, comment);
        assert_eq!(KeyId::from_blob(&f.identities[0].0).unwrap().fingerprint(), fp, "matches ssh-keygen -l");
    }

    #[test]
    fn git_signature_asks_with_the_namespace() {
        let (_, asked) = replay("sshsig_git");
        let (fp, comment) = user_key();
        let [req] = &asked[..] else { panic!("{asked:?}") };
        assert_eq!(req.key.key_type, "ssh-ed25519");
        assert_eq!(req.key.fingerprint(), fp);
        assert_eq!(req.comment.as_deref(), Some(comment.as_str()));
        assert_eq!(req.purpose, Purpose::Sshsig { namespace: "git".into() });
        assert!(req.hops.is_empty() && req.destination().is_none());
    }

    #[test]
    fn login_shows_the_bound_destination() {
        let v = fixtures();
        let (_, asked) = replay("login");
        let [req] = &asked[..] else { panic!("{asked:?}") };
        assert_eq!(req.purpose, Purpose::Login { user: v["user"].as_str().unwrap().into(), hostbound: true, bound: true });
        let dest = req.destination().unwrap();
        assert_eq!(dest.fingerprint(), v["host_key"]["fingerprint"].as_str().unwrap());
        assert!(req.via().is_empty() && !req.hops[0].forwarding);
        assert_eq!(known_host_names(v["known_hosts"].as_str().unwrap(), dest), vec!["[127.0.0.1]:22999"]);
        assert_eq!(req.comment.as_deref(), Some(user_key().1.as_str()));
    }

    #[test]
    fn login_through_a_forwarded_agent_lists_the_hop() {
        let v = fixtures();
        let (_, asked) = replay("login_via_forwarded_hop");
        let [req] = &asked[..] else { panic!("{asked:?}") };
        assert_eq!(req.hops.len(), 2);
        assert!(req.hops[0].forwarding && !req.hops[1].forwarding);
        assert_eq!(req.via().len(), 1);
        assert_eq!(req.destination().unwrap().fingerprint(), v["host_key"]["fingerprint"].as_str().unwrap());
        // The forwarded connection that only lists keys binds once, for forwarding.
        let (f, _) = replay("forwarded_list");
        assert_eq!(f.hops.len(), 1);
        assert!(f.hops[0].forwarding);
    }

    #[test]
    fn key_management_is_refused_here() {
        for name in ["lock", "unlock", "remove", "add", "remove_all"] {
            let mut f = AgentFilter::new();
            for req in requests(name) {
                f.push_host(&req);
                assert_eq!(drain(&mut f), vec![Action::ToHost(FAILURE.to_vec())], "{name} type {}", req[4]);
                assert!(!f.busy());
            }
        }
        // The legacy remove-all (protocol 1, type 9) that ssh-add -D also sends is among them.
        assert_eq!(requests("remove_all")[1][4], 9);
        // Smartcard and constrained adds, unknown types, other extensions.
        let ext = |name: &str| {
            let mut m = vec![0, 0, 0, 0, SSH_AGENTC_EXTENSION];
            m.extend((name.len() as u32).to_be_bytes());
            m.extend(name.as_bytes());
            let n = (m.len() - 4) as u32;
            m[..4].copy_from_slice(&n.to_be_bytes());
            m
        };
        let mut f = AgentFilter::new();
        let mut msgs: Vec<Vec<u8>> = [SSH_AGENTC_ADD_SMARTCARD_KEY, SSH_AGENTC_REMOVE_SMARTCARD_KEY, SSH_AGENTC_ADD_ID_CONSTRAINED, SSH_AGENTC_ADD_SMARTCARD_KEY_CONSTRAINED, 1, 99, 255]
            .iter()
            .map(|&t| vec![0, 0, 0, 1, t])
            .collect();
        msgs.push(ext("restrict-destination-v00@openssh.com"));
        msgs.push(ext(EXT_SESSION_BIND)); // too short to parse
        msgs.push(vec![0, 0, 0, 1, SSH_AGENTC_EXTENSION]);
        let mut replies = Vec::new();
        for m in &msgs {
            f.push_host(m);
            replies.extend(drain(&mut f));
        }
        assert_eq!(replies, vec![Action::ToHost(FAILURE.to_vec()); 10]);
        // A reply the filter wrote itself holds the host back until it is taken.
        f.push_host(&[0, 0, 0, 1, 99]);
        assert_eq!(f.host_room(), 0, "a FAILURE is queued");
        f.push_host(&[0, 0, 0, 1, 99]);
        assert_eq!(drain(&mut f), vec![Action::ToHost(FAILURE.to_vec())], "the second push was not taken");
        f.push_host(&ext(EXT_QUERY));
        assert_eq!(drain(&mut f), vec![Action::ToAgent(ext(EXT_QUERY))]);
    }

    #[test]
    fn deny_answers_failure_and_requests_stay_in_order() {
        let reqs = requests("sshsig_git");
        let answers = answers("sshsig_git");
        let mut f = AgentFilter::new();
        // The client pipelines: identities, sign, then a lock, all in one write split oddly.
        let all: Vec<u8> = [reqs[0].clone(), reqs[1].clone(), requests("lock")[0].clone()].concat();
        for chunk in all.chunks(7) {
            f.push_host(chunk);
        }
        assert_eq!(drain(&mut f), vec![Action::ToAgent(reqs[0].clone())], "one request at a time");
        f.push_agent(&answers[0][..10]);
        assert_eq!(drain(&mut f), vec![]);
        f.push_agent(&answers[0][10..]);
        let acts = drain(&mut f);
        assert_eq!(acts[0], Action::ToHost(answers[0].clone()));
        assert!(matches!(acts[1], Action::Confirm(_)) && acts.len() == 2);
        assert!(f.busy());
        f.decide(false);
        assert_eq!(drain(&mut f), vec![Action::ToHost(FAILURE.to_vec()), Action::ToHost(FAILURE.to_vec())], "denied sign, then the refused lock");
        f.decide(true);
        assert_eq!(drain(&mut f), vec![], "nothing pending");
    }

    #[test]
    fn session_mismatch_is_an_unknown_destination_and_bindings_count_only_once_accepted() {
        let login = conversation("login");
        let mut f = AgentFilter::new();
        f.push_host(&login[0].1); // session-bind
        drain(&mut f);
        f.push_agent(&FAILURE); // an agent without session-bind
        assert_eq!(drain(&mut f), vec![Action::ToHost(FAILURE.to_vec())]);
        assert!(f.hops.is_empty(), "not recorded");
        f.push_host(&login[2].1);
        f.push_agent(&login[3].1);
        drain(&mut f);
        f.push_host(&login[4].1); // the login's sign request
        let [Action::Confirm(req)] = &drain(&mut f)[..] else { panic!() };
        assert!(matches!(req.purpose, Purpose::Login { bound: false, .. }) && req.destination().is_none(), "unknown destination");
        f.decide(false);
        drain(&mut f);

        // Bound to another session (a jump host that sends no session-bind): asked, with an
        // unknown destination, never refused outright.
        let fwd = conversation("login_via_forwarded_hop");
        let mut f = AgentFilter::new();
        f.push_host(&fwd[0].1);
        f.push_agent(&fwd[1].1);
        drain(&mut f);
        f.push_host(&login[4].1);
        let [Action::Confirm(req)] = &drain(&mut f)[..] else { panic!() };
        assert!(matches!(req.purpose, Purpose::Login { bound: false, .. }) && req.destination().is_none());
        assert_eq!(req.via().len(), 1, "the forwarding hop is still shown");

        // A repeated bind is recorded once.
        let mut f = AgentFilter::new();
        for _ in 0..2 {
            f.push_host(&fwd[0].1);
            f.push_agent(&fwd[1].1);
            drain(&mut f);
        }
        assert_eq!(f.hops.len(), 1);
    }

    /// Spike S4 (OpenSSH_for_Windows 10.4p1, the owner's PC): the agent wraps its SUCCESS for an
    /// accepted binding in a second length prefix, and closes the pipe connection instead of
    /// answering a binding it rejects (or an unknown extension, or `query`).
    #[test]
    fn windows_agent_quirks() {
        let login = conversation("login");
        let wrapped = [0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x01, 0x06];
        assert_eq!(WRAPPED_SUCCESS, wrapped);
        // An accepted binding: the wrapped SUCCESS counts, and the host gets a plain one.
        let mut f = AgentFilter::new();
        f.push_host(&login[0].1);
        assert_eq!(drain(&mut f), vec![Action::ToAgent(login[0].1.clone())]);
        f.push_agent(&wrapped);
        assert_eq!(drain(&mut f), vec![Action::ToHost(vec![0x00, 0x00, 0x00, 0x01, 0x06])]);
        assert_eq!(f.hops.len(), 1, "recorded: the agent verified the binding");
        f.push_host(&login[2].1);
        f.push_agent(&login[3].1);
        drain(&mut f);
        f.push_host(&login[4].1);
        let [Action::Confirm(req)] = &drain(&mut f)[..] else { panic!() };
        assert!(req.destination().is_some(), "the login is shown with its verified server");
        f.decide(false);
        drain(&mut f);
        // Only a binding may be answered so (S4 saw it only there): for `query` it is wrong.
        let mut q = vec![0, 0, 0, 10, SSH_AGENTC_EXTENSION, 0, 0, 0, 5];
        q.extend(b"query");
        f.push_host(&q);
        assert_eq!(drain(&mut f), vec![Action::ToAgent(q.clone())]);
        f.push_agent(&wrapped);
        assert!(matches!(f.poll(), Some(Action::Close { reason: SK_CLOSE_IO, .. })));
        let mut f = AgentFilter::new();
        // And for an identity list.
        f.push_host(&[0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES]);
        drain(&mut f);
        f.push_agent(&wrapped);
        assert!(matches!(f.poll(), Some(Action::Close { reason: SK_CLOSE_IO, .. })));

        // A rejected binding: no answer, the pipe closes. The host gets FAILURE, no hop is
        // recorded, and the bindings of the old pipe connection are gone.
        let fwd = conversation("login_via_forwarded_hop");
        let mut f = AgentFilter::new();
        f.push_host(&fwd[0].1);
        f.push_agent(&wrapped);
        drain(&mut f);
        assert_eq!(f.hops.len(), 1);
        f.push_host(&login[0].1);
        assert_eq!(drain(&mut f), vec![Action::ToAgent(login[0].1.clone())]);
        assert!(f.with_agent());
        f.agent_closed();
        assert_eq!(drain(&mut f), vec![Action::ToHost(FAILURE.to_vec())]);
        assert!(f.hops.is_empty() && !f.busy());
        // The client's next request goes on (to the fresh pipe connection the driver opens).
        f.push_host(&login[4].1);
        let [Action::Confirm(req)] = &drain(&mut f)[..] else { panic!() };
        assert!(req.destination().is_none() && req.hops.is_empty(), "unbound now: unknown destination");
        f.decide(true);
        assert_eq!(drain(&mut f), vec![Action::ToAgent(login[4].1.clone())]);
        // The agent going away during a signature: FAILURE for it too.
        f.agent_closed();
        assert_eq!(drain(&mut f), vec![Action::ToHost(FAILURE.to_vec())]);
        // Closed while idle: nothing to answer.
        f.agent_closed();
        assert_eq!(f.poll(), None);
        // With the client's next request waiting behind the one in flight: that one is answered
        // FAILURE and the next goes on at once.
        f.push_host(&[0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES]);
        assert_eq!(drain(&mut f), vec![Action::ToAgent(vec![0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES])]);
        let both = [[0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES], [0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES]].concat();
        f.push_host(&both[..5]);
        f.agent_closed();
        assert_eq!(drain(&mut f), vec![Action::ToHost(FAILURE.to_vec()), Action::ToAgent(both[..5].to_vec())], "the waiting request is forwarded next");
        // Once closed, nothing more happens.
        let mut f = AgentFilter::new();
        f.push_host(&[0, 0, 0, 0]);
        drain(&mut f);
        f.agent_closed();
        assert_eq!(f.poll(), None);
    }

    #[test]
    fn sizes_and_unexpected_answers_close() {
        let mut f = AgentFilter::new();
        f.push_host(&((AGENT_REQUEST_MAX as u32 + 1).to_be_bytes()));
        assert_eq!(drain(&mut f), vec![Action::Close { reason: SK_CLOSE_POLICY, detail: "agent request too large".into() }]);
        assert_eq!((f.host_room(), f.agent_room()), (0, 0));
        f.push_host(&[0, 0, 0, 1, 11]);
        assert_eq!(f.poll(), None, "closed");

        let mut f = AgentFilter::new();
        f.push_host(&[0, 0, 0, 0]);
        assert!(matches!(f.poll(), Some(Action::Close { reason: SK_CLOSE_POLICY, .. })), "zero length");

        let mut f = AgentFilter::new();
        f.push_agent(&FAILURE);
        assert!(matches!(f.poll(), Some(Action::Close { reason: SK_CLOSE_IO, .. })), "answer with nothing asked");

        let mut f = AgentFilter::new();
        f.push_host(&requests("sshsig_git")[1]);
        assert!(matches!(f.poll(), Some(Action::Confirm(_))));
        f.push_agent(&answers("sshsig_git")[1]);
        assert!(matches!(f.poll(), Some(Action::Close { reason: SK_CLOSE_IO, .. })), "an answer before the request was forwarded");

        let mut f = AgentFilter::new();
        f.push_host(&[0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES]);
        drain(&mut f);
        f.push_agent(&[0, 0, 0, 1, SSH_AGENT_SIGN_RESPONSE]);
        assert!(matches!(f.poll(), Some(Action::Close { reason: SK_CLOSE_IO, .. })), "wrong answer type");

        let mut f = AgentFilter::new();
        f.push_host(&[0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES]);
        drain(&mut f);
        f.push_agent(&((AGENT_ANSWER_MAX as u32 + 1).to_be_bytes()));
        assert!(matches!(f.poll(), Some(Action::Close { reason: SK_CLOSE_IO, .. })));

        // The buffer holds at most one maximal request.
        let mut f = AgentFilter::new();
        f.push_host(&[0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES]);
        assert_eq!(f.host_room(), 4 + AGENT_REQUEST_MAX);
        f.push_host(&[0xAA; 10]); // the start of a (bad) next request waits behind the first
        assert_eq!(f.host_room(), 4 + AGENT_REQUEST_MAX - 10);
    }

    #[test]
    fn malformed_sign_requests_are_refused() {
        let good = requests("sshsig_git")[1].clone();
        let mut bad = good.clone();
        bad.truncate(good.len() - 1); // flags cut short
        let n = (bad.len() - 4) as u32;
        bad[..4].copy_from_slice(&n.to_be_bytes());
        let mut f = AgentFilter::new();
        f.push_host(&bad);
        assert_eq!(drain(&mut f), vec![Action::ToHost(FAILURE.to_vec())]);
        // A key blob without a type string.
        f.push_host(&[0, 0, 0, 9, SSH_AGENTC_SIGN_REQUEST, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(drain(&mut f), vec![Action::ToHost(FAILURE.to_vec())]);
    }

    #[test]
    fn base64_round_trips() {
        for (raw, enc) in [(&b""[..], ""), (b"f", "Zg=="), (b"fo", "Zm8="), (b"foo", "Zm9v"), (b"foob", "Zm9vYg==")] {
            assert_eq!(base64(raw, true), enc);
            assert_eq!(unbase64(enc).unwrap(), raw);
            assert_eq!(unbase64(enc.trim_end_matches('=')).unwrap(), raw);
        }
        assert_eq!(unbase64("Z"), None, "a lone 6-bit group");
        assert_eq!(unbase64("Zm9v!"), None);
        let k = KeyId { key_type: "x".into(), blob: b"x".to_vec() };
        assert_eq!(known_host_names("|1|abc= ssh-ed25519 eA==\n@revoked h ssh-ed25519 eA==\n# eA==\nh1,!h2,h1 ssh-ed25519 eA== c\n", &k), vec!["h1"]);
    }
}
