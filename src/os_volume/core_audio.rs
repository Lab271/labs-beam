// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! macOS: the default output device's virtual main volume and mute, through
//! CoreAudio's property API -- what the menu-bar volume and the volume keys
//! change.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress, AudioObjectSetPropertyData,
    kAudioDevicePropertyMute, kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};

use super::{Backend, Reading};

/// `kAudioHardwareServiceDeviceProperty_VirtualMainVolume` ('vmvc'), from
/// AudioToolbox's AudioServices.h; defined here rather than pulling in
/// AudioToolbox's bindings for one constant. The scalar the menu bar shows,
/// over every channel of the device.
const VIRTUAL_MAIN_VOLUME: u32 = u32::from_be_bytes(*b"vmvc");

#[derive(Debug, Default)]
pub struct Endpoint;

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain }
}

fn get<T: Copy + Default>(object: AudioObjectID, addr: AudioObjectPropertyAddress) -> Result<T, i32> {
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: the address and the out-buffer are valid for the call, and
    // `size` is the buffer's size, which CoreAudio does not write past.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    if status == 0 { Ok(value) } else { Err(status) }
}

fn put<T: Copy>(object: AudioObjectID, addr: AudioObjectPropertyAddress, value: T) -> Result<(), i32> {
    let mut value = value;
    // SAFETY: as `get`; CoreAudio only reads `size` bytes of `value`.
    let status = unsafe {
        AudioObjectSetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            size_of::<T>() as u32,
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    if status == 0 { Ok(()) } else { Err(status) }
}

fn default_output() -> Result<AudioObjectID, String> {
    let addr = address(kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal);
    match get::<AudioObjectID>(kAudioObjectSystemObject as AudioObjectID, addr) {
        Ok(0) => Err("no default output device".into()),
        Ok(id) => Ok(id),
        Err(status) => Err(format!("default output device: OSStatus {status}")),
    }
}

impl Backend for Endpoint {
    fn read(&mut self) -> Result<Reading, String> {
        let device = default_output()?;
        let level = get::<f32>(device, address(VIRTUAL_MAIN_VOLUME, kAudioObjectPropertyScopeOutput))
            .map_err(|s| format!("the default output has no volume control (OSStatus {s})"))?;
        // Not every device has a mute; one without is never muted.
        let muted = get::<u32>(device, address(kAudioDevicePropertyMute, kAudioObjectPropertyScopeOutput)).is_ok_and(|m| m != 0);
        Ok(Reading { level, muted })
    }

    fn set(&mut self, level: f32) -> Result<(), String> {
        let device = default_output()?;
        put(device, address(VIRTUAL_MAIN_VOLUME, kAudioObjectPropertyScopeOutput), level.clamp(0.0, 1.0))
            .map_err(|s| format!("setting the volume: OSStatus {s}"))?;
        if level > 0.0 {
            let _ = put(device, address(kAudioDevicePropertyMute, kAudioObjectPropertyScopeOutput), 0u32);
        }
        Ok(())
    }
}
