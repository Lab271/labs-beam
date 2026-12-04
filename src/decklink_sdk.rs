// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! The few interfaces of Blackmagic's DeckLink API that Beam uses (#110),
//! written out from the SDK 12.0 IDL (`DeckLinkAPI.idl`, as OBS ships it;
//! Blackmagic's licence allows it). Desktop Video registers the API
//! (`DeckLinkAPI64.dll`) and keeps answering older interface ids, so these
//! work on the wall's driver 16.6.
//!
//! Why not the WDM device everything else goes through: Media Foundation
//! cannot even activate it (`MF_E_INVALIDMEDIATYPE`), and DirectShow offers
//! 196 modes and delivers only the one the source happens to send. The SDK
//! detects the source's mode itself and follows it when it changes.
//!
//! Only the methods up to the last one used are declared, in IDL order: a
//! COM vtable is positional. Interface parameters are raw pointers, borrowed
//! with `from_raw_borrowed`.

#![allow(non_snake_case, dead_code, clippy::missing_safety_doc, clippy::too_many_arguments)]

use std::ffi::c_void;
use windows::core::{BSTR, GUID, HRESULT, IUnknown, IUnknown_Vtbl, interface};

pub const CLSID_CDECKLINK_ITERATOR: GUID = GUID::from_u128(0xBA6C6F44_6DA5_4DCE_94AA_EE2D1372A676);

// BMDPixelFormat
pub const FORMAT_8BIT_YUV: u32 = 0x3276_7579; // '2vuy': UYVY
pub const FORMAT_8BIT_BGRA: u32 = 0x4247_5241; // 'BGRA'
// BMDVideoInputFlags
pub const INPUT_ENABLE_FORMAT_DETECTION: u32 = 1;
// BMDVideoInputFormatChangedEvents
pub const INPUT_DISPLAY_MODE_CHANGED: u32 = 1;
pub const INPUT_COLORSPACE_CHANGED: u32 = 1 << 2;
// BMDDetectedVideoInputFormatFlags
pub const DETECTED_YCBCR422: u32 = 1;
pub const DETECTED_RGB444: u32 = 1 << 1;
// BMDFrameFlags
pub const FRAME_HAS_NO_INPUT_SOURCE: u32 = 1 << 31;
// Audio
pub const AUDIO_48KHZ: u32 = 48_000;
pub const AUDIO_16BIT: u32 = 16;
pub const AUDIO_32BIT: u32 = 32;
// BMDDeckLinkAttributeID
pub const ATTR_SUB_DEVICE_INDEX: u32 = 0x7375_6269; // 'subi'
pub const ATTR_PERSISTENT_ID: u32 = 0x7065_6964; // 'peid'
pub const ATTR_TOPOLOGICAL_ID: u32 = 0x746F_6964; // 'toid'
pub const ATTR_DEVICE_HANDLE: u32 = 0x6465_7668; // 'devh'
pub const ATTR_SUPPORTS_INPUT_FORMAT_DETECTION: u32 = 0x696E_6664; // 'infd'
pub const ATTR_PROFILE_ID: u32 = 0x7072_6964; // 'prid': '4dhd' and the like
pub const ATTR_DUPLEX: u32 = 0x6475_7078; // 'dupx': 'dxha' half, 'dxfu' full, 'dxin' inactive
pub const ATTR_VIDEO_INPUT_CONNECTIONS: u32 = 0x7669_636E; // 'vicn': bit field
pub const ATTR_VIDEO_OUTPUT_CONNECTIONS: u32 = 0x766F_636E; // 'vocn'
// BMDDeckLinkConfigurationID
pub const CONFIG_VIDEO_INPUT_CONNECTION: u32 = 0x7669_636E; // 'vicn'
// BMDDeckLinkStatusID
pub const STATUS_DETECTED_VIDEO_INPUT_MODE: u32 = 0x6476_696D; // 'dvim'
pub const STATUS_CURRENT_VIDEO_INPUT_MODE: u32 = 0x6376_696D; // 'cvim'
pub const STATUS_VIDEO_INPUT_SIGNAL_LOCKED: u32 = 0x7669_736C; // 'visl'
pub const STATUS_BUSY: u32 = 0x6275_7379; // 'busy': 1 capturing, 2 playing out
pub const STATUS_DETECTED_SDI_LINK: u32 = 0x6473_6C63; // 'dslc'

/// Any display mode will do to start with: format detection switches to
/// the source's own on the first frame.
pub const MODE_HD1080P6000: u32 = 0x4870_3630; // 'Hp60'

#[interface("50FB36CD-3063-4B73-BDBB-958087F2D8BA")]
pub unsafe trait IDeckLinkIterator: IUnknown {
    pub fn Next(&self, deck: *mut *mut c_void) -> HRESULT;
}

#[interface("C418FBDD-0587-48ED-8FE5-640F0A14AF91")]
pub unsafe trait IDeckLink: IUnknown {
    pub fn GetModelName(&self, name: *mut BSTR) -> HRESULT;
    pub fn GetDisplayName(&self, name: *mut BSTR) -> HRESULT;
}

#[interface("17D4BF8E-4911-473A-80A0-731CF6FF345B")]
pub unsafe trait IDeckLinkProfileAttributes: IUnknown {
    pub fn GetFlag(&self, id: u32, value: *mut i32) -> HRESULT;
    pub fn GetInt(&self, id: u32, value: *mut i64) -> HRESULT;
    pub fn GetFloat(&self, id: u32, value: *mut f64) -> HRESULT;
    pub fn GetString(&self, id: u32, value: *mut BSTR) -> HRESULT;
}

#[interface("5F558200-4028-49BC-BEAC-DB3FA4A96E46")]
pub unsafe trait IDeckLinkStatus: IUnknown {
    pub fn GetFlag(&self, id: u32, value: *mut i32) -> HRESULT;
    pub fn GetInt(&self, id: u32, value: *mut i64) -> HRESULT;
}

#[interface("912F634B-2D4E-40A4-8AAB-8D80B73F1289")]
pub unsafe trait IDeckLinkConfiguration: IUnknown {
    pub fn SetFlag(&self, id: u32, value: i32) -> HRESULT;
    pub fn GetFlag(&self, id: u32, value: *mut i32) -> HRESULT;
    pub fn SetInt(&self, id: u32, value: i64) -> HRESULT;
    pub fn GetInt(&self, id: u32, value: *mut i64) -> HRESULT;
}

#[interface("3EB2C1AB-0A3D-4523-A3AD-F40D7FB14E78")]
pub unsafe trait IDeckLinkDisplayMode: IUnknown {
    pub fn GetName(&self, name: *mut BSTR) -> HRESULT;
    pub fn GetDisplayMode(&self) -> u32;
    pub fn GetWidth(&self) -> i32;
    pub fn GetHeight(&self) -> i32;
    pub fn GetFrameRate(&self, duration: *mut i64, scale: *mut i64) -> HRESULT;
}

#[interface("C21CDB6E-F414-46E4-A636-80A566E0ED37")]
pub unsafe trait IDeckLinkInput: IUnknown {
    pub fn DoesSupportVideoMode(&self, connection: u32, mode: u32, pixel: u32, conversion: u32, flags: u32, actual: *mut u32, supported: *mut i32) -> HRESULT;
    pub fn GetDisplayMode(&self, mode: u32, result: *mut *mut c_void) -> HRESULT;
    pub fn GetDisplayModeIterator(&self, iterator: *mut *mut c_void) -> HRESULT;
    pub fn SetScreenPreviewCallback(&self, callback: *mut c_void) -> HRESULT;
    pub fn EnableVideoInput(&self, mode: u32, pixel: u32, flags: u32) -> HRESULT;
    pub fn DisableVideoInput(&self) -> HRESULT;
    pub fn GetAvailableVideoFrameCount(&self, count: *mut u32) -> HRESULT;
    pub fn SetVideoInputFrameMemoryAllocator(&self, allocator: *mut c_void) -> HRESULT;
    pub fn EnableAudioInput(&self, rate: u32, sample_type: u32, channels: u32) -> HRESULT;
    pub fn DisableAudioInput(&self) -> HRESULT;
    pub fn GetAvailableAudioSampleFrameCount(&self, count: *mut u32) -> HRESULT;
    pub fn StartStreams(&self) -> HRESULT;
    pub fn StopStreams(&self) -> HRESULT;
    pub fn PauseStreams(&self) -> HRESULT;
    pub fn FlushStreams(&self) -> HRESULT;
    pub fn SetCallback(&self, callback: *mut c_void) -> HRESULT;
}

#[interface("C6FCE4C9-C4E4-4047-82FB-5D238232A902")]
pub unsafe trait IDeckLinkInputCallback: IUnknown {
    pub fn VideoInputFormatChanged(&self, events: u32, mode: *mut c_void, flags: u32) -> HRESULT;
    pub fn VideoInputFrameArrived(&self, frame: *mut c_void, audio: *mut c_void) -> HRESULT;
}

#[interface("05CFE374-537C-4094-9A57-680525118F44")]
pub unsafe trait IDeckLinkVideoInputFrame: IUnknown {
    // IDeckLinkVideoFrame
    pub fn GetWidth(&self) -> i32;
    pub fn GetHeight(&self) -> i32;
    pub fn GetRowBytes(&self) -> i32;
    pub fn GetPixelFormat(&self) -> u32;
    pub fn GetFlags(&self) -> u32;
    pub fn GetBytes(&self, buffer: *mut *mut c_void) -> HRESULT;
}

#[interface("E43D5870-2894-11DE-8C30-0800200C9A66")]
pub unsafe trait IDeckLinkAudioInputPacket: IUnknown {
    pub fn GetSampleFrameCount(&self) -> i32;
    pub fn GetBytes(&self, buffer: *mut *mut c_void) -> HRESULT;
}

/// A four-character code as text: 'Hp60' and the like.
pub fn fourcc(v: u32) -> String {
    v.to_be_bytes().iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '?' }).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn fourccs_read_as_the_idl_writes_them() {
        assert_eq!(super::fourcc(super::MODE_HD1080P6000), "Hp60");
        assert_eq!(super::fourcc(super::FORMAT_8BIT_YUV), "2vuy");
        assert_eq!(super::fourcc(super::STATUS_DETECTED_VIDEO_INPUT_MODE), "dvim");
    }
}
