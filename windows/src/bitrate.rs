//! Viewer video targets per display (PROTOCOL.md §3, §13). The host may send less.

use crate::protocol::{ClientMsg, Mode};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BitratePreset {
    #[default]
    Automatic,
    LowLatency,
    Balanced,
    HighDetail,
}

impl BitratePreset {
    pub const ALL: [Self; 4] = [Self::Automatic, Self::LowLatency, Self::Balanced, Self::HighDetail];

    pub fn is_automatic(&self) -> bool {
        *self == Self::Automatic
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic",
            Self::LowLatency => "Low latency",
            Self::Balanced => "Balanced",
            Self::HighDetail => "High detail",
        }
    }

    fn mbps(self) -> u32 {
        match self {
            Self::Automatic => 0,
            Self::LowLatency => 6,
            Self::Balanced => 20,
            Self::HighDetail => 60,
        }
    }

    pub fn title(self) -> String {
        if self.is_automatic() { self.label().into() } else { format!("{} ({} Mbps)", self.label(), self.mbps()) }
    }

    pub fn help(self) -> String {
        let why = match self {
            Self::Automatic => return "The host chooses a rate for each display. Try Low latency if scrolling lags or High detail if motion looks blurry.".into(),
            Self::LowLatency => "Helps reduce lag on busy connections. Motion can look softer.",
            Self::Balanced => "Keeps more detail during scrolling and video on a steady connection.",
            Self::HighDetail => "Preserves fine detail in motion. A slow connection can add lag.",
        };
        format!("Target of {} Mbps per display. {why}", self.mbps())
    }

    /// Every SetMode replaces the bitrate, including a change of frame rate or decoder fallback.
    pub fn set_mode(self, mode: Mode, max_fps: u8) -> ClientMsg {
        ClientMsg::SetMode { mode: mode as u8, bitrate_kbps: self.mbps() * 1000, max_fps }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mode_change_keeps_the_advertised_rate() {
        for (preset, mbps) in BitratePreset::ALL.into_iter().zip([0, 6, 20, 60]) {
            assert_eq!(preset.is_automatic(), mbps == 0);
            if mbps != 0 {
                let rate = format!("{mbps} Mbps");
                assert!(preset.title().contains(&rate) && preset.help().contains(&rate));
            }
            for (mode, max_fps) in [(Mode::Hybrid, 120), (Mode::Sharp, 30), (Mode::Fast, 0)] {
                assert_eq!(preset.set_mode(mode, max_fps), ClientMsg::SetMode { mode: mode as u8, bitrate_kbps: mbps * 1000, max_fps });
            }
        }
    }
}
