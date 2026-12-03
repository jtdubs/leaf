//! `wl_seat`, `wl_data_device`, and drag-and-drop handlers.

use smithay::input::pointer::CursorImageStatus;
use smithay::input::tablet::TabletSeatHandler;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::pointer_constraints::PointerConstraintsHandler;
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{
    self, DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler,
};
use smithay::wayland::selection::primary_selection;

use crate::state::LeafState;

impl SeatHandler for LeafState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(|s| self.display_handle.get_client(s.id()).ok());
        data_device::set_data_device_focus(&self.display_handle, seat, client.clone());
        primary_selection::set_primary_focus(&self.display_handle, seat, client);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.client_cursor_status = image.clone();
        if !self.pointer.compositor_cursor_override {
            self.cursor_status = image;
            self.request_cursor_redraw();
        }
    }
}

impl PointerConstraintsHandler for LeafState {}

impl TabletSeatHandler for LeafState {
    type ToolFocus = WlSurface;
}

impl SelectionHandler for LeafState {
    type SelectionUserData = ();
}

impl DataDeviceHandler for LeafState {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data_device_state
    }
}

impl WaylandDndGrabHandler for LeafState {}
