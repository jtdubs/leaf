//! `wl_seat`, `wl_data_device`, and drag-and-drop handlers.

use std::borrow::Cow;
use std::os::unix::io::OwnedFd;

use smithay::backend::input::{InputTime, KeyState};
use smithay::input::dnd::DndGrabHandler;
use smithay::input::keyboard::{KeyboardTarget, KeysymHandle, ModifiersState};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::tablet::TabletSeatHandler;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Serial};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::{
    self, DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler,
};
use smithay::wayland::selection::{
    SelectionHandler, SelectionSource, SelectionTarget, primary_selection,
};
use tracing::warn;

use crate::input::pointer;
use crate::state::{KeyboardFocusTarget, LeafState};

impl IsAlive for KeyboardFocusTarget {
    fn alive(&self) -> bool {
        match self {
            Self::Wayland(surface) => surface.alive(),
            Self::X11(x11) => x11.alive(),
        }
    }
}

impl WaylandFocus for KeyboardFocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            Self::Wayland(surface) => Some(Cow::Borrowed(surface)),
            Self::X11(x11) => x11.wl_surface().map(Cow::Owned),
        }
    }
}

impl KeyboardTarget<LeafState> for KeyboardFocusTarget {
    fn enter(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
        match self {
            Self::Wayland(surface) => KeyboardTarget::enter(surface, seat, data, keys, serial),
            Self::X11(x11) => KeyboardTarget::enter(x11.as_ref(), seat, data, keys, serial),
        }
    }

    fn leave(&self, seat: &Seat<LeafState>, data: &mut LeafState, serial: Serial) {
        match self {
            Self::Wayland(surface) => KeyboardTarget::leave(surface, seat, data, serial),
            Self::X11(x11) => KeyboardTarget::leave(x11.as_ref(), seat, data, serial),
        }
    }

    fn key(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: InputTime,
    ) {
        match self {
            Self::Wayland(surface) => {
                KeyboardTarget::key(surface, seat, data, key, state, serial, time);
            }
            Self::X11(x11) => {
                KeyboardTarget::key(x11.as_ref(), seat, data, key, state, serial, time);
            }
        }
    }

    fn modifiers(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        match self {
            Self::Wayland(surface) => {
                KeyboardTarget::modifiers(surface, seat, data, modifiers, serial);
            }
            Self::X11(x11) => {
                KeyboardTarget::modifiers(x11.as_ref(), seat, data, modifiers, serial);
            }
        }
    }
}

impl SeatHandler for LeafState {
    type KeyboardFocus = KeyboardFocusTarget;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&KeyboardFocusTarget>) {
        let client = focused
            .and_then(KeyboardFocusTarget::wl_surface)
            .and_then(|s| self.display_handle.get_client(s.id()).ok());
        data_device::set_data_device_focus(&self.display_handle, seat, client.clone());
        primary_selection::set_primary_focus(&self.display_handle, seat, client);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        if let CursorImageStatus::Surface(ref surface) = image {
            let mid = pointer::monitor_at(self, self.pointer.location)
                .or(self.pointer.last_cursor_monitor);
            self.sync_surface_output(surface, mid);
        }
        self.client_cursor_status = image.clone();
        if !self.pointer.compositor_cursor_override {
            self.cursor_status = image;
            self.request_cursor_redraw();
        }
    }
}

impl TabletSeatHandler for LeafState {
    type ToolFocus = WlSurface;
}

impl SelectionHandler for LeafState {
    type SelectionUserData = ();

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        if let Some(xwm) = self.xwm.as_mut()
            && let Err(err) = xwm.new_selection(ty, source.map(|s| s.mime_types()))
        {
            warn!("failed to publish Wayland selection ({ty:?}) to XWayland: {err}");
        }
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        _user_data: &(),
    ) {
        if let Some(xwm) = self.xwm.as_mut()
            && let Err(err) = xwm.send_selection(ty, mime_type, fd)
        {
            warn!("failed to send X11 selection ({ty:?}) to Wayland client: {err}");
        }
    }
}

impl DataDeviceHandler for LeafState {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data_device_state
    }
}

impl WaylandDndGrabHandler for LeafState {}

impl DndGrabHandler for LeafState {}
