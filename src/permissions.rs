// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Asking for microphone access up front (ADR 0051). Beam captures each
//! card's sound, and on macOS a bundled app without a grant (and without
//! `NSMicrophoneUsageDescription`) is killed on its first audio capture.
//! The camera request lives in `capture::camera_initialize`.

#[cfg(target_os = "macos")]
mod mac {
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, Bool};

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVMediaTypeAudio: &'static AnyObject;
    }

    /// Ask for microphone access; `on_done` gets the answer, possibly on
    /// another thread and possibly at once if it was answered before.
    pub fn request_microphone(on_done: impl Fn(bool) + Send + Sync + 'static) {
        let Some(class) = AnyClass::get(c"AVCaptureDevice") else {
            on_done(false);
            return;
        };
        let handler = RcBlock::new(move |granted: Bool| on_done(granted.as_bool()));
        // SAFETY: +[AVCaptureDevice requestAccessForMediaType:completionHandler:] takes an
        // AVMediaType (NSString) and a void(^)(BOOL) block, which it copies.
        unsafe {
            let _: () = msg_send![class, requestAccessForMediaType: AVMediaTypeAudio, completionHandler: &*handler];
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac::request_microphone;

/// Windows has only the Settings privacy toggles; there is nothing to ask.
#[cfg(not(target_os = "macos"))]
pub fn request_microphone(on_done: impl Fn(bool) + Send + Sync + 'static) {
    on_done(true);
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_bundle_declares_camera_and_microphone_use() {
        let plist = include_str!("../packaging/macos/Info.plist");
        assert!(plist.contains("<key>NSCameraUsageDescription</key>"));
        assert!(plist.contains("<key>NSMicrophoneUsageDescription</key>"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn elsewhere_access_is_granted_at_once() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let s = seen.clone();
        super::request_microphone(move |granted| *s.lock().unwrap() = Some(granted));
        assert_eq!(*seen.lock().unwrap(), Some(true));
    }
}
