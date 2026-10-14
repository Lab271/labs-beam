// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Auto-update, Beam's counterpart of the Electron app's electron-updater.
//!
//! **Silent** (D3, ADR 0048). Electron asked "Download / Later" and then
//! "Restart now / Later", and on an unattended wall such a prompt just sits
//! over the picture. Here there is no dialog at all: a check a few seconds
//! after start and every six hours after, a background download, and the
//! update applies when the app next stops -- on quit, or, if it was killed
//! (a shutdown, a crash), at the next start before the window opens. The wall
//! restarts the app on boot, so an update lands within a day without anyone
//! seeing it happen. Every step is in the log.
//!
//! Packaging and updates are Velopack, fed from this repo's GitHub
//! Releases (`LAB271/labs-beam`, tags `v*`). The release is resolved through
//! the API and handed to `HttpSource`, rather than Velopack's `GithubSource`,
//! which only scans the ten most recent releases and says nothing when the
//! one it needs is older. (Until 2026-10 the port shipped from the Electron
//! repo under `egui-v*` tags, where that window was a real risk.)

use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use velopack::sources::{HttpSource, UpdateSource};
use velopack::{UpdateCheck, UpdateInfo, UpdateManager, VelopackAsset, VelopackAssetFeed};
use crate::filelog::{log_error, log_info, log_warn};

pub const REPO: &str = "LAB271/labs-beam";
pub const TAG_PREFIX: &str = "v";
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(3);
/// The wall runs for weeks; one check per launch would never see a release.
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(serde::Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

/// The newest published release, from a page of `/releases`.
/// GitHub returns them newest first.
pub fn newest_tag(releases: &[(String, bool, bool)]) -> Option<&str> {
    releases
        .iter()
        .find(|(tag, draft, pre)| !draft && !pre && tag.strip_prefix(TAG_PREFIX).is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit())))
        .map(|(tag, _, _)| tag.as_str())
}

/// Update source that resolves the newest `v*` release, then reads its
/// Velopack feed over plain HTTP.
#[derive(Default)]
struct Releases {
    resolved: Mutex<Option<HttpSource>>,
}

impl Releases {
    fn resolve(&self) -> Result<HttpSource, velopack::Error> {
        let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=100");
        let list: Vec<Release> = ureq::get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "beam")
            .call()
            .and_then(|mut r| r.body_mut().read_json())
            .map_err(|e| velopack::Error::Other(format!("listing releases: {e}")))?;
        let list: Vec<_> = list.into_iter().map(|r| (r.tag_name, r.draft, r.prerelease)).collect();
        let tag = newest_tag(&list)
            .ok_or_else(|| velopack::Error::Other(format!("no {TAG_PREFIX}* release in the last 100")))?;
        Ok(HttpSource::new(format!("https://github.com/{REPO}/releases/download/{tag}/")))
    }
}

impl UpdateSource for Releases {
    fn get_release_feed(&self, channel: &str, app: &velopack::bundle::Manifest, staged: &str) -> Result<VelopackAssetFeed, velopack::Error> {
        let source = self.resolve()?;
        let feed = source.get_release_feed(channel, app, staged);
        *self.resolved.lock().unwrap() = Some(source);
        feed
    }

    fn download_release_entry(&self, asset: &VelopackAsset, local_file: &Path, progress: Option<Sender<i16>>) -> Result<(), velopack::Error> {
        // The feed of release N lists N's full package and its deltas, all
        // uploaded to release N, so the source the feed came from serves them.
        let source = match self.resolved.lock().unwrap().clone() {
            Some(s) => s,
            None => self.resolve()?,
        };
        source.download_release_entry(asset, local_file, progress)
    }
}

/// What the UI should show.
/// For the Settings footer; never shown over the wall.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Idle,
    Downloading(String),
    /// Downloaded; installs when the app next stops.
    Ready(String),
}

/// Background updater. All Velopack calls block on the network, so they run on
/// a worker thread.
pub struct Updater {
    status: Arc<Mutex<Status>>,
    /// Set once an update is downloaded, so `on_exit` can apply it.
    pending: Arc<Mutex<Option<(UpdateManager, VelopackAsset)>>>,
}

fn manager() -> Result<UpdateManager, velopack::Error> {
    UpdateManager::new(Releases::default(), None, None)
}

/// An update downloaded by a previous run that never got to apply it (the app
/// was killed rather than quit): apply it now and restart into it, with the
/// same arguments. Called before the window opens, so nobody sees a flash of
/// the old version. Returns only if there was nothing to apply or it failed.
pub fn apply_staged_on_start() {
    let Ok(manager) = manager() else { return };
    let Some(asset) = manager.get_update_pending_restart() else { return };
    log_info!("[AutoUpdater] applying {} downloaded by a previous run", asset.Version);
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = manager.apply_updates_and_restart_with_args(&asset, &args) {
        log_error!("[AutoUpdater] could not apply {}: {e}", asset.Version);
    }
}

impl Updater {
    /// None when the app was not installed by Velopack (`cargo run`, a copied
    /// binary): there is nothing to update in place, as with `isDev` in Electron.
    pub fn start() -> Option<Self> {
        let manager = match manager() {
            Ok(m) => m,
            Err(e) => {
                log_info!("[AutoUpdater] disabled: {e}");
                return None;
            }
        };
        log_info!("[AutoUpdater] installed version {}", manager.get_current_version_as_string());
        let status = Arc::new(Mutex::new(Status::Idle));
        let pending = Arc::new(Mutex::new(None));
        let (s, p) = (status.clone(), pending.clone());
        std::thread::Builder::new()
            .name("updater".into())
            .spawn(move || run(&manager, &s, &p))
            .ok()?;
        Some(Self { status, pending })
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    /// Install a downloaded update as the app quits, without restarting it:
    /// whatever started the app (the wall's startup script) starts it again.
    pub fn on_exit(&self) {
        if let Some((manager, asset)) = self.pending.lock().unwrap().take() {
            log_info!("[AutoUpdater] installing {} on quit", asset.Version);
            if let Err(e) = manager.wait_exit_then_apply_updates(&asset, true, false, Vec::<String>::new()) {
                log_error!("[AutoUpdater] could not schedule install: {e}");
            }
        }
    }
}

fn run(manager: &UpdateManager, status: &Mutex<Status>, pending: &Mutex<Option<(UpdateManager, VelopackAsset)>>) {
    std::thread::sleep(FIRST_CHECK_AFTER);
    loop {
        check_and_download(manager, status, pending);
        std::thread::sleep(CHECK_EVERY);
    }
}

fn check_and_download(manager: &UpdateManager, status: &Mutex<Status>, pending: &Mutex<Option<(UpdateManager, VelopackAsset)>>) {
    log_info!("[AutoUpdater] checking for update...");
    let info: Box<UpdateInfo> = match manager.check_for_updates() {
        Ok(UpdateCheck::UpdateAvailable(info)) => info,
        Ok(_) => {
            log_info!("[AutoUpdater] up to date");
            return;
        }
        // Logged only: an offline wall tries again in six hours.
        Err(e) => {
            log_warn!("[AutoUpdater] check failed: {e}");
            return;
        }
    };
    let version = info.TargetFullRelease.Version.clone();
    if pending.lock().unwrap().as_ref().is_some_and(|(_, a)| a.Version == version) {
        return;
    }
    log_info!("[AutoUpdater] downloading {version}");
    *status.lock().unwrap() = Status::Downloading(version.clone());
    match manager.download_updates(&info, None) {
        Ok(()) => {
            log_info!("[AutoUpdater] downloaded {version}; installs when the app next stops");
            *pending.lock().unwrap() = Some((manager.clone(), info.TargetFullRelease.clone()));
            *status.lock().unwrap() = Status::Ready(version);
        }
        Err(e) => {
            log_error!("[AutoUpdater] download of {version} failed: {e}");
            *status.lock().unwrap() = Status::Idle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(tag: &str, draft: bool, pre: bool) -> (String, bool, bool) {
        (tag.to_owned(), draft, pre)
    }

    #[test]
    fn skips_drafts_prereleases_and_other_tags() {
        let list = [
            r("v0.4.0", true, false),
            r("v0.3.1", false, true),
            r("nightly", false, false),
            r("v0.3.0", false, false),
            r("v0.2.0", false, false),
        ];
        assert_eq!(newest_tag(&list), Some("v0.3.0"));
    }

    #[test]
    fn none_when_nothing_is_published() {
        assert_eq!(newest_tag(&[r("nightly", false, false), r("v0.1.0", true, false)]), None);
    }
}
