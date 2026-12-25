//! The messages of docs/PROTOCOL.md §3.2 and §14 that came with Opus and the microphone.

use crate::protocol::{AudioConfig, DecodeError, Reader, Writer};

/// H→C.
pub const MSG_SOUND_CAPS: u8 = 0xE0;
/// C→H.
pub const MSG_AUDIO_CODEC: u8 = 0xE1;
/// C→H.
pub const MSG_MIC_CONFIG: u8 = 0xE2;
/// C→H.
pub const MSG_MIC_FRAME: u8 = 0xE3;
/// H→C.
pub const MSG_MIC_STATE: u8 = 0xE4;

/// `SoundCaps.flags`: the host can send Opus; it takes a microphone.
pub const SOUND_CAPS_OPUS: u32 = 1 << 0;
pub const SOUND_CAPS_MICROPHONE: u32 = 1 << 1;

/// `MicState.state`.
pub const MIC_OFF: u8 = 0;
pub const MIC_ON: u8 = 1;
pub const MIC_RECORDING: u8 = 2;
/// `MicState.why`, with `MIC_OFF`.
pub const MIC_WHY_VIEWER: u8 = 0;
pub const MIC_WHY_CANT: u8 = 1;
pub const MIC_WHY_HOST: u8 = 2;

#[derive(Debug, Clone, PartialEq)]
pub enum SoundMsg {
    Caps { flags: u32 },
    Codec { codec: u8 },
    MicConfig(AudioConfig),
    /// `data`: one Opus packet; the time is the viewer's.
    MicFrame { seq: u32, capture_time_us: u64, data: Vec<u8> },
    MicState { state: u8, why: u8 },
}

impl SoundMsg {
    pub fn from_viewer(t: u8) -> bool {
        matches!(t, MSG_AUDIO_CODEC | MSG_MIC_CONFIG | MSG_MIC_FRAME)
    }
    pub fn from_host(t: u8) -> bool {
        matches!(t, MSG_SOUND_CAPS | MSG_MIC_STATE)
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            SoundMsg::Caps { flags } => Writer::new(MSG_SOUND_CAPS).u32(*flags).finish(),
            SoundMsg::Codec { codec } => Writer::new(MSG_AUDIO_CODEC).u8(*codec).finish(),
            SoundMsg::MicConfig(c) => Writer::new(MSG_MIC_CONFIG).u8(c.codec).u32(c.sample_rate).u8(c.channels).u16(c.frame_samples).finish(),
            SoundMsg::MicFrame { seq, capture_time_us, data } => {
                let mut w = Writer::new(MSG_MIC_FRAME);
                w.buf.reserve(12 + data.len());
                w.u32(*seq).u64(*capture_time_us).bytes(data).finish()
            }
            SoundMsg::MicState { state, why } => Writer::new(MSG_MIC_STATE).u8(*state).u8(*why).finish(),
        }
    }

    /// `t`: a type for which `from_viewer` or `from_host` is true.
    pub fn read(t: u8, r: &mut Reader) -> Result<SoundMsg, DecodeError> {
        Ok(match t {
            MSG_SOUND_CAPS => SoundMsg::Caps { flags: r.u32()? },
            MSG_AUDIO_CODEC => SoundMsg::Codec { codec: r.u8()? },
            MSG_MIC_CONFIG => SoundMsg::MicConfig(AudioConfig { codec: r.u8()?, sample_rate: r.u32()?, channels: r.u8()?, frame_samples: r.u16()? }),
            MSG_MIC_FRAME => SoundMsg::MicFrame { seq: r.u32()?, capture_time_us: r.u64()?, data: r.rest().to_vec() },
            MSG_MIC_STATE => SoundMsg::MicState { state: r.u8()?, why: r.u8()? },
            _ => return Err(DecodeError::BadLength(t)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ClientMsg, HostMsg};
    use crate::util::{hex, unhex};

    /// docs/sound-vectors.json (also checked by `swift test`).
    #[test]
    fn reference_encodings() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../../docs/sound-vectors.json")).unwrap();
        for m in v["messages"].as_array().unwrap() {
            let (name, bytes, f) = (m["name"].as_str().unwrap(), unhex(m["hex"].as_str().unwrap()), &m["msg"]);
            let n = |k: &str| f[k].as_u64().unwrap();
            let config = || AudioConfig { codec: n("codec") as u8, sample_rate: n("sample_rate") as u32, channels: n("channels") as u8, frame_samples: n("frame_samples") as u16 };
            let data = || unhex(f["data"].as_str().unwrap());
            let host = match name.split(' ').next().unwrap() {
                "AudioConfig" => HostMsg::AudioConfig(config()),
                "AudioFrame" => HostMsg::AudioFrame { seq: n("seq") as u32, capture_time_us: n("capture_time_us"), data: data() },
                "SoundCaps" => HostMsg::Sound(SoundMsg::Caps { flags: n("flags") as u32 }),
                "MicState" => HostMsg::Sound(SoundMsg::MicState { state: n("state") as u8, why: n("why") as u8 }),
                client => {
                    let client = match client {
                        "AudioEnable" => ClientMsg::AudioEnable { enabled: f["enabled"].as_bool().unwrap() },
                        "AudioCodec" => ClientMsg::Sound(SoundMsg::Codec { codec: n("codec") as u8 }),
                        "MicConfig" => ClientMsg::Sound(SoundMsg::MicConfig(config())),
                        "MicFrame" => ClientMsg::Sound(SoundMsg::MicFrame { seq: n("seq") as u32, capture_time_us: n("capture_time_us"), data: data() }),
                        _ => panic!("{name}"),
                    };
                    assert_eq!((hex(&client.encode()), ClientMsg::decode(&bytes)), (hex(&bytes), Ok(client)), "{name}");
                    if SoundMsg::from_viewer(bytes[0]) {
                        assert_eq!(HostMsg::decode(bytes.clone()), Ok(HostMsg::Unknown { msg_type: bytes[0] }), "{name}: only from a viewer");
                        assert!(ClientMsg::decode(&bytes[..1]).is_err(), "{name}: cut off");
                    }
                    continue;
                }
            };
            assert_eq!((hex(&host.encode()), HostMsg::decode(bytes.clone())), (hex(&bytes), Ok(host)), "{name}");
            if SoundMsg::from_host(bytes[0]) {
                assert!(ClientMsg::decode(&bytes).is_err(), "{name}: only from a host");
            }
        }
    }
}
