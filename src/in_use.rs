// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Another program holds the capture card (#75): recognising the error, and
//! keeping one log line per episode instead of one per retry.
//!
//! Pure, and unit tested. The retry schedule is not touched (ADR 0044).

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

    fn end(&mut self, now: f64) -> Option<Event> {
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
    fn a_frame_without_an_episode_says_nothing() {
        assert_eq!(Episode::default().opened(1.0), None);
    }
}
