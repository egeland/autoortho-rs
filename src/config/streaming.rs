// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

use serde::{Deserialize, Serialize};

use crate::errors::ConfigError;

/// Streaming configuration — knobs for the streamer service (`autoortho
/// stream` and the GUI services screen). Nested `[streaming]` TOML section
/// (like `fallback`), not flattened. Imagery provider is deliberately NOT
/// here: it is unified under `[tile].provider` (bead-gy8) so one selection
/// drives the GUI fetcher, route-prefetch, and the streamer alike. An old
/// `[streaming] provider = "..."` key is ignored on load (serde skips
/// unknown keys) — set `[tile].provider` instead.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct StreamingConfig {
    /// Gate query server bind address (host:port). The gate plugin talks to
    /// this port (default 4390).
    #[serde(default = "default_gate_bind")]
    pub gate_bind: String,
    /// Candidates this far from the path ahead (km).
    #[serde(default = "default_ahead_km")]
    pub ahead_km: f64,
    /// Readiness radius (km): the gate opens when this zone is real.
    #[serde(default = "default_ready_km")]
    pub ready_km: f64,
    /// Recompute the materialization queue when the aircraft moves this far
    /// (km).
    #[serde(default = "default_move_threshold_km")]
    pub move_threshold_km: f64,
    /// Lateral corridor width around the ahead path (km): declared blocks
    /// outside the default bbox stay placeholder without it. 0 = historical
    /// behaviour (bead-1cu).
    #[serde(default)]
    pub ahead_lateral_km: f64,
    /// Tile chunk fetch rate (requests/second) for the streamer's provider.
    /// The RateLimiter clamps the top end (20); ARC e2e precedent tolerated
    /// 20 rps without 429s (bead-0x4).
    #[serde(default = "default_tile_rate_per_second")]
    pub tile_rate_per_second: f64,
    /// Primary area latitude, used until the first position arrives. Must be
    /// paired with `fallback_lon`; None = wait for telemetry.
    #[serde(default)]
    pub fallback_lat: Option<f64>,
    /// Primary area longitude (see `fallback_lat`).
    #[serde(default)]
    pub fallback_lon: Option<f64>,
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            gate_bind: default_gate_bind(),
            ahead_km: default_ahead_km(),
            ready_km: default_ready_km(),
            move_threshold_km: default_move_threshold_km(),
            ahead_lateral_km: 0.0,
            tile_rate_per_second: default_tile_rate_per_second(),
            fallback_lat: None,
            fallback_lon: None,
        }
    }
}

impl StreamingConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.gate_bind
            .parse::<std::net::SocketAddr>()
            .map_err(|e| ConfigError::FieldInvalid {
                field: "streaming.gate_bind".into(),
                message: format!("not a host:port address: {e}"),
            })?;
        if self.ahead_km <= 0.0 {
            return Err(ConfigError::FieldInvalid {
                field: "streaming.ahead_km".into(),
                message: "must be positive".into(),
            });
        }
        if self.ready_km <= 0.0 {
            return Err(ConfigError::FieldInvalid {
                field: "streaming.ready_km".into(),
                message: "must be positive".into(),
            });
        }
        // The readiness zone must fit inside the look-ahead area: tiles
        // beyond ahead_km are never queued, so a larger ready_km would keep
        // the gate closed forever.
        if self.ready_km > self.ahead_km {
            return Err(ConfigError::FieldInvalid {
                field: "streaming.ready_km".into(),
                message: format!(
                    "must not exceed ahead_km ({} > {})",
                    self.ready_km, self.ahead_km
                ),
            });
        }
        if self.move_threshold_km <= 0.0 {
            return Err(ConfigError::FieldInvalid {
                field: "streaming.move_threshold_km".into(),
                message: "must be positive".into(),
            });
        }
        if self.ahead_lateral_km < 0.0 {
            return Err(ConfigError::FieldInvalid {
                field: "streaming.ahead_lateral_km".into(),
                message: "must not be negative".into(),
            });
        }
        if self.tile_rate_per_second <= 0.0 {
            return Err(ConfigError::FieldInvalid {
                field: "streaming.tile_rate_per_second".into(),
                message: "must be positive".into(),
            });
        }
        match (&self.fallback_lat, &self.fallback_lon) {
            (Some(lat), Some(lon)) => {
                if !(-90.0..=90.0).contains(lat) {
                    return Err(ConfigError::FieldInvalid {
                        field: "streaming.fallback_lat".into(),
                        message: "must be within [-90, 90]".into(),
                    });
                }
                if !(-180.0..=180.0).contains(lon) {
                    return Err(ConfigError::FieldInvalid {
                        field: "streaming.fallback_lon".into(),
                        message: "must be within [-180, 180]".into(),
                    });
                }
            }
            (None, None) => {}
            _ => {
                return Err(ConfigError::FieldInvalid {
                    field: "streaming.fallback_lat/fallback_lon".into(),
                    message: "primary area needs both lat and lon".into(),
                });
            }
        }
        Ok(())
    }
}

fn default_gate_bind() -> String {
    "127.0.0.1:4390".to_string()
}

fn default_ahead_km() -> f64 {
    3.0
}

fn default_ready_km() -> f64 {
    1.0
}

fn default_move_threshold_km() -> f64 {
    1.0
}

fn default_tile_rate_per_second() -> f64 {
    5.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_streaming_config_defaults() {
        let config = StreamingConfig::default();
        assert_eq!(config.gate_bind, "127.0.0.1:4390");
        assert_eq!(config.ahead_km, 3.0);
        assert_eq!(config.ready_km, 1.0);
        assert_eq!(config.move_threshold_km, 1.0);
        assert_eq!(config.tile_rate_per_second, 5.0);
        assert!(config.fallback_lat.is_none());
        assert!(config.fallback_lon.is_none());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_streaming_config_tile_rate_validation() {
        // bead-0x4: a non-positive rate would stall the fetcher; the
        // RateLimiter clamps the top end (MAX_RATE), validate owns the
        // bottom end.
        let bad = StreamingConfig {
            tile_rate_per_second: 0.0,
            ..StreamingConfig::default()
        };
        assert!(bad.validate().is_err());
        let ok = StreamingConfig {
            tile_rate_per_second: 12.0,
            ..StreamingConfig::default()
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn test_streaming_config_serde_roundtrip() {
        let config = StreamingConfig {
            gate_bind: "0.0.0.0:4391".into(),
            ahead_km: 5.0,
            ready_km: 2.0,
            move_threshold_km: 0.5,
            ahead_lateral_km: 4.0,
            tile_rate_per_second: 8.0,
            fallback_lat: Some(-33.94),
            fallback_lon: Some(151.18),
        };
        let toml = toml::to_string(&config).unwrap();
        let loaded: StreamingConfig = toml::from_str(&toml).unwrap();
        assert_eq!(config.gate_bind, loaded.gate_bind);
        assert_eq!(config.ahead_km, loaded.ahead_km);
        assert_eq!(config.ready_km, loaded.ready_km);
        assert_eq!(config.move_threshold_km, loaded.move_threshold_km);
        assert_eq!(config.ahead_lateral_km, loaded.ahead_lateral_km);
        assert_eq!(config.tile_rate_per_second, loaded.tile_rate_per_second);
        assert_eq!(config.fallback_lat, loaded.fallback_lat);
        assert_eq!(config.fallback_lon, loaded.fallback_lon);
    }

    #[test]
    fn test_streaming_config_partial_toml_uses_defaults() {
        // A [streaming] section with only one key keeps defaults for the rest.
        let loaded: StreamingConfig = toml::from_str("gate_bind = \"127.0.0.1:4399\"\n").unwrap();
        assert_eq!(loaded.gate_bind, "127.0.0.1:4399");
        assert_eq!(loaded.ahead_km, 3.0);
    }

    #[test]
    fn test_streaming_config_validate_bad_gate_bind() {
        let mut config = StreamingConfig::default();
        config.gate_bind = "not-an-address".into();
        let err = config.validate().unwrap_err();
        assert!(
            matches!(err, ConfigError::FieldInvalid { field, .. } if field == "streaming.gate_bind")
        );
    }

    #[test]
    fn test_streaming_config_validate_ready_exceeds_ahead() {
        // Ready zone beyond the look-ahead area would never be filled — the
        // gate would stay closed forever. This is the invariant that matters.
        let mut config = StreamingConfig::default();
        config.ahead_km = 1.0;
        config.ready_km = 2.0;
        let err = config.validate().unwrap_err();
        assert!(
            matches!(err, ConfigError::FieldInvalid { field, .. } if field == "streaming.ready_km")
        );
    }

    #[test]
    fn test_streaming_config_validate_nonpositive_km() {
        let mut config = StreamingConfig::default();
        config.ahead_km = 0.0;
        assert!(config.validate().is_err());
        let mut config = StreamingConfig::default();
        config.ready_km = -1.0;
        assert!(config.validate().is_err());
        let mut config = StreamingConfig::default();
        config.move_threshold_km = 0.0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_streaming_config_validate_fallback_pairing() {
        // Primary area needs both coordinates; half a pair is a config error,
        // not a silent wait-for-telemetry.
        let mut config = StreamingConfig::default();
        config.fallback_lat = Some(-33.94);
        assert!(config.validate().is_err());
        config.fallback_lon = Some(151.18);
        assert!(config.validate().is_ok());
        config.fallback_lat = Some(91.0);
        assert!(config.validate().is_err());
        config.fallback_lat = Some(-33.94);
        config.fallback_lon = Some(181.0);
        assert!(config.validate().is_err());
    }
}
