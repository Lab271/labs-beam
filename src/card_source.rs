// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! The source resolution, asked of the capture card (#40).
//!
//! The wall's Elgato 4K60 Pro MK.2 cards are YUAN SC0710s (PCI `12AB:0710`).
//! They always deliver 3840x2160 and fit the source inside it with black
//! around, which is why Beam guesses the picture from its black bars
//! (`crop.rs`) -- and a dark slide can look like bars. But the driver knows
//! what the source sends: Elgato's own engine reads it from a vendor KS
//! property set. Property 210 of that set is the resolution, height in the
//! low 16 bits and width in the high 16; 208 is the frame rate. Measured on
//! the wall on 2026-12-02: 1920x1080, 1920x1200, and 3840x768 from a laptop.
//!
//! The query is read-only (`KSPROPERTY_TYPE_GET`), made on the card's
//! DirectShow filter from this module's own thread, never the capture path
//! (`.claude/CLAUDE.md`): the probe showed it answers while another program
//! streams from the card. Windows only; elsewhere nothing is reported and
//! cropping works as before.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// What a card said about its source: width and height in pixels.
pub type Resolution = (u32, u32);

/// Shared between the app and the query thread: the inputs to ask about,
/// and the last answer for each.
#[derive(Default)]
pub struct Shared {
    pub wanted: Vec<String>,
    pub answers: HashMap<String, Resolution>,
}

/// Is this input an SC0710, the chip whose property set this reads? By the
/// PCI ids in its device path, which Beam's id carries on Windows.
pub fn is_sc0710(id: &str) -> bool {
    id.to_ascii_lowercase().contains("ven_12ab&dev_0710")
}

/// The part of a device path that names the device itself, the same for
/// every interface it exposes: Media Foundation's link and DirectShow's
/// path differ only in the `#{interface class}` segment.
#[cfg_attr(not(windows), allow(dead_code))] // called by the Windows query
pub fn device_key(path: &str) -> String {
    let p = path.to_ascii_lowercase();
    let p = p.strip_prefix("camera-").unwrap_or(&p);
    // \\?\pci#ven..#4&381bec2&0&0019#{e5323777-...}\{6f814be9-...}
    match p.rfind("#{") {
        Some(i) => match p[i..].find('}') {
            Some(j) => format!("{}{}", &p[..i], &p[i + j + 1..]),
            None => p.to_owned(),
        },
        None => p.to_owned(),
    }
}

/// Property 210's value as a resolution, or None for anything no source
/// would send (no signal reads as nonsense or zero, presumably).
#[cfg_attr(not(windows), allow(dead_code))] // called by the Windows query
pub fn parse_resolution(raw: u32) -> Option<Resolution> {
    let (w, h) = (raw >> 16, raw & 0xffff);
    ((320..=8192).contains(&w) && (200..=4320).contains(&h)).then_some((w, h))
}

/// Start asking. Returns the shared state the app writes `wanted` into and
/// reads `answers` from; on other systems a thread that does nothing is not
/// worth having, so nothing runs.
pub fn start() -> Arc<Mutex<Shared>> {
    let shared = Arc::new(Mutex::new(Shared::default()));
    #[cfg(windows)]
    {
        let s = shared.clone();
        let spawned = std::thread::Builder::new().name("card-source".into()).spawn(move || windows_query::run(&s));
        if let Err(e) = spawned {
            crate::filelog::log_warn!("[Crop] could not start the card query: {e}");
        }
    }
    shared
}

#[cfg(windows)]
mod windows_query {
    use super::{Shared, device_key, parse_resolution};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Duration;
    use windows::Win32::Media::DirectShow::{IBaseFilter, ICreateDevEnum};
    use windows::Win32::Media::KernelStreaming::{IKsControl, KSIDENTIFIER, KSPROPERTY_TYPE_GET};
    use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, IEnumMoniker, IMoniker};
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::{BSTR, GUID, Interface, w};

    /// The MK.2's vendor property set (`PROPSETID_4K60PROMK2_CUSTOM_PROP`).
    const SET: GUID = GUID::from_u128(0xd1e5209f_68fd_4529_bee0_5e7a1f479226);
    /// DirectShow's device enumerator and its video capture category (the
    /// windows crate has them only under MediaFoundation).
    const CLSID_SYSTEM_DEVICE_ENUM: GUID = GUID::from_u128(0x62be5d10_60eb_11d0_bd3b_00a0c911ce86);
    const VIDEO_INPUT_CATEGORY: GUID = GUID::from_u128(0x860bb310_5d01_11d0_bd3b_00a0c911ce86);
    const RESOLUTION: u32 = 210;
    const EVERY: Duration = Duration::from_secs(2);

    pub fn run(shared: &Mutex<Shared>) {
        if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            crate::filelog::log_warn!("[Crop] card query: COM: {e}");
            return;
        }
        // Filters stay open between polls: binding one is the expensive part.
        let mut filters: HashMap<String, IKsControl> = HashMap::new();
        loop {
            let wanted = shared.lock().map(|s| s.wanted.clone()).unwrap_or_default();
            let mut answers = HashMap::new();
            if !wanted.is_empty() {
                let keys: Vec<(String, String)> = wanted.iter().map(|id| (device_key(id), id.clone())).collect();
                if keys.iter().any(|(k, _)| !filters.contains_key(k)) {
                    open_missing(&keys, &mut filters);
                }
                for (key, id) in &keys {
                    let Some(ks) = filters.get(key) else { continue };
                    match read_u32(ks, RESOLUTION) {
                        Some(raw) => {
                            if let Some(r) = parse_resolution(raw) {
                                answers.insert(id.clone(), r);
                            }
                        }
                        // A replugged or reset card: open it again next time.
                        None => {
                            filters.remove(key);
                        }
                    }
                }
            }
            filters.retain(|k, _| wanted.iter().any(|id| &device_key(id) == k));
            if let Ok(mut s) = shared.lock() {
                s.answers = answers;
            }
            std::thread::sleep(EVERY);
        }
    }

    /// Bind the DirectShow filter of each wanted card not yet open.
    fn open_missing(keys: &[(String, String)], filters: &mut HashMap<String, IKsControl>) {
        let result = (|| -> windows::core::Result<()> { unsafe {
            let devenum: ICreateDevEnum = CoCreateInstance(&CLSID_SYSTEM_DEVICE_ENUM, None, CLSCTX_INPROC_SERVER)?;
            let mut en: Option<IEnumMoniker> = None;
            devenum.CreateClassEnumerator(&VIDEO_INPUT_CATEGORY, &mut en, 0)?;
            let Some(en) = en else { return Ok(()) };
            loop {
                let mut m: [Option<IMoniker>; 1] = [None];
                if en.Next(&mut m, None).is_err() {
                    break;
                }
                let Some(moniker) = m[0].take() else { break };
                let Ok(bag) = moniker.BindToStorage::<_, _, IPropertyBag>(None, None) else { continue };
                let mut path = VARIANT::default();
                if bag.Read(w!("DevicePath"), &mut path, None).is_err() {
                    continue;
                }
                let Ok(path) = BSTR::try_from(&path) else { continue };
                let key = device_key(&path.to_string());
                if filters.contains_key(&key) || !keys.iter().any(|(k, _)| k == &key) {
                    continue;
                }
                match moniker.BindToObject::<_, _, IBaseFilter>(None, None).and_then(|f| f.cast::<IKsControl>()) {
                    Ok(ks) => {
                        crate::filelog::log_info!("[Crop] asking {key} for its source resolution");
                        filters.insert(key, ks);
                    }
                    Err(e) => crate::filelog::log_warn!("[Crop] card query: could not open {key}: {e}"),
                }
            }
            Ok(())
        } })();
        if let Err(e) = result {
            crate::filelog::log_warn!("[Crop] card query: listing devices: {e}");
        }
    }

    /// GET one 32-bit property of the set. None if the card does not answer.
    fn read_u32(ks: &IKsControl, id: u32) -> Option<u32> {
        let mut prop = KSIDENTIFIER::default();
        prop.Anonymous.Anonymous.Set = SET;
        prop.Anonymous.Anonymous.Id = id;
        prop.Anonymous.Anonymous.Flags = KSPROPERTY_TYPE_GET;
        let mut value = 0u32;
        let mut got = 0u32;
        let r = unsafe {
            ks.KsProperty(
                &prop,
                size_of::<KSIDENTIFIER>() as u32,
                (&raw mut value).cast(),
                size_of::<u32>() as u32,
                &mut got,
            )
        };
        (r.is_ok() && got >= 4).then_some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_resolutions_measured_on_the_wall() {
        // id 210's bytes as read, little-endian.
        assert_eq!(parse_resolution(u32::from_le_bytes([0x38, 0x04, 0x80, 0x07])), Some((1920, 1080)));
        assert_eq!(parse_resolution(u32::from_le_bytes([0xB0, 0x04, 0x80, 0x07])), Some((1920, 1200)));
        assert_eq!(parse_resolution(u32::from_le_bytes([0x00, 0x03, 0x00, 0x0F])), Some((3840, 768)));
    }

    #[test]
    fn nonsense_is_no_answer() {
        assert_eq!(parse_resolution(0), None);
        assert_eq!(parse_resolution(u32::MAX), None);
        assert_eq!(parse_resolution(1), None);
    }

    #[test]
    fn media_foundation_and_directshow_name_the_same_card() {
        let mf = r"camera-\\?\pci#ven_12ab&dev_0710&subsys_000e1cfa&rev_00#4&381bec2&0&0019#{e5323777-f976-4f5b-9b55-b94699c46e44}\{6f814be9-9af6-43cf-9249-c03401000226}";
        let ds = r"\\?\pci#ven_12ab&dev_0710&subsys_000e1cfa&rev_00#4&381bec2&0&0019#{65e8773d-8f56-11d0-a3b9-00a0c9223196}\{6f814be9-9af6-43cf-9249-c03401000226}";
        let other = r"\\?\pci#ven_12ab&dev_0710&subsys_000e1cfa&rev_00#4&64a0be6&0&0019#{65e8773d-8f56-11d0-a3b9-00a0c9223196}\{6f814be9-9af6-43cf-9249-c03402000226}";
        assert_eq!(device_key(mf), device_key(ds));
        assert_ne!(device_key(mf), device_key(other));
    }

    #[test]
    fn only_the_sc0710_is_asked() {
        assert!(is_sc0710(r"camera-\\?\pci#ven_12ab&dev_0710&subsys_000e1cfa#4&381bec2"));
        assert!(!is_sc0710(r"camera-\\?\decklink#avstream#6&29f5cae&0&0#{e5323777}\decklinkcapture1"));
        assert!(!is_sc0710("mock-input-1"));
    }
}
