// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Another program holds the capture card (#75): recognising the error, and
//! keeping one log line per episode instead of one per retry.
//!
//! Pure, and unit tested. The retry schedule is not touched (ADR 0044).

use crate::consent_store::Holder;

/// What is wrong with a capture card that will not open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    InUse,
}

/// HRESULTs (lower case) that mean the card is held elsewhere:
/// MF_E_HW_MFT_FAILED_START_STREAMING, MF_E_VIDEO_DEVICE_LOCKED,
/// MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED, ERROR_SHARING_VIOLATION, ERROR_BUSY.
/// Never E_ACCESSDENIED (0x80070005): that is camera privacy. Never
/// MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED (0xC00D3EA2): the device went away.
const IN_USE_CODES: [&str; 5] = ["0xc00d3704", "0xc00d4e24", "0xc00d3ea3", "0x80070020", "0x800700aa"];

/// Is this capture error "another program has the card"? macOS reports it in
/// words ("Already in use"), Windows by HRESULT.
pub fn classify(error: &str) -> Option<Problem> {
    let e = error.to_lowercase();
    let hit = IN_USE_CODES.iter().any(|c| e.contains(c)) || e.contains("already in use") || e.contains("in use by another");
    hit.then_some(Problem::InUse)
}

/// The once-per-episode `[Video]` line. With a holder it is named (#78);
/// without, the guess is the one the line always made.
pub fn in_use_line(label: &str, holder: Option<&Holder>, wait_s: f64, error: &str) -> String {
    match holder {
        Some(h) => format!("[Video] {label}: in use by {}; retrying, next attempt in {wait_s} s ({error})", h.describe()),
        None => format!(
            "[Video] {label}: in use by another program (Electron's Input Viewer? OBS?); retrying, next attempt in {wait_s} s ({error})"
        ),
    }
}

/// What a state change means for the log.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// The first in-use failure of an episode: log it.
    Started,
    /// The episode is over; it lasted this long (ms).
    Ended { ms: f64 },
}

/// A run of in-use failures, across reopens, from the first to the first frame.
#[derive(Debug, Default)]
pub struct Episode {
    since: Option<f64>,
    holder: Option<Holder>,
}

impl Episode {
    /// An open attempt failed. Only the first in-use failure starts an episode;
    /// a failure of any other kind ends it.
    pub fn failed(&mut self, problem: Option<Problem>, now: f64) -> Option<Event> {
        match (problem, self.since) {
            (Some(Problem::InUse), None) => {
                self.since = Some(now);
                Some(Event::Started)
            }
            (Some(Problem::InUse), Some(_)) => None,
            (None, Some(_)) => self.end(now),
            (None, None) => None,
        }
    }

    /// The first frame arrived: the card is free.
    pub fn opened(&mut self, now: f64) -> Option<Event> {
        self.end(now)
    }

    /// An attempt opened but delivers no frames (no-frames, stalled, ended):
    /// the card is not held any more, whatever else is wrong with it.
    pub fn cleared(&mut self, now: f64) -> Option<Event> {
        self.end(now)
    }

    pub fn active(&self) -> bool {
        self.since.is_some()
    }

    /// Who holds the card, looked up once when the episode starts (#78).
    pub fn set_holder(&mut self, h: Option<Holder>) {
        self.holder = h;
    }

    pub fn holder(&self) -> Option<&Holder> {
        self.holder.as_ref()
    }

    fn end(&mut self, now: f64) -> Option<Event> {
        self.holder = None;
        self.since.take().map(|t| Event::Ended { ms: now - t })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_walls_media_foundation_error_is_in_use() {
        assert_eq!(
            classify("Could not capture frame: Hardware MFT failed to start streaming due to lack of hardware resources. (0xC00D3704)"),
            Some(Problem::InUse)
        );
    }

    #[test]
    fn other_in_use_codes_and_cases() {
        for code in ["0xC00D4E24", "0xc00d3ea3", "0x80070020", "0x800700AA"] {
            assert_eq!(classify(&format!("Could not capture frame: x ({code})")), Some(Problem::InUse), "{code}");
        }
    }

    #[test]
    fn avfoundation_already_in_use() {
        assert_eq!(classify("Could not initialize AVFoundation: Already in use"), Some(Problem::InUse));
    }

    #[test]
    fn privacy_and_other_failures_are_not_in_use() {
        for e in [
            "Could not capture frame: Access is denied. (0x80070005)",
            "could not open (--mock-fault=fail)",
            "Could not capture frame: No sample",
            "Could not capture frame: The device was invalidated. (0xC00D3EA2)",
        ] {
            assert_eq!(classify(e), None, "{e}");
        }
    }

    #[test]
    fn one_line_per_episode() {
        let mut ep = Episode::default();
        assert_eq!(ep.failed(Some(Problem::InUse), 0.0), Some(Event::Started));
        assert!(ep.active());
        for t in [2000.0, 4000.0, 6000.0, 8000.0, 10000.0] {
            assert_eq!(ep.failed(Some(Problem::InUse), t), None);
        }
        assert_eq!(ep.opened(60_000.0), Some(Event::Ended { ms: 60_000.0 }));
        assert!(!ep.active());
        assert_eq!(ep.failed(Some(Problem::InUse), 70_000.0), Some(Event::Started));
    }

    #[test]
    fn another_error_ends_the_episode() {
        let mut ep = Episode::default();
        ep.failed(Some(Problem::InUse), 1000.0);
        assert_eq!(ep.failed(None, 5000.0), Some(Event::Ended { ms: 4000.0 }));
        assert!(!ep.active());
    }

    #[test]
    fn the_holder_lives_with_the_episode() {
        let mut ep = Episode::default();
        ep.failed(Some(Problem::InUse), 0.0);
        ep.set_holder(Some(Holder::Beam));
        assert_eq!(ep.holder(), Some(&Holder::Beam));
        ep.opened(1000.0);
        assert_eq!(ep.holder(), None);
    }

    #[test]
    fn in_use_line_names_the_holder() {
        let h = Holder::Programs(vec!["Input Viewer.exe".into()]);
        assert_eq!(
            in_use_line("Card", Some(&h), 2.0, "boom"),
            "[Video] Card: in use by Input Viewer.exe; retrying, next attempt in 2 s (boom)"
        );
        assert_eq!(
            in_use_line("Card", None, 2.0, "boom"),
            "[Video] Card: in use by another program (Electron's Input Viewer? OBS?); retrying, next attempt in 2 s (boom)"
        );
    }

    #[test]
    fn a_frame_without_an_episode_says_nothing() {
        assert_eq!(Episode::default().opened(1.0), None);
    }
}
