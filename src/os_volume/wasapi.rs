// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Windows: the default render endpoint's master volume and mute, through
//! `IAudioEndpointVolume` -- the slider in the Windows volume mixer. The same
//! interface Electron reached by compiling C# in PowerShell on every call.

use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};

use super::{Backend, Reading};

/// COM is initialised on first use, on the worker thread that owns this.
#[derive(Debug, Default)]
pub struct Endpoint {
    com: bool,
}

impl Endpoint {
    /// The default endpoint's volume, looked up afresh so a change of default
    /// device is followed. `eConsole`, the role cpal plays to.
    fn volume(&mut self) -> Result<IAudioEndpointVolume, String> {
        if !self.com {
            // SAFETY: called on the worker thread, which nothing else in Beam
            // initialises COM on; it lives for the app's lifetime.
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().map_err(|e| format!("COM: {e}"))?;
            self.com = true;
        }
        // SAFETY: plain COM calls on an initialised thread; the interfaces
        // are reference-counted by the windows crate.
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("device enumerator: {e}"))?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|e| format!("no default output device: {e}"))?;
            device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).map_err(|e| format!("endpoint volume: {e}"))
        }
    }
}

impl Backend for Endpoint {
    fn read(&mut self) -> Result<Reading, String> {
        let volume = self.volume()?;
        // SAFETY: as above.
        unsafe {
            let level = volume.GetMasterVolumeLevelScalar().map_err(|e| format!("reading the volume: {e}"))?;
            let muted = volume.GetMute().map(|m| m.as_bool()).unwrap_or(false);
            Ok(Reading { level, muted })
        }
    }

    fn set(&mut self, level: f32) -> Result<(), String> {
        let volume = self.volume()?;
        // SAFETY: as above. A null event context: Beam does not listen for
        // its own change notifications.
        unsafe {
            volume.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null()).map_err(|e| format!("setting the volume: {e}"))?;
            if level > 0.0 {
                let _ = volume.SetMute(false, std::ptr::null());
            }
        }
        Ok(())
    }
}
