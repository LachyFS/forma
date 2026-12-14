//! Meshmallow addition: copy the next window frame GPUI draws to the CPU.
//!
//! `capture_next_frame` registers a request; the next `WgpuRenderer::draw`
//! renders the same scene once more into an offscreen texture and sends its
//! pixels back. Reading the frame from the renderer, rather than the window
//! system, works where the platform cannot read a window (Wayland) or returns
//! a stale copy of it (Xwayland with some drivers). Only built for tests and
//! the `test-support` feature; nothing calls it otherwise.
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};

type Reply = Sender<anyhow::Result<image::RgbaImage>>;

static PENDING: Mutex<Option<Reply>> = Mutex::new(None);

/// The pixels of the next frame any window draws, in RGBA order. Replaces an
/// earlier request that no frame answered yet. Call `Window::refresh` after
/// this so a frame is drawn.
pub fn capture_next_frame() -> Receiver<anyhow::Result<image::RgbaImage>> {
    let (sender, receiver) = channel();
    *PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sender);
    receiver
}

pub(crate) fn take_request() -> Option<Reply> {
    PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}
