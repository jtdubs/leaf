//! `wp_linux_drm_syncobj_manager_v1` explicit synchronization handler.

use smithay::wayland::drm_syncobj::{DrmSyncobjHandler, DrmSyncobjState};

use crate::state::LeafState;

impl DrmSyncobjHandler for LeafState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.drm_syncobj_state.as_mut()
    }
}
