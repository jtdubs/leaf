//! `zwp_linux_dmabuf_v1` handler.

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};

use crate::state::LeafState;

impl DmabufHandler for LeafState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        _dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        // Phase 1 Batch 1 (headless): accept metadata import without a GL renderer;
        // Batch 2 wires EGL dmabuf import via GlesRenderer.
        let _ = notifier.successful::<Self>();
    }
}
