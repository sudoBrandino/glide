//! When the PC's user is asked before a security-key operation, and what they are shown
//! (SECURITY_KEYS.md §7.2 requirements 2 and 7; PROTOCOL.md §7.6 reason 8). Pure logic: time is
//! passed in, and the dialog itself sits behind `Confirmer` (`win::seckey_prompt` on Windows).
//!
//! - **Every request asks**, unless the user chose "Allow for 5 minutes" for the same scope
//!   (`Scope`: the same key, operation and verified destination) earlier in this session. A
//!   request whose destination isn't verified has no scope, so it always asks and the dialog
//!   offers no window.
//! - **Rate limits** (requirement 7): one confirmation at a time: another request that would need
//!   one meanwhile is refused (`Decision::Busy`) without turning anything off. The driver answers
//!   it `SSH_AGENT_FAILURE` itself and keeps the channel, so the client's agent connection stays
//!   usable (an `ssh` trying its next key, a second `git` signature, simply fails that one
//!   request). At most 10 confirmations a minute and 3 denials in a row (a timeout counts as a
//!   denial): past either limit forwarding turns itself off for the session: the driver closes the
//!   channel with reason 8, switches the kinds off (`ViewerChannels::set_user_kinds(0)`) and tells
//!   the user. Turning it back on is the user's choice and starts over (`reset`).
//! - **Off every session:** one `ConfirmPolicy` per session, created empty, like
//!   `ViewerChannels`; nothing (windows, counts) carries over.

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use super::agent::{known_host_names, KeyId, Purpose, SignRequest};

/// How long "Allow for 5 minutes" lasts (requirement 2).
pub const ALLOW_WINDOW: Duration = Duration::from_secs(5 * 60);
/// Confirmations shown per minute before forwarding turns off (requirement 7).
pub const MAX_CONFIRMATIONS_PER_MINUTE: usize = 10;
/// Denials in a row before forwarding turns off (requirement 7).
pub const MAX_CONSECUTIVE_DENIALS: u32 = 3;
/// A dialog left unanswered this long is a denial (the request's client is waiting).
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);
/// The dialog's Allow buttons stay disabled until it has been the foreground window this long
/// (again after it loses the foreground), so a keystroke meant for the session can't confirm it
/// (as the pairing prompt, `win::prompt`).
pub const CONFIRM_ARM_DELAY: Duration = Duration::from_secs(1);

const MINUTE: Duration = Duration::from_secs(60);

/// What an allow window covers: one key, one kind of operation, one verified destination (and
/// the forwarding hops on the way). Two requests share a window only if every part is equal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope(String);

impl Scope {
    /// The scope of an SSH agent sign request, or None when the dialog must not offer a window:
    /// a login whose destination isn't verified (no `session-bind`), or data in no known format.
    pub fn for_sign(req: &SignRequest) -> Option<Scope> {
        let via: Vec<String> = req.via().iter().map(|h| h.host_key.fingerprint()).collect();
        let what = match &req.purpose {
            Purpose::Login { user, .. } => format!("login {user:?} at {}", req.destination()?.fingerprint()),
            Purpose::Sshsig { namespace } => format!("sshsig {namespace:?}"),
            Purpose::Other { .. } => return None,
        };
        Some(Scope(format!("ssh-agent {} {what} via [{}]", req.key.fingerprint(), via.join(","))))
    }
}

/// What `ConfirmPolicy::check` says about a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Inside an allow window: forward it without asking.
    Allow,
    /// Show the dialog, then report the answer with `ConfirmPolicy::answer`.
    Ask,
    /// Another confirmation is showing: refuse this request (`SSH_AGENT_FAILURE`, the channel
    /// stays open). Nothing turns off.
    Busy,
    /// Forwarding is off for this session (rate limits): refuse (reason 8). `just_now` the first
    /// time, when the driver switches the kinds off and tells the user.
    RateLimited { just_now: bool },
}

/// The user's answer to a dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    AllowOnce,
    /// Allow, and the same scope for `ALLOW_WINDOW`.
    AllowWindow,
    Deny,
    /// Unanswered for `CONFIRM_TIMEOUT`: a denial.
    TimedOut,
    /// The request went away first (its channel closed, the session ended): no answer.
    Cancelled,
}

impl Answer {
    pub fn allows(self) -> bool {
        matches!(self, Answer::AllowOnce | Answer::AllowWindow)
    }
}

/// The per-session confirmation state (see the module comment).
#[derive(Debug, Default)]
pub struct ConfirmPolicy {
    windows: Vec<(Scope, Instant)>,
    /// A dialog is showing.
    pending: bool,
    /// When each dialog of the last minute was shown.
    shown: VecDeque<Instant>,
    denials: u32,
    /// The rate limits turned forwarding off.
    tripped: bool,
}

impl ConfirmPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a request with `scope` may go ahead, needs the dialog, or is refused. `Ask` counts
    /// as a confirmation shown and marks one pending until `answer`.
    pub fn check(&mut self, scope: Option<&Scope>, now: Instant) -> Decision {
        if self.tripped {
            return Decision::RateLimited { just_now: false };
        }
        self.windows.retain(|(_, until)| *until > now);
        if scope.is_some_and(|s| self.windows.iter().any(|(w, _)| w == s)) {
            return Decision::Allow;
        }
        if self.pending {
            return Decision::Busy;
        }
        while self.shown.front().is_some_and(|&t| now.duration_since(t) >= MINUTE) {
            self.shown.pop_front();
        }
        if self.shown.len() >= MAX_CONFIRMATIONS_PER_MINUTE {
            return self.trip();
        }
        self.shown.push_back(now);
        self.pending = true;
        Decision::Ask
    }

    /// The answer to the dialog `check` asked for. Returns true when this answer turned
    /// forwarding off (the third denial in a row): the driver handles it like
    /// `Decision::RateLimited { just_now: true }`.
    pub fn answer(&mut self, scope: Option<&Scope>, answer: Answer, now: Instant) -> bool {
        self.pending = false;
        match answer {
            Answer::AllowOnce => self.denials = 0,
            Answer::AllowWindow => {
                self.denials = 0;
                if let Some(s) = scope {
                    self.windows.retain(|(w, _)| w != s);
                    self.windows.push((s.clone(), now + ALLOW_WINDOW));
                }
            }
            Answer::Deny | Answer::TimedOut => {
                self.denials += 1;
                if self.denials >= MAX_CONSECUTIVE_DENIALS {
                    return matches!(self.trip(), Decision::RateLimited { just_now: true });
                }
            }
            Answer::Cancelled => {}
        }
        false
    }

    fn trip(&mut self) -> Decision {
        let just_now = !self.tripped;
        self.tripped = true;
        self.windows.clear();
        Decision::RateLimited { just_now }
    }

    /// Forwarding was turned off by the rate limits.
    pub fn is_tripped(&self) -> bool {
        self.tripped
    }

    /// The user switched forwarding off, or back on: allow windows and the limits start over (the
    /// per-minute count stays, so toggling doesn't buy more dialogs).
    pub fn reset(&mut self) {
        self.windows.clear();
        self.denials = 0;
        self.tripped = false;
    }
}

/// What the confirmation dialog shows: built from the request itself (never the host's label),
/// with every string from the stream made safe to display (`display_safe`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmText {
    /// Window title.
    pub title: String,
    /// The headline: "Allow an SSH login with your key?"
    pub heading: String,
    /// The details, one per line: host, operation, key, destination, hops, warnings.
    pub body: String,
    /// Offer "Allow for 5 minutes" (the request has a `Scope`).
    pub offer_window: bool,
}

impl ConfirmText {
    /// The dialog for an SSH agent sign request coming from `host_name` (the session's host, as
    /// the viewer knows it). `known_hosts` is the PC's own file (for host key names), if any.
    pub fn for_sign(host_name: &str, req: &SignRequest, known_hosts: Option<&str>) -> ConfirmText {
        let name_of = |k: &KeyId| -> String {
            let names = known_hosts.map(|kh| known_host_names(kh, k)).unwrap_or_default();
            match names.first() {
                Some(n) => format!("{} ({}, from known_hosts)", k.fingerprint(), display_safe(n, 64)),
                None => format!("{} (not in known_hosts)", k.fingerprint()),
            }
        };
        let mut body = vec![format!("Requested by: {}", display_safe(host_name, 64))];
        let heading = match &req.purpose {
            Purpose::Login { user, .. } => {
                body.push(format!("Operation: SSH login as {}", display_safe(user, 64)));
                match req.destination() {
                    Some(dest) => body.push(format!("Server: {}", name_of(dest))),
                    None => body.push("Server: unknown destination (the SSH client didn't bind the connection to a server; it can't be verified)".into()),
                }
                "Allow an SSH login with your key?"
            }
            Purpose::Sshsig { namespace } => {
                let ns = display_safe(namespace, 64);
                body.push(format!("Operation: signature for \"{ns}\"{}", if namespace == "git" { " (a git commit or tag)" } else { "" }));
                "Allow a signature with your key?"
            }
            Purpose::Other { len } => {
                body.push(format!("Operation: a signature over {len} bytes of unrecognized data (not an SSH login or SSHSIG)"));
                "Allow a signature with your key?"
            }
        };
        let comment = req.comment.as_deref().map(|c| format!(" \u{2014} {}", display_safe(c, 64))).unwrap_or_default();
        body.push(format!("Key: {} {}{comment}", display_safe(&req.key.key_type, 64), req.key.fingerprint()));
        for hop in req.via() {
            let how = if hop.forwarding { "Through a forwarded agent on" } else { "After a login to" };
            body.push(format!("{how}: {}", name_of(&hop.host_key)));
        }
        if req.key.is_security_key() {
            body.push("Your security key will also ask for a touch.".into());
        }
        ConfirmText { title: "Glide \u{2014} Security key".into(), heading: heading.into(), body: body.join("\n"), offer_window: Scope::for_sign(req).is_some() }
    }
}

/// Text from the stream or the host made safe for the dialog: control characters (newlines
/// included) and the bidirectional overrides and isolates that could reorder what is shown become
/// U+FFFD, and it is cut to `max` characters with an ellipsis.
pub fn display_safe(s: &str, max: usize) -> String {
    // Controls (Cc), line and paragraph separators (Zl, Zp), bidi marks and other invisible
    // format characters (Cf): each could fake a line or hide text in the dialog.
    let unsafe_char = |c: char| {
        c.is_control()
            || matches!(c,
                '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{E0000}'..='\u{E007F}')
    };
    let mut out: String = s.chars().take(max).map(|c| if unsafe_char(c) { '\u{FFFD}' } else { c }).collect();
    if s.chars().nth(max).is_some() {
        out.push('\u{2026}');
    }
    out
}

/// The dialog, as the driver sees it (SECURITY_KEYS.md §7.2 requirement 2): a native window
/// outside the video surface. `ask` blocks until the user answers, `CONFIRM_TIMEOUT` passes
/// (`TimedOut`) or `cancel` is set (`Cancelled`), so the driver calls it on a thread of its own;
/// `ConfirmPolicy` makes sure there is only ever one. Deny is the default button and the Allow
/// buttons are armed only once the dialog has been in the foreground for `CONFIRM_ARM_DELAY`, so
/// a keystroke meant for the session can't answer it; "Allow for 5 minutes" only when
/// `text.offer_window`.
pub trait Confirmer: Send + Sync {
    fn ask(&self, text: &ConfirmText, cancel: &AtomicBool) -> Answer;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seckey::agent::Hop;

    fn key(n: u8) -> KeyId {
        let mut blob = vec![0, 0, 0, 11];
        blob.extend(b"ssh-ed25519");
        blob.extend([0, 0, 0, 1, n]);
        KeyId::from_blob(&blob).unwrap()
    }

    fn hop(n: u8, forwarding: bool) -> Hop {
        Hop { host_key: key(n), session_id: vec![n], forwarding }
    }

    fn login(user: &str, hops: Vec<Hop>) -> SignRequest {
        let bound = !hops.is_empty();
        SignRequest { key: key(1), comment: Some("me@pc".into()), purpose: Purpose::Login { user: user.into(), hostbound: true, bound }, hops, flags: 0 }
    }

    #[test]
    fn scopes_cover_key_operation_and_destination() {
        let a = Scope::for_sign(&login("git", vec![hop(9, false)])).unwrap();
        assert_eq!(Scope::for_sign(&login("git", vec![hop(9, false)])), Some(a.clone()));
        assert_ne!(Scope::for_sign(&login("root", vec![hop(9, false)])), Some(a.clone()), "user");
        assert_ne!(Scope::for_sign(&login("git", vec![hop(8, false)])), Some(a.clone()), "destination");
        assert_ne!(Scope::for_sign(&login("git", vec![hop(7, true), hop(9, false)])), Some(a.clone()), "via a hop");
        let mut other_key = login("git", vec![hop(9, false)]);
        other_key.key = key(2);
        assert_ne!(Scope::for_sign(&other_key), Some(a));
        assert_eq!(Scope::for_sign(&login("git", vec![])), None, "unverified destination: no window");
        let mut sig = login("x", vec![]);
        sig.purpose = Purpose::Sshsig { namespace: "git".into() };
        let git = Scope::for_sign(&sig).unwrap();
        sig.purpose = Purpose::Sshsig { namespace: "file".into() };
        assert_ne!(Scope::for_sign(&sig).unwrap(), git);
        sig.purpose = Purpose::Other { len: 3 };
        assert_eq!(Scope::for_sign(&sig), None);
    }

    #[test]
    fn allow_window_is_per_scope_and_expires() {
        let t0 = Instant::now();
        let s = Scope::for_sign(&login("git", vec![hop(9, false)])).unwrap();
        let other = Scope::for_sign(&login("git", vec![hop(8, false)])).unwrap();
        let mut p = ConfirmPolicy::new();
        assert_eq!(p.check(Some(&s), t0), Decision::Ask);
        assert!(!p.answer(Some(&s), Answer::AllowWindow, t0));
        assert_eq!(p.check(Some(&s), t0 + Duration::from_secs(299)), Decision::Allow);
        assert_eq!(p.check(Some(&other), t0 + Duration::from_secs(1)), Decision::Ask);
        p.answer(Some(&other), Answer::AllowOnce, t0);
        assert_eq!(p.check(Some(&other), t0 + Duration::from_secs(2)), Decision::Ask, "allow once leaves no window");
        p.answer(Some(&other), Answer::Cancelled, t0);
        assert_eq!(p.check(Some(&s), t0 + ALLOW_WINDOW), Decision::Ask, "expired");
        p.answer(Some(&s), Answer::Deny, t0);
        assert_eq!(p.check(None, t0 + Duration::from_secs(400)), Decision::Ask, "no scope always asks");
        // A fresh policy (a new session) remembers nothing.
        assert_eq!(ConfirmPolicy::new().check(Some(&s), t0), Decision::Ask);
    }

    #[test]
    fn one_dialog_at_a_time() {
        let t0 = Instant::now();
        let mut p = ConfirmPolicy::new();
        assert_eq!(p.check(None, t0), Decision::Ask);
        assert_eq!(p.check(None, t0), Decision::Busy);
        assert!(!p.is_tripped(), "busy doesn't turn anything off");
        p.answer(None, Answer::AllowOnce, t0);
        assert_eq!(p.check(None, t0), Decision::Ask);
    }

    #[test]
    fn three_denials_in_a_row_turn_it_off() {
        let t0 = Instant::now();
        let mut p = ConfirmPolicy::new();
        for (a, off) in [(Answer::Deny, false), (Answer::TimedOut, false), (Answer::AllowOnce, false), (Answer::Deny, false), (Answer::Cancelled, false), (Answer::Deny, false), (Answer::TimedOut, true)] {
            assert_eq!(p.check(None, t0), Decision::Ask);
            assert_eq!(p.answer(None, a, t0), off, "{a:?}");
        }
        assert_eq!(p.check(None, t0), Decision::RateLimited { just_now: false });
        p.reset();
        assert_eq!(p.check(None, t0), Decision::Ask, "the user turned it back on");
    }

    #[test]
    fn ten_confirmations_a_minute() {
        let t0 = Instant::now();
        let s = Scope::for_sign(&login("git", vec![hop(9, false)])).unwrap();
        let mut p = ConfirmPolicy::new();
        for i in 0..10 {
            assert_eq!(p.check(None, t0 + Duration::from_secs(i)), Decision::Ask);
            p.answer(None, if i == 0 { Answer::AllowWindow } else { Answer::AllowOnce }, t0);
        }
        p.answer(Some(&s), Answer::AllowWindow, t0); // stray answer: harmless
        assert_eq!(p.check(Some(&s), t0 + Duration::from_secs(10)), Decision::Allow, "windows don't count");
        assert_eq!(p.check(None, t0 + Duration::from_secs(59)), Decision::RateLimited { just_now: true });
        assert_eq!(p.check(Some(&s), t0 + Duration::from_secs(61)), Decision::RateLimited { just_now: false }, "off, windows gone");
        // Spread out, they don't trip.
        let mut p = ConfirmPolicy::new();
        for i in 0..30 {
            assert_eq!(p.check(None, t0 + Duration::from_secs(i * 6)), Decision::Ask);
            p.answer(None, Answer::AllowOnce, t0);
        }
    }

    #[test]
    fn dialog_text_comes_from_the_request() {
        let mut req = login("git", vec![hop(7, true), hop(9, false)]);
        let kh = format!("bastion ssh-ed25519 {}\ngithub.com ssh-ed25519 {}\n", crate::seckey::agent::base64(&key(7).blob, true), crate::seckey::agent::base64(&key(9).blob, true));
        let t = ConfirmText::for_sign("mac-mini", &req, Some(&kh));
        assert_eq!(t.heading, "Allow an SSH login with your key?");
        assert!(t.offer_window);
        let lines: Vec<&str> = t.body.lines().collect();
        assert_eq!(lines[0], "Requested by: mac-mini");
        assert_eq!(lines[1], "Operation: SSH login as git");
        assert_eq!(lines[2], format!("Server: {} (github.com, from known_hosts)", key(9).fingerprint()));
        assert_eq!(lines[3], format!("Key: ssh-ed25519 {} \u{2014} me@pc", key(1).fingerprint()));
        assert_eq!(lines[4], format!("Through a forwarded agent on: {} (bastion, from known_hosts)", key(7).fingerprint()));
        assert_eq!(lines.len(), 5);

        req.hops.clear();
        req.purpose = Purpose::Login { user: "evil\nServer: github.com".into(), hostbound: false, bound: false };
        req.key.key_type = "sk-ssh-ed25519@openssh.com".into();
        let t = ConfirmText::for_sign("mac", &req, None);
        assert!(!t.offer_window);
        assert!(t.body.contains("SSH login as evil\u{FFFD}Server: github.com"), "a newline can't fake a line");
        assert!(t.body.contains("Server: unknown destination"));
        assert!(t.body.ends_with("will also ask for a touch."));

        req.purpose = Purpose::Sshsig { namespace: "git".into() };
        let t = ConfirmText::for_sign("mac", &req, None);
        assert_eq!(t.heading, "Allow a signature with your key?");
        assert!(t.body.contains("signature for \"git\" (a git commit or tag)") && t.offer_window);
    }

    #[test]
    fn display_safe_neutralizes_and_cuts() {
        assert_eq!(display_safe("plain", 10), "plain");
        assert_eq!(display_safe("a\u{202E}gpj.exe\r\n", 20), "a\u{FFFD}gpj.exe\u{FFFD}\u{FFFD}");
        assert_eq!(display_safe("abcdef", 3), "abc\u{2026}");
        assert_eq!(display_safe("ééé", 3), "ééé");
        assert_eq!(display_safe("x\u{2028}Server: github.com", 40), "x\u{FFFD}Server: github.com", "line separator");
        assert_eq!(display_safe("root\u{200B}\u{2029}\u{FEFF}\u{2062}\u{E0041}", 20), "root\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}");
    }
}
