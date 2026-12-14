//! Security-key messages (PROTOCOL.md §7, types 0x90–0x95): capability negotiation and opaque,
//! ordered byte-stream channels, each of one kind (`SK_KIND_*`). Decoding is structural: it fails
//! only on a truncated message; the channel rules (sizes, window, ids) belong to whoever runs the
//! channels.

use std::fmt;

use crate::protocol::{DecodeError, Reader, Writer, MSG_SK_ACK, MSG_SK_CAPS, MSG_SK_CLOSE, MSG_SK_DATA, MSG_SK_ENABLE, MSG_SK_OPEN};

/// An OpenSSH agent connection (the agent protocol, carried opaquely).
pub const SK_KIND_SSH_AGENT: u8 = 1;
/// Reserved: the Chromium `webAuthenticationProxy` bridge (SECURITY_KEYS.md §2.3, design B).
pub const SK_KIND_WEBAUTHN_PROXY: u8 = 2;
/// Reserved: raw CTAP for a virtual CTAPHID device (SECURITY_KEYS.md §2.2, design A).
pub const SK_KIND_CTAP: u8 = 3;
/// Every kind this protocol version defines, as `kinds` bits (bit n = kind n).
pub const SK_KINDS_DEFINED: u32 = kind_bit(SK_KIND_SSH_AGENT) | kind_bit(SK_KIND_WEBAUTHN_PROXY) | kind_bit(SK_KIND_CTAP);

/// Largest `SkData` payload.
pub const SK_DATA_MAX: usize = 16 << 10;
/// Unacknowledged `SkData` bytes a sender may have per channel and direction.
pub const SK_WINDOW: u64 = 256 << 10;
/// Channels open at once in a session.
pub const SK_MAX_CHANNELS: usize = 8;
/// Longest `label` / `detail` a sender writes (bytes, cut at a character boundary).
pub const SK_TEXT_MAX: usize = 255;

// SkClose reasons.
/// The endpoint closed (EOF) or the user turned the channel off.
pub const SK_CLOSE_CLOSED: u8 = 0;
/// The kind isn't in the enabled set.
pub const SK_CLOSE_NOT_ENABLED: u8 = 1;
/// A managed session's permissions or a local policy forbid it.
pub const SK_CLOSE_POLICY: u8 = 2;
/// The local endpoint (agent, device) isn't there or refused the connection.
pub const SK_CLOSE_UNAVAILABLE: u8 = 3;
/// The user declined.
pub const SK_CLOSE_DENIED: u8 = 4;
/// `SK_MAX_CHANNELS` (or a per-kind limit) reached.
pub const SK_CLOSE_TOO_MANY: u8 = 5;
/// Window overflow, an empty or oversized `SkData`, a bad `SkAck`.
pub const SK_CLOSE_PROTOCOL: u8 = 6;
/// Reading or writing the local endpoint failed.
pub const SK_CLOSE_IO: u8 = 7;
/// Too many requests or denials (SECURITY_KEYS.md §7.2 rule 7).
pub const SK_CLOSE_RATE_LIMITED: u8 = 8;

/// The `kinds` bit of `kind` (0 for a value that has none).
pub const fn kind_bit(kind: u8) -> u32 {
    if kind < 32 {
        1 << kind
    } else {
        0
    }
}

/// One §7 message.
#[derive(Clone, PartialEq, Eq)]
pub enum SkMsg {
    /// H→C: the kinds the host offers.
    Caps { kinds: u32 },
    /// C→H: the kinds the user switched on for this session.
    Enable { kinds: u32 },
    /// H→C: a new channel. `label` is informational (logs only).
    Open { channel: u32, kind: u8, label: String },
    /// Either way: the next bytes of the channel's stream.
    Data { channel: u32, data: Vec<u8> },
    /// Either way: `SkData` bytes of this channel the sender of the ack has consumed so far.
    Ack { channel: u32, bytes: u64 },
    /// Either way: the channel is gone (or refused).
    Close { channel: u32, reason: u8, detail: String },
}

impl fmt::Debug for SkMsg {
    /// Data is shown by length only: it is agent traffic.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SkMsg::Caps { kinds } => write!(f, "SkCaps {{ kinds: {kinds:#x} }}"),
            SkMsg::Enable { kinds } => write!(f, "SkEnable {{ kinds: {kinds:#x} }}"),
            SkMsg::Open { channel, kind, label } => write!(f, "SkOpen {{ channel: {channel}, kind: {kind}, label: {label:?} }}"),
            SkMsg::Data { channel, data } => write!(f, "SkData {{ channel: {channel}, {} bytes }}", data.len()),
            SkMsg::Ack { channel, bytes } => write!(f, "SkAck {{ channel: {channel}, bytes: {bytes} }}"),
            SkMsg::Close { channel, reason, detail } => write!(f, "SkClose {{ channel: {channel}, reason: {reason}, detail: {detail:?} }}"),
        }
    }
}

/// `s` cut to at most `SK_TEXT_MAX` bytes at a character boundary.
fn text(s: &str) -> &str {
    let mut n = s.len().min(SK_TEXT_MAX);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

impl SkMsg {
    pub fn is_sk_type(t: u8) -> bool {
        (MSG_SK_CAPS..=MSG_SK_CLOSE).contains(&t)
    }

    /// The channel a message belongs to (None for `SkCaps` / `SkEnable`).
    pub fn channel(&self) -> Option<u32> {
        match self {
            SkMsg::Caps { .. } | SkMsg::Enable { .. } => None,
            SkMsg::Open { channel, .. } | SkMsg::Data { channel, .. } | SkMsg::Ack { channel, .. } | SkMsg::Close { channel, .. } => Some(*channel),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            SkMsg::Caps { kinds } => Writer::new(MSG_SK_CAPS).u32(*kinds).finish(),
            SkMsg::Enable { kinds } => Writer::new(MSG_SK_ENABLE).u32(*kinds).finish(),
            SkMsg::Open { channel, kind, label } => Writer::new(MSG_SK_OPEN).u32(*channel).u8(*kind).str(text(label)).finish(),
            SkMsg::Data { channel, data } => {
                let mut w = Writer::new(MSG_SK_DATA);
                w.buf.reserve(4 + data.len());
                w.u32(*channel).bytes(data).finish()
            }
            SkMsg::Ack { channel, bytes } => Writer::new(MSG_SK_ACK).u32(*channel).u64(*bytes).finish(),
            SkMsg::Close { channel, reason, detail } => Writer::new(MSG_SK_CLOSE).u32(*channel).u8(*reason).str(text(detail)).finish(),
        }
    }

    /// Decode a plaintext (type byte + payload). Bytes after the defined fields are ignored
    /// (`SkData`'s payload is the rest of the message); invalid UTF-8 is replaced.
    pub fn decode(buf: &[u8]) -> Result<SkMsg, DecodeError> {
        let (&t, body) = buf.split_first().ok_or(DecodeError::Empty)?;
        let mut r = Reader::new(t, body);
        Ok(match t {
            MSG_SK_CAPS => SkMsg::Caps { kinds: r.u32()? },
            MSG_SK_ENABLE => SkMsg::Enable { kinds: r.u32()? },
            MSG_SK_OPEN => SkMsg::Open { channel: r.u32()?, kind: r.u8()?, label: r.str_lossy()? },
            MSG_SK_DATA => SkMsg::Data { channel: r.u32()?, data: r.rest().to_vec() },
            MSG_SK_ACK => SkMsg::Ack { channel: r.u32()?, bytes: r.u64()? },
            MSG_SK_CLOSE => SkMsg::Close { channel: r.u32()?, reason: r.u8()?, detail: r.str_lossy()? },
            _ => return Err(DecodeError::BadLength(t)),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::protocol::CAP_SECURITY_KEYS;
    use serde_json::Value;

    pub(crate) fn vectors() -> Value {
        serde_json::from_str(include_str!("../../../docs/sk-vectors.json")).unwrap()
    }

    /// The message a vector's decoded fields describe.
    fn from_fields(m: &Value) -> SkMsg {
        let u32_ = |k: &str| u32::try_from(m[k].as_u64().unwrap()).unwrap();
        let s = |k: &str| m[k].as_str().unwrap().to_string();
        match m["type"].as_str().unwrap() {
            "caps" => SkMsg::Caps { kinds: u32_("kinds") },
            "enable" => SkMsg::Enable { kinds: u32_("kinds") },
            "open" => SkMsg::Open { channel: u32_("channel"), kind: u8::try_from(m["kind"].as_u64().unwrap()).unwrap(), label: s("label") },
            "data" => SkMsg::Data { channel: u32_("channel"), data: crate::util::unhex(m["data"].as_str().unwrap()) },
            "ack" => SkMsg::Ack { channel: u32_("channel"), bytes: m["bytes"].as_u64().unwrap() },
            "close" => SkMsg::Close { channel: u32_("channel"), reason: u8::try_from(m["reason"].as_u64().unwrap()).unwrap(), detail: s("detail") },
            t => panic!("unknown vector type {t}"),
        }
    }

    /// docs/sk-vectors.json (also checked by glide-selftest and mock_host.py --selftest).
    #[test]
    fn messages_match_reference_bytes() {
        let v = vectors();
        let msgs = v["messages"].as_array().unwrap();
        assert!(msgs.len() >= 10);
        for m in msgs {
            let name = m["name"].as_str().unwrap();
            let want = crate::util::unhex(m["hex"].as_str().unwrap());
            let msg = from_fields(&m["msg"]);
            assert_eq!(msg.encode(), want, "{name} encode");
            assert_eq!(SkMsg::decode(&want).unwrap(), msg, "{name} decode");
            assert!(SkMsg::is_sk_type(want[0]), "{name}");
            // Truncation: every fixed field is required; SkData's payload may be any length.
            for n in 1..want.len() {
                let fixed_ok = want[0] == MSG_SK_DATA && n >= 5;
                assert_eq!(SkMsg::decode(&want[..n]).is_ok(), fixed_ok, "{name} truncated to {n}");
            }
        }
        // Trailing bytes after the defined fields are ignored (room for later additions).
        assert_eq!(SkMsg::decode(&[MSG_SK_CAPS, 2, 0, 0, 0, 9, 9]).unwrap(), SkMsg::Caps { kinds: 2 });
        assert!(SkMsg::decode(&[0x96, 0, 0, 0, 0]).is_err() && !SkMsg::is_sk_type(0x96) && !SkMsg::is_sk_type(0x8F));
        assert!(SkMsg::decode(&[]).is_err());
    }

    #[test]
    fn constants_match_the_vectors() {
        let c = &vectors()["constants"];
        assert_eq!(CAP_SECURITY_KEYS, 1 << c["cap_bit"].as_u64().unwrap());
        assert_eq!(u64::from(SK_KINDS_DEFINED), c["kinds_defined"].as_u64().unwrap());
        assert_eq!(SK_DATA_MAX as u64, c["data_max"].as_u64().unwrap());
        assert_eq!(SK_WINDOW, c["window"].as_u64().unwrap());
        assert_eq!(SK_MAX_CHANNELS as u64, c["max_channels"].as_u64().unwrap());
        assert_eq!(SK_TEXT_MAX as u64, c["text_max"].as_u64().unwrap());
        assert_eq!((kind_bit(0), kind_bit(31), kind_bit(32), kind_bit(255)), (1, 1 << 31, 0, 0));
    }

    #[test]
    fn senders_cut_text_at_a_character_boundary() {
        let long = "é".repeat(200); // 400 bytes
        let m = SkMsg::Close { channel: 1, reason: SK_CLOSE_DENIED, detail: long.clone() }.encode();
        let SkMsg::Close { detail, .. } = SkMsg::decode(&m).unwrap() else { panic!() };
        assert_eq!(detail.len(), 254, "127 two-byte characters");
        assert!(long.starts_with(&detail));
        let m = SkMsg::Open { channel: 1, kind: SK_KIND_SSH_AGENT, label: "x".repeat(300) }.encode();
        let SkMsg::Open { label, .. } = SkMsg::decode(&m).unwrap() else { panic!() };
        assert_eq!(label.len(), SK_TEXT_MAX);
        // Invalid UTF-8 from a peer is replaced, never fatal.
        let SkMsg::Close { detail, .. } = SkMsg::decode(&[MSG_SK_CLOSE, 1, 0, 0, 0, 0, 1, 0, 0xFF]).unwrap() else { panic!() };
        assert_eq!(detail, "\u{FFFD}");
        // Debug never prints agent bytes.
        let d = format!("{:?}", SkMsg::Data { channel: 3, data: b"secret".to_vec() });
        assert!(d.contains("6 bytes") && !d.contains("secret") && !d.contains("115"));
    }
}
