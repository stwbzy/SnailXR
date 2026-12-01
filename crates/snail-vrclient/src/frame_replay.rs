//! What the server has to know before it can use our Canal B frames.
//!
//! Image registrations, raw uploads and overlay layers are sent once, but the
//! server keeps them per process: after a restart it has none of them, while
//! the game keeps submitting the same export slots. The frame queue records
//! them here so the worker can send them again on every new connection.

use std::os::fd::OwnedFd;

use snail_local_ipc::{
    OverlayLayerMsg, RegisterImageMsg, UploadRawImageMsg, MAX_COMPOSITOR_OVERLAY_SLOTS,
    MAX_REGISTERED_IMAGES,
};

use crate::worker::FrameWorkItem;

enum Image {
    DmaBuf(RegisterImageMsg, OwnedFd),
    Raw(UploadRawImageMsg, OwnedFd),
}

impl Image {
    fn id(&self) -> u64 {
        match self {
            Self::DmaBuf(msg, _) => msg.image_id,
            Self::Raw(msg, _) => msg.image_id,
        }
    }

    /// A copy to send; `None` if the fd cannot be duplicated.
    fn to_item(&self) -> Option<FrameWorkItem> {
        Some(match self {
            Self::DmaBuf(msg, fd) => FrameWorkItem::RegisterImage {
                msg: *msg,
                dmabuf_fd: fd.try_clone().ok()?,
            },
            Self::Raw(msg, fd) => FrameWorkItem::UploadRawImage {
                msg: *msg,
                rgba_fd: fd.try_clone().ok()?,
            },
        })
    }
}

#[derive(Default)]
pub(crate) struct FrameReplay {
    /// Least recently used first, and bounded like the server's image table,
    /// so an image nobody unregisters cannot pile up fds here.
    images: Vec<Image>,
    overlays: [Option<OverlayLayerMsg>; MAX_COMPOSITOR_OVERLAY_SLOTS],
}

impl FrameReplay {
    /// Records the effect `item` has on the server, whether or not it ends up
    /// being sent on the current connection.
    pub(crate) fn observe(&mut self, item: &FrameWorkItem) {
        match item {
            FrameWorkItem::RegisterImage { msg, dmabuf_fd } => match dmabuf_fd.try_clone() {
                Ok(fd) => self.insert(Image::DmaBuf(*msg, fd)),
                Err(_) => self.remove(msg.image_id),
            },
            FrameWorkItem::UploadRawImage { msg, rgba_fd } => match rgba_fd.try_clone() {
                Ok(fd) => self.insert(Image::Raw(*msg, fd)),
                Err(_) => self.remove(msg.image_id),
            },
            FrameWorkItem::UnregisterImage(msg) => self.remove(msg.image_id),
            FrameWorkItem::SubmitEye { msg, .. } => self.touch(msg.image_id),
            FrameWorkItem::OverlayLayer(msg) => {
                self.touch(msg.image_id);
                if let Some(slot) = self.overlays.get_mut(usize::from(msg.slot)) {
                    *slot = msg.visible.then_some(*msg);
                }
            }
            // The worker resends the current visuals from their own tracker.
            FrameWorkItem::CompositorVisuals(_) => {}
        }
    }

    pub(crate) fn contains(&self, image_id: u64) -> bool {
        self.images.iter().any(|image| image.id() == image_id)
    }

    /// Images first, then the overlay layers that sample them.
    pub(crate) fn items(&self) -> impl Iterator<Item = FrameWorkItem> + '_ {
        self.images.iter().filter_map(Image::to_item).chain(
            self.overlays
                .iter()
                .flatten()
                .copied()
                .map(FrameWorkItem::OverlayLayer),
        )
    }

    pub(crate) fn clear(&mut self) {
        self.images.clear();
        self.overlays = Default::default();
    }

    fn insert(&mut self, image: Image) {
        self.remove(image.id());
        if self.images.len() >= MAX_REGISTERED_IMAGES {
            self.images.remove(0);
        }
        self.images.push(image);
    }

    fn remove(&mut self, image_id: u64) {
        self.images.retain(|image| image.id() != image_id);
    }

    fn touch(&mut self, image_id: u64) {
        if let Some(index) = self.images.iter().position(|image| image.id() == image_id) {
            let image = self.images.remove(index);
            self.images.push(image);
        }
    }
}
