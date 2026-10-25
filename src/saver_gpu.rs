// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! GPU time of the running screensaver, for `--hud` (issue #43).
//!
//! Savers that hold vsync all read the same frame time. A `GL_TIME_ELAPSED`
//! query around the saver's paint callbacks (its passes and the HDR post
//! chain) says how much of the frame the GPU actually spent, so they can be
//! ranked. Two queries alternate and a result is read two frames after it was
//! made, so nothing waits on the GPU. Only added to the frame with `--hud`.

use std::sync::{Arc, Mutex};

use eframe::glow::{self, HasContext};

#[derive(Default)]
struct Timer {
    queries: [Option<glow::Query>; 2],
    pending: [bool; 2],
    next: usize,
    current: Option<usize>,
    failed: bool,
    done: Vec<f32>,
}

#[derive(Clone, Default)]
pub struct GpuTimer(Arc<Mutex<Timer>>);

impl GpuTimer {
    /// Start timing; call from a paint callback, before the saver's own.
    ///
    /// # Safety
    /// `gl` must be the current context, with no other `TIME_ELAPSED` query
    /// active (video uploads end theirs before painting starts).
    pub unsafe fn begin(&self, gl: &glow::Context) {
        let mut t = self.0.lock().unwrap();
        if t.failed {
            return;
        }
        let i = t.next % 2;
        unsafe {
            let q = match t.queries[i] {
                Some(q) => q,
                None => match gl.create_query() {
                    Ok(q) => {
                        t.queries[i] = Some(q);
                        q
                    }
                    Err(_) => {
                        t.failed = true;
                        return;
                    }
                },
            };
            if t.pending[i] {
                if crate::gpu_video::query_u64(gl, q, glow::QUERY_RESULT_AVAILABLE) == 0 {
                    return;
                }
                let ms = crate::gpu_video::query_u64(gl, q, glow::QUERY_RESULT) as f32 / 1e6;
                t.done.push(ms);
                t.pending[i] = false;
            }
            gl.begin_query(glow::TIME_ELAPSED, q);
        }
        t.current = Some(i);
    }

    /// Stop timing; call from a paint callback after the saver's last.
    ///
    /// # Safety
    /// `gl` must be the current context.
    pub unsafe fn end(&self, gl: &glow::Context) {
        let mut t = self.0.lock().unwrap();
        if let Some(i) = t.current.take() {
            unsafe { gl.end_query(glow::TIME_ELAPSED) };
            t.pending[i] = true;
            t.next += 1;
        }
    }

    /// The results that came back since the last call, in milliseconds.
    pub fn drain(&self) -> Vec<f32> {
        std::mem::take(&mut self.0.lock().unwrap().done)
    }
}
