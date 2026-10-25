// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Which program has a camera open (#78): Windows records every camera user
//! under HKCU `CapabilityAccessManager\ConsentStore\webcam`, and writes
//! `LastUsedTimeStop = 0` while the camera is open.
//!
//! Read-only (`KEY_READ`), and nothing here ever stops another program. The
//! store is per program, not per device, so it names who has *a* camera open.
//! The parsing is pure and unit tested; the registry reader is Windows only.
// Elsewhere only the tests call the parsing.
#![cfg_attr(not(windows), allow(dead_code))]

/// One program's entry in the consent store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The key name: `C:#Program Files#Input Viewer#Input Viewer.exe`, or a
    /// package family name such as `Microsoft.WindowsCamera_8wekyb3d8bbwe`.
    pub key: String,
    pub start: Option<u64>,
    pub stop: Option<u64>,
}

/// `C:#Program Files#Input Viewer#Input Viewer.exe` -> `Input Viewer.exe`;
/// a packaged key `Microsoft.WindowsCamera_8wekyb3d8bbwe` ->
/// `Microsoft.WindowsCamera`.
pub fn program_name(key: &str) -> String {
    match key.rsplit_once('#') {
        Some((_, exe)) => exe.to_owned(),
        None => key.rsplit_once('_').map_or(key, |(package, _)| package).to_owned(),
    }
}

/// Windows writes `LastUsedTimeStop = 0` while the camera is open.
pub fn in_use_now(e: &Entry) -> bool {
    e.start.is_some_and(|s| s != 0) && e.stop == Some(0)
}

/// Who has a camera open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    /// Other programs (sorted, deduplicated).
    Programs(Vec<String>),
    /// Only Beam itself: a handle that did not close.
    Beam,
}

impl Holder {
    /// For Settings, and the log.
    pub fn describe(&self) -> String {
        match self {
            Holder::Programs(names) => names.join(" or "),
            Holder::Beam => "Beam itself (a handle that did not close)".into(),
        }
    }
}

/// Other programs with a camera open (sorted, deduplicated, own exe dropped,
/// compared case-insensitively). Beam itself only when it is the sole holder
/// AND has no other card streaming: the store is per program, not per device,
/// so Beam streaming card A is listed while card B fails.
pub fn holder(entries: &[Entry], own_exe: &str, beam_streams_another_card: bool) -> Option<Holder> {
    let mut others = Vec::new();
    let mut own = false;
    for e in entries.iter().filter(|e| in_use_now(e)) {
        let name = program_name(&e.key);
        if name.eq_ignore_ascii_case(own_exe) {
            own = true;
        } else {
            others.push(name);
        }
    }
    others.sort();
    others.dedup();
    if !others.is_empty() {
        Some(Holder::Programs(others))
    } else if own && !beam_streams_another_card {
        Some(Holder::Beam)
    } else {
        None
    }
}

/// Who holds a camera now. None when nobody does, or the store cannot be read.
#[cfg(windows)]
pub fn holder_now(beam_streams_another_card: bool) -> Option<Holder> {
    let own = std::env::current_exe().ok()?.file_name()?.to_string_lossy().into_owned();
    holder(&read().ok()?, &own, beam_streams_another_card)
}

#[cfg(not(windows))]
pub fn holder_now(_: bool) -> Option<Holder> {
    None
}

#[cfg(windows)]
const SUCCESS: u32 = 0;
#[cfg(windows)]
const FILE_NOT_FOUND: u32 = 2;
#[cfg(windows)]
const MORE_DATA: u32 = 234;

/// Every entry in the webcam consent store. A missing root is no entries.
#[cfg(windows)]
pub fn read() -> Result<Vec<Entry>, String> {
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER};
    use windows::core::w;

    let mut root = HKEY::default();
    let path = w!("Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\webcam");
    match open(HKEY_CURRENT_USER, path, &mut root) {
        FILE_NOT_FOUND => return Ok(Vec::new()),
        SUCCESS => {}
        e => return Err(format!("opening the webcam consent store failed (error {e})")),
    }
    let mut out = Vec::new();
    for name in subkeys(root) {
        if name == "NonPackaged" {
            let mut np = HKEY::default();
            if open_name(root, &name, &mut np) == SUCCESS {
                for child in subkeys(np) {
                    push_entry(np, &child, &mut out);
                }
                close(np);
            }
        } else {
            push_entry(root, &name, &mut out);
        }
    }
    close(root);
    Ok(out)
}

#[cfg(windows)]
fn open(
    parent: windows::Win32::System::Registry::HKEY,
    path: windows::core::PCWSTR,
    out: &mut windows::Win32::System::Registry::HKEY,
) -> u32 {
    use windows::Win32::System::Registry::{KEY_READ, RegOpenKeyExW};
    // SAFETY: `path` is NUL terminated and `out` is a valid HKEY slot.
    unsafe { RegOpenKeyExW(parent, path, Some(0), KEY_READ, out) }.0
}

#[cfg(windows)]
fn open_name(parent: windows::Win32::System::Registry::HKEY, name: &str, out: &mut windows::Win32::System::Registry::HKEY) -> u32 {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    open(parent, windows::core::PCWSTR(wide.as_ptr()), out)
}

#[cfg(windows)]
fn close(key: windows::Win32::System::Registry::HKEY) {
    // SAFETY: `key` was opened by us and is closed once.
    let _ = unsafe { windows::Win32::System::Registry::RegCloseKey(key) };
}

/// The names of a key's subkeys. A name too long for the buffer is skipped.
#[cfg(windows)]
fn subkeys(key: windows::Win32::System::Registry::HKEY) -> Vec<String> {
    use windows::Win32::System::Registry::RegEnumKeyExW;
    use windows::core::PWSTR;

    let mut names = Vec::new();
    for index in 0.. {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` u16s; the optional arguments are unused.
        let r = unsafe { RegEnumKeyExW(key, index, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) }.0;
        match r {
            SUCCESS => names.push(String::from_utf16_lossy(&buf[..len as usize])),
            MORE_DATA => {}
            _ => break,
        }
    }
    names
}

#[cfg(windows)]
fn push_entry(parent: windows::Win32::System::Registry::HKEY, name: &str, out: &mut Vec<Entry>) {
    use windows::Win32::System::Registry::HKEY;
    use windows::core::w;

    let mut key = HKEY::default();
    if open_name(parent, name, &mut key) != SUCCESS {
        return;
    }
    out.push(Entry { key: name.to_owned(), start: qword(key, w!("LastUsedTimeStart")), stop: qword(key, w!("LastUsedTimeStop")) });
    close(key);
}

#[cfg(windows)]
fn qword(key: windows::Win32::System::Registry::HKEY, value: windows::core::PCWSTR) -> Option<u64> {
    use windows::Win32::System::Registry::{RRF_RT_REG_QWORD, RegGetValueW};
    use windows::core::PCWSTR;

    let mut data = 0u64;
    let mut size = size_of::<u64>() as u32;
    let out = Some(&mut data as *mut u64 as *mut core::ffi::c_void);
    // SAFETY: `data` is `size` bytes; the subkey is null, so `key` itself is read.
    let r = unsafe { RegGetValueW(key, PCWSTR::null(), value, RRF_RT_REG_QWORD, None, out, Some(&mut size)) };
    (r.0 == SUCCESS).then_some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str, start: u64, stop: u64) -> Entry {
        Entry { key: key.into(), start: Some(start), stop: Some(stop) }
    }

    const VIEWER: &str = "C:#Program Files#Input Viewer#Input Viewer.exe";

    #[test]
    fn a_nonpackaged_key_names_its_exe() {
        assert_eq!(program_name(VIEWER), "Input Viewer.exe");
    }

    #[test]
    fn a_packaged_key_names_its_package() {
        assert_eq!(program_name("Microsoft.WindowsCamera_8wekyb3d8bbwe"), "Microsoft.WindowsCamera");
    }

    #[test]
    fn only_a_zero_stop_is_in_use() {
        let e = |start, stop| Entry { key: "k".into(), start, stop };
        assert!(in_use_now(&e(Some(5), Some(0))));
        assert!(!in_use_now(&e(Some(5), Some(9))));
        assert!(!in_use_now(&e(Some(0), Some(0))));
        assert!(!in_use_now(&e(None, Some(0))));
        assert!(!in_use_now(&e(Some(5), None)));
    }

    #[test]
    fn the_other_program_is_named_not_beam() {
        let entries = [entry(VIEWER, 5, 0), entry("C:#Beam#beam.exe", 5, 0)];
        assert_eq!(holder(&entries, "beam.exe", true), Some(Holder::Programs(vec!["Input Viewer.exe".into()])));
    }

    #[test]
    fn beam_alone_is_beam_itself_only_without_another_card() {
        let entries = [entry("C:#Beam#beam.exe", 5, 0)];
        assert_eq!(holder(&entries, "beam.exe", false), Some(Holder::Beam));
        assert_eq!(holder(&entries, "beam.exe", true), None);
    }

    #[test]
    fn own_exe_matches_case_insensitively() {
        assert_eq!(holder(&[entry("C:#Beam#BEAM.EXE", 5, 0)], "beam.exe", false), Some(Holder::Beam));
    }

    #[test]
    fn nothing_in_use_is_none() {
        assert_eq!(holder(&[], "beam.exe", false), None);
        assert_eq!(holder(&[entry(VIEWER, 5, 9)], "beam.exe", false), None);
    }

    #[test]
    fn several_programs_are_sorted_and_deduplicated() {
        let entries = [entry("C:#obs#obs64.exe", 5, 0), entry(VIEWER, 5, 0), entry("D:#copy#obs64.exe", 5, 0)];
        let h = holder(&entries, "beam.exe", false).unwrap();
        assert_eq!(h, Holder::Programs(vec!["Input Viewer.exe".into(), "obs64.exe".into()]));
        assert_eq!(h.describe(), "Input Viewer.exe or obs64.exe");
    }

    #[test]
    fn beam_describes_itself() {
        assert_eq!(Holder::Beam.describe(), "Beam itself (a handle that did not close)");
    }

    #[cfg(windows)]
    #[test]
    fn reading_the_consent_store_never_fails() {
        assert!(read().is_ok());
    }
}
