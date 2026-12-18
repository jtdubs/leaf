//! `zwp_linux_dmabuf_v1` handler.

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::dmabuf::{
    DmabufFeedback, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier,
};

use crate::state::LeafState;

impl DmabufHandler for LeafState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn new_surface_feedback(
        &mut self,
        _surface: &WlSurface,
        _global: &DmabufGlobal,
    ) -> Option<DmabufFeedback> {
        self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
        None
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        if self.defer_dmabuf_import {
            self.pending_dmabuf_imports.push((dmabuf, notifier));
        } else {
            // Headless mode without a GL renderer: accept metadata import directly.
            let _ = notifier.successful::<Self>();
        }
    }
}
