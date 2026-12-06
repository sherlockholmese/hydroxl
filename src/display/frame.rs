//! Shared frame data published by display transports and consumed by the viewer.
use super::{damage::Damage, vnc::ResizeScreen};
use std::sync::Arc;

pub(super) const MAX_DESKTOP_SIZE: usize = 8192;

/// The guest framebuffer, BGRA, plus what changed since the UI last looked.
#[derive(Default)]
pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub(super) damage: Vec<Damage>,
    /// Incremented on every applied update; the UI uploads when it differs.
    pub generation: u64,
    pub closed: Option<String>,
    pub display_error: Option<String>,
    /// Guest cursor shape, drawn by the client at the host pointer. `None` hides it.
    pub cursor: Option<Cursor>,
    /// Incremented when the cursor shape changes.
    pub cursor_generation: u64,
    /// Whether QEMU routes pointer events absolutely (a tablet is active in the guest).
    pub absolute: Option<bool>,
    /// How many monitors the session exposes; SPICE guests can have several heads.
    pub monitors: u32,
    /// The monitor being shown, an index below `monitors`.
    pub selected_monitor: u32,
    /// A single screen that can be addressed by a SetDesktopSize request.
    pub resize_screen: Option<ResizeScreen>,
    pub spice_resize: bool,
    pub dbus_resize: bool,
    pub spice_usb: bool,
    pub spice_clipboard: bool,
    pub dbus_clipboard: bool,
    /// QEMU's VNC clipboard extension is active (guest agent through qemu-vdagent).
    pub vnc_clipboard: bool,
    /// Latest text received from the guest.
    pub clipboard_text: Option<String>,
    /// Changes each time the guest claims or releases the clipboard.
    pub guest_clipboard: u64,
    pub guest_clipboard_has_text: bool,
    /// The agent reset its clipboard state and needs the current host offer again.
    pub clipboard_reset: u64,
    pub(crate) gpu_draw: Option<super::scanout::GpuDraw>,
    pub(crate) readback_ready: bool,
    pub(crate) spice_cursor: Option<SpiceCursor>,
    /// Wakes the UI when a draw or an independent cursor update is ready.
    pub(crate) draw_waker: Option<std::task::Waker>,
    pub(crate) preview_requested: bool,
    pub(crate) thumbnail: Option<image::RgbaImage>,
}

impl Framebuffer {
    pub(crate) fn shares_clipboard(&self) -> bool {
        self.spice_clipboard || self.vnc_clipboard || self.dbus_clipboard
    }

    pub(crate) fn guest_clipboard_changed(&mut self, has_text: bool) {
        self.guest_clipboard = self.guest_clipboard.wrapping_add(1);
        self.guest_clipboard_has_text = has_text;
        self.clipboard_text = None;
    }

    pub(crate) fn received_clipboard(&mut self, text: String) {
        self.guest_clipboard_changed(true);
        self.clipboard_text = Some(text);
    }

    /// Builds the overview preview when the viewer asked for one, on whichever thread
    /// publishes this frame. The pixel averaging never runs on the UI thread. A frame
    /// without pixels keeps the request pending for the next publication.
    pub(super) fn publish_preview(&mut self) {
        if !self.preview_requested {
            return;
        }
        if let Some(thumbnail) = super::thumbnail::sample(self.width, self.height, &self.pixels) {
            self.thumbnail = Some(thumbnail);
            self.preview_requested = false;
        }
    }
}

/// The cursor channel can hide a shape temporarily and make it visible again on move.
#[derive(Clone, Default)]
pub(crate) struct SpiceCursor {
    pub revision: u64,
    pub shape_generation: u64,
    pub shape: Option<Cursor>,
    pub hidden: bool,
    pub relative: bool,
    pub position: Option<(i32, i32)>,
}

/// A straight-alpha BGRA cursor bitmap and its hotspot.
#[derive(Clone)]
pub struct Cursor {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub pixels: Arc<[u8]>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_requests_wait_for_published_pixels() {
        let mut frame = Framebuffer {
            preview_requested: true,
            ..Default::default()
        };
        // Without pixels the request stays pending instead of sampling emptiness.
        frame.publish_preview();
        assert!(frame.preview_requested);
        assert!(frame.thumbnail.is_none());
        frame.width = 2;
        frame.height = 1;
        frame.pixels = vec![1, 2, 3, 4, 5, 6, 7, 8];
        frame.publish_preview();
        assert!(!frame.preview_requested);
        let thumbnail = frame.thumbnail.take().expect("sampled preview");
        assert_eq!(thumbnail.dimensions(), (2, 1));
        // A delivered preview is only rebuilt once the viewer asks again.
        frame.publish_preview();
        assert!(frame.thumbnail.is_none());
    }
}
