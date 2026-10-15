// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Developer mode (#39): the one list of what it gates.
//!
//! Like `shortcuts.rs` is for keys (ADR 0034), this is the single place that
//! decides which features are hidden and inert unless developer mode is on,
//! so there is no second hand-maintained list to drift. The Settings pane's
//! "Unlocks" line, the nav and the runtime all read [`GATED`].
//!
//! Gating is applied where the feature takes effect, not where it is drawn:
//! a stale `artnetEnabled` in settings.json must not switch the lights on
//! while developer mode is off. The toggle itself is `beamDeveloperMode`
//! (ADR 0041); `--developer` turns it on for one run (ADR 0042).

use crate::artnet;
use crate::settings::Settings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    ArtNet,
}

impl Feature {
    pub fn label(self) -> &'static str {
        match self {
            Self::ArtNet => "Art-Net lighting",
        }
    }
}

/// Everything developer mode unlocks. Add a feature here to gate it.
pub const GATED: &[Feature] = &[Feature::ArtNet];

pub fn allows(feature: Feature, developer: bool) -> bool {
    developer || !GATED.contains(&feature)
}

/// Whether developer mode is on: the settings toggle, or `--developer`
/// (`flag`) for this run. The one decision; the app calls only this.
pub fn on(flag: bool, settings: &Settings) -> bool {
    flag || settings.developer_mode()
}

/// The Art-Net configuration the worker should run: the settings, with
/// `enabled` forced off unless developer mode (`on(flag, settings)`) allows it.
pub fn artnet_config(settings: &Settings, flag: bool) -> artnet::Config {
    let mut cfg = artnet::Config::from_settings(settings);
    cfg.enabled &= allows(Feature::ArtNet, on(flag, settings));
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> Settings {
        Settings { artnet_enabled: true, artnet_url: "http://relay.local".into(), ..Settings::default() }
    }

    #[test]
    fn the_flag_or_the_setting_turns_it_on() {
        let off = Settings::default();
        let enabled = Settings { beam_developer_mode: Some(true), ..Settings::default() };
        assert!(!on(false, &off));
        assert!(on(true, &off));
        assert!(on(false, &enabled));
        // Settings alone are enough for the runtime config, no flag needed.
        let wall = Settings { beam_developer_mode: Some(true), ..configured() };
        assert!(artnet_config(&wall, false).enabled);
        assert!(artnet_config(&configured(), true).enabled);
    }

    /// The wall's update, from a pre-gate file to the config the worker runs.
    #[test]
    fn the_wall_still_runs_art_net_after_the_update() {
        let dir = std::env::temp_dir().join(format!("iv-developer-wall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let own = dir.join("settings.json");
        std::fs::write(&own, r#"{ "artnetEnabled": true, "artnetUrl": "http://relay.local" }"#).unwrap();
        let (s, _store) = crate::settings::Store::open_at(Some(own), None);
        assert!(artnet_config(&s, false).enabled, "no --developer flag on the wall");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn art_net_is_gated() {
        assert!(GATED.contains(&Feature::ArtNet));
        assert!(!allows(Feature::ArtNet, false));
    }

    #[test]
    fn everything_is_allowed_in_developer_mode() {
        for f in GATED {
            assert!(allows(*f, true), "{f:?}");
        }
        assert!(artnet_config(&configured(), true).enabled);
    }

    #[test]
    fn a_gated_art_net_key_has_no_effect_without_developer_mode() {
        let cfg = artnet_config(&configured(), false);
        assert!(!cfg.enabled);
        // The rest of the configuration is untouched: only the switch is gated.
        assert_eq!(cfg.url, "http://relay.local");
    }
}
