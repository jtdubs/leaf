//! `wl_compositor`, `wl_shm`, `wl_buffer`, and `wp_fractional_scale_v1` handlers.

use smithay::backend::renderer::utils;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    self, BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
    SurfaceAttributes,
};
use smithay::wayland::fractional_scale::{self, FractionalScaleHandler};
use smithay::wayland::shm::{ShmHandler, ShmState};

use crate::handlers::xdg_shell;
use crate::state::{ClientState, LeafState};

impl CompositorHandler for LeafState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("ClientState missing from Wayland client")
            .compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        // Detect whether a new non-null buffer is being committed on this commit
        // before `on_commit_buffer_handler` consumes `SurfaceAttributes::buffer`.
        let committed_new_buffer = compositor::with_states(surface, |states| {
            let mut attrs = states.cached_state.get::<SurfaceAttributes>();
            matches!(attrs.current().buffer, Some(BufferAssignment::NewBuffer(_)))
        });

        utils::on_commit_buffer_handler::<Self>(surface);
        self.popups.commit(surface);

        xdg_shell::handle_surface_commit(self, surface, committed_new_buffer);
    }
}

impl BufferHandler for LeafState {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for LeafState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl FractionalScaleHandler for LeafState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        // Immediately notify the client of the preferred fractional scale for its host
        // monitor (or the focused monitor if not yet mapped).
        let monitor_id = self
            .surface_to_window
            .get(&surface.id())
            .and_then(|&wid| self.core.windows.get(wid))
            .and_then(|w| self.core.monitor_for_workspace(w.workspace))
            .or(self.core.focused_monitor);

        if let Some(mid) = monitor_id
            && let Some(output) = self.outputs.get(&mid)
        {
            let scale = output.current_scale().fractional_scale();
            compositor::with_states(&surface, |states| {
                fractional_scale::with_fractional_scale(states, |fs| {
                    fs.set_preferred_scale(scale);
                });
            });
        }
    }
}
