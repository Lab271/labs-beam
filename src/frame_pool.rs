// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Frame buffers that come back when the last reader lets go (#7).
//!
//! A 3840x2160 YUY2 frame is 16.6 MB. Allocated fresh every frame, that is
//! memory the OS has to map and zero before the copy into it even starts --
//! about 4,000 page faults a frame, twice per frame on the wall (nokhwa
//! copied into a `Vec`, then into `Bytes`), at up to 60 frames a second per
//! card. A pooled buffer is written over in place: its pages are already
//! mapped and warm.
//!
//! The producer (a capture thread) `take`s a buffer, fills it, and `share`s
//! it as `Bytes`. When the last `Bytes` clone is dropped -- on the UI thread
//! after the upload, on the reference thread, wherever -- the buffer goes
//! back over a channel. Nothing is locked: the readers only ever send, and
//! only the producer receives. However many frames are in flight, each has
//! its own buffer; the pool only grows to the most ever in flight at once.

use std::sync::mpsc::{Receiver, Sender, channel};

/// Owned by the producing thread.
pub struct FramePool {
    back: Sender<Vec<u8>>,
    returned: Receiver<Vec<u8>>,
    /// Buffers ever allocated, for the log.
    pub allocated: usize,
}

impl Default for FramePool {
    fn default() -> Self {
        Self::new()
    }
}

impl FramePool {
    pub fn new() -> Self {
        let (back, returned) = channel();
        Self { back, returned, allocated: 0 }
    }

    /// An empty buffer with room for `len` bytes: a returned one if any is
    /// waiting, else a new one.
    #[cfg_attr(not(all(windows, feature = "camera")), allow(dead_code))]
    pub fn take(&mut self, len: usize) -> Vec<u8> {
        let mut buf = self.returned.try_recv().unwrap_or_else(|_| {
            self.allocated += 1;
            Vec::new()
        });
        buf.clear();
        buf.reserve(len);
        buf
    }

    /// A buffer of exactly `len` bytes, and whether it is new (zeroed). A
    /// returned buffer of that length keeps what it held -- an earlier frame
    /// from this pool -- for a producer that only rewrites what changed.
    pub fn take_reusable(&mut self, len: usize) -> (Vec<u8>, bool) {
        if let Ok(buf) = self.returned.try_recv()
            && buf.len() == len
        {
            return (buf, false);
        }
        self.allocated += 1;
        (vec![0; len], true)
    }

    /// Hand `buf` to readers; it comes back to this pool when they are done.
    pub fn share(&self, buf: Vec<u8>) -> bytes::Bytes {
        bytes::Bytes::from_owner(Pooled { buf, back: self.back.clone() })
    }
}

/// Sends its buffer home on drop. If the pool is gone, the buffer is freed.
struct Pooled {
    buf: Vec<u8>,
    back: Sender<Vec<u8>>,
}

impl AsRef<[u8]> for Pooled {
    fn as_ref(&self) -> &[u8] {
        &self.buf
    }
}

impl Drop for Pooled {
    fn drop(&mut self) {
        let _ = self.back.send(std::mem::take(&mut self.buf));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_frame_buffer_is_reused() {
        let mut pool = FramePool::new();
        let mut buf = pool.take(1024);
        buf.extend_from_slice(&[7; 1024]);
        let ptr = buf.as_ptr();
        let shared = pool.share(buf);
        assert_eq!(shared.len(), 1024);
        assert_eq!(shared.as_ptr(), ptr, "shared without a copy");
        let clone = shared.clone();
        drop(shared);
        // Still read by someone: not back yet, so a take allocates.
        let other = pool.take(1024);
        assert_ne!(other.as_ptr(), ptr);
        drop(clone);
        let again = pool.take(1024);
        assert_eq!(again.as_ptr(), ptr, "the same allocation came back");
        assert!(again.is_empty());
        assert_eq!(pool.allocated, 2);
    }

    #[test]
    fn a_reusable_buffer_keeps_its_contents() {
        let mut pool = FramePool::new();
        let (mut b, fresh) = pool.take_reusable(4);
        assert!(fresh);
        b.copy_from_slice(&[1, 2, 3, 4]);
        drop(pool.share(b));
        assert_eq!(pool.take_reusable(4), (vec![1, 2, 3, 4], false));
        // Another size: a returned buffer is not reused, a fresh one is made.
        let (b, _) = pool.take_reusable(4);
        drop(pool.share(b));
        assert_eq!(pool.take_reusable(8), (vec![0; 8], true));
        assert_eq!(pool.allocated, 3);
    }

    #[test]
    fn a_buffer_outliving_its_pool_is_just_freed() {
        let mut pool = FramePool::new();
        let b = pool.take(8);
        let shared = pool.share(b);
        drop(pool);
        drop(shared);
    }

    #[test]
    fn buffers_come_back_from_other_threads() {
        let mut pool = FramePool::new();
        let b = pool.take(64);
        let ptr = b.as_ptr();
        let shared = pool.share(b);
        std::thread::spawn(move || drop(shared)).join().unwrap();
        let back = pool.take(64);
        assert_eq!(back.as_ptr(), ptr);
    }
}
