//! Persisted video preferences and backend selection.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionMode {
    #[default]
    Auto,
    Moonlight,
    Vnc,
}

impl ConnectionMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Recommended)",
            Self::Moonlight => "Sunshine / Moonlight",
            Self::Vnc => "VNC",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendKind {
    Moonlight,
    Vnc,
}

impl BackendKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Moonlight => "Moonlight",
            Self::Vnc => "VNC",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    Hd,
    #[default]
    FullHd,
    Qhd,
    Uhd,
}

impl Resolution {
    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Hd => (1280, 720),
            Self::FullHd => (1920, 1080),
            Self::Qhd => (2560, 1440),
            Self::Uhd => (3840, 2160),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hd => "720p",
            Self::FullHd => "1080p",
            Self::Qhd => "1440p",
            Self::Uhd => "2160p",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    #[default]
    H264,
    Hevc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: ConnectionMode,
    pub resolution: Resolution,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub codec: Codec,
    pub hardware_decode: bool,
    pub automatic_fallback: bool,
    pub automatic_reconnect: bool,
    pub sunshine_port: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: ConnectionMode::Auto,
            resolution: Resolution::FullHd,
            fps: 60,
            bitrate_mbps: 20,
            codec: Codec::H264,
            hardware_decode: true,
            automatic_fallback: true,
            automatic_reconnect: true,
            sunshine_port: 47989,
        }
    }
}

impl Settings {
    pub fn normalized(mut self) -> Self {
        self.fps = self.fps.clamp(30, 120);
        self.bitrate_mbps = self.bitrate_mbps.clamp(2, 150);
        if self.sunshine_port == 0 {
            self.sunshine_port = Self::default().sunshine_port;
        }
        self
    }

    pub fn backends(self) -> &'static [BackendKind] {
        match self.mode {
            ConnectionMode::Vnc => &[BackendKind::Vnc],
            ConnectionMode::Auto if self.automatic_fallback => {
                &[BackendKind::Moonlight, BackendKind::Vnc]
            }
            _ => &[BackendKind::Moonlight],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_modes_never_fall_back() {
        let defaults = Settings::default();
        assert_eq!(defaults.backends(), &[BackendKind::Moonlight, BackendKind::Vnc]);
        assert_eq!(Settings { mode: ConnectionMode::Vnc, ..defaults }.backends(), &[BackendKind::Vnc]);
        assert_eq!(Settings { mode: ConnectionMode::Moonlight, ..defaults }.backends(), &[BackendKind::Moonlight]);
        assert_eq!(Settings { automatic_fallback: false, ..defaults }.backends(), &[BackendKind::Moonlight]);
    }

    #[test]
    fn missing_fields_and_out_of_range_values_are_safe() {
        let settings: Settings = serde_json::from_str(r#"{"fps":999,"bitrate_mbps":0}"#).unwrap();
        assert_eq!(settings.normalized().fps, 120);
        assert_eq!(settings.normalized().bitrate_mbps, 2);
        assert_eq!(settings.mode, ConnectionMode::Auto);
    }
}
