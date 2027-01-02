//! `wl_seat`, `wl_data_device`, and drag-and-drop handlers.

use std::any::Any;
use std::borrow::Cow;
use std::os::unix::io::OwnedFd;
use std::sync::Arc;

use leaf_core::{CoreAction, CoreEvent, MonitorTarget};
use smithay::backend::input::{InputTime, KeyState, TabletToolDescriptor};
use smithay::input::dnd::{
    DnDGrab, DndFocus, DndGrabHandler, DndTarget, GrabType, OfferData, Source,
};
use smithay::input::keyboard::{KeyboardTarget, KeysymHandle, LedState, ModifiersState};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorImageStatus, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
    GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
    GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent, PointerTarget, RelativeMotionEvent,
};
use smithay::input::tablet::TabletSeatHandler;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{IsAlive, Logical, Point, Serial};
use smithay::wayland::compositor::{self, SurfaceAttributes};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::{
    self, DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler, WlOfferData,
};
use smithay::wayland::selection::{
    SelectionHandler, SelectionSource, SelectionTarget, primary_selection,
};
use smithay::wayland::text_input::TextInputSeat;
use smithay::xwayland::xwm::XwmOfferData;
use tracing::{debug, warn};

use crate::handlers::{pointer_constraints, toplevel_drag};
use crate::input::pointer;
use crate::state::{DndIcon, KeyboardFocusTarget, LeafState, PointerFocusTarget, root_surface_of};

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
            Self::Wayland(surface) => {
                KeyboardTarget::enter(surface, seat, data, keys, serial);
                if data.is_session_locked() {
                    seat.text_input().leave();
                    seat.text_input().set_focus(None);
                }
            }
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

    fn key_repeat(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        key: KeysymHandle<'_>,
        serial: Serial,
        time: InputTime,
    ) {
        match self {
            Self::Wayland(surface) => {
                KeyboardTarget::key_repeat(surface, seat, data, key, serial, time);
            }
            Self::X11(x11) => {
                KeyboardTarget::key_repeat(x11.as_ref(), seat, data, key, serial, time);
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

impl IsAlive for PointerFocusTarget {
    fn alive(&self) -> bool {
        match self {
            Self::Wayland(surface) => surface.alive(),
            Self::X11(x11) => x11.alive(),
        }
    }
}

impl WaylandFocus for PointerFocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            Self::Wayland(surface) => Some(Cow::Borrowed(surface)),
            Self::X11(x11) => x11.wl_surface().map(Cow::Owned),
        }
    }

    fn same_client_as(&self, object_id: &ObjectId) -> bool {
        match self {
            Self::Wayland(surface) => surface.same_client_as(object_id),
            Self::X11(x11) => x11.same_client_as(object_id),
        }
    }
}

impl PointerTarget<LeafState> for PointerFocusTarget {
    fn enter(&self, seat: &Seat<LeafState>, data: &mut LeafState, event: &MotionEvent) {
        match self {
            Self::Wayland(surface) => PointerTarget::enter(surface, seat, data, event),
            Self::X11(x11) => PointerTarget::enter(x11.as_ref(), seat, data, event),
        }
    }

    fn motion(&self, seat: &Seat<LeafState>, data: &mut LeafState, event: &MotionEvent) {
        match self {
            Self::Wayland(surface) => PointerTarget::motion(surface, seat, data, event),
            Self::X11(x11) => PointerTarget::motion(x11.as_ref(), seat, data, event),
        }
    }

    fn relative_motion(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        event: &RelativeMotionEvent,
    ) {
        match self {
            Self::Wayland(surface) => PointerTarget::relative_motion(surface, seat, data, event),
            Self::X11(x11) => PointerTarget::relative_motion(x11.as_ref(), seat, data, event),
        }
    }

    fn button(&self, seat: &Seat<LeafState>, data: &mut LeafState, event: &ButtonEvent) {
        match self {
            Self::Wayland(surface) => PointerTarget::button(surface, seat, data, event),
            Self::X11(x11) => PointerTarget::button(x11.as_ref(), seat, data, event),
        }
    }

    fn axis(&self, seat: &Seat<LeafState>, data: &mut LeafState, frame: AxisFrame) {
        match self {
            Self::Wayland(surface) => PointerTarget::axis(surface, seat, data, frame),
            Self::X11(x11) => PointerTarget::axis(x11.as_ref(), seat, data, frame),
        }
    }

    fn frame(&self, seat: &Seat<LeafState>, data: &mut LeafState) {
        match self {
            Self::Wayland(surface) => PointerTarget::frame(surface, seat, data),
            Self::X11(x11) => PointerTarget::frame(x11.as_ref(), seat, data),
        }
    }

    fn gesture_swipe_begin(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        event: &GestureSwipeBeginEvent,
    ) {
        match self {
            Self::Wayland(surface) => {
                PointerTarget::gesture_swipe_begin(surface, seat, data, event);
            }
            Self::X11(x11) => PointerTarget::gesture_swipe_begin(x11.as_ref(), seat, data, event),
        }
    }

    fn gesture_swipe_update(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        event: &GestureSwipeUpdateEvent,
    ) {
        match self {
            Self::Wayland(surface) => {
                PointerTarget::gesture_swipe_update(surface, seat, data, event);
            }
            Self::X11(x11) => PointerTarget::gesture_swipe_update(x11.as_ref(), seat, data, event),
        }
    }

    fn gesture_swipe_end(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        event: &GestureSwipeEndEvent,
    ) {
        match self {
            Self::Wayland(surface) => PointerTarget::gesture_swipe_end(surface, seat, data, event),
            Self::X11(x11) => PointerTarget::gesture_swipe_end(x11.as_ref(), seat, data, event),
        }
    }

    fn gesture_pinch_begin(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        event: &GesturePinchBeginEvent,
    ) {
        match self {
            Self::Wayland(surface) => {
                PointerTarget::gesture_pinch_begin(surface, seat, data, event);
            }
            Self::X11(x11) => PointerTarget::gesture_pinch_begin(x11.as_ref(), seat, data, event),
        }
    }

    fn gesture_pinch_update(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        event: &GesturePinchUpdateEvent,
    ) {
        match self {
            Self::Wayland(surface) => {
                PointerTarget::gesture_pinch_update(surface, seat, data, event);
            }
            Self::X11(x11) => PointerTarget::gesture_pinch_update(x11.as_ref(), seat, data, event),
        }
    }

    fn gesture_pinch_end(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        event: &GesturePinchEndEvent,
    ) {
        match self {
            Self::Wayland(surface) => PointerTarget::gesture_pinch_end(surface, seat, data, event),
            Self::X11(x11) => PointerTarget::gesture_pinch_end(x11.as_ref(), seat, data, event),
        }
    }

    fn gesture_hold_begin(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        event: &GestureHoldBeginEvent,
    ) {
        match self {
            Self::Wayland(surface) => {
                PointerTarget::gesture_hold_begin(surface, seat, data, event);
            }
            Self::X11(x11) => PointerTarget::gesture_hold_begin(x11.as_ref(), seat, data, event),
        }
    }

    fn gesture_hold_end(
        &self,
        seat: &Seat<LeafState>,
        data: &mut LeafState,
        event: &GestureHoldEndEvent,
    ) {
        match self {
            Self::Wayland(surface) => PointerTarget::gesture_hold_end(surface, seat, data, event),
            Self::X11(x11) => PointerTarget::gesture_hold_end(x11.as_ref(), seat, data, event),
        }
    }

    fn leave(&self, seat: &Seat<LeafState>, data: &mut LeafState, serial: Serial, time: InputTime) {
        match self {
            Self::Wayland(surface) => PointerTarget::leave(surface, seat, data, serial, time),
            Self::X11(x11) => PointerTarget::leave(x11.as_ref(), seat, data, serial, time),
        }
    }
}

/// Unified DnD offer data wrapping native Wayland (`WlOfferData`) and XWayland (`XwmOfferData`).
#[derive(Debug)]
pub enum PointerDndOfferData<S: Source> {
    Wayland(WlOfferData<S>),
    X11(XwmOfferData<S>),
}

impl<S: Source> OfferData for PointerDndOfferData<S> {
    fn disable(&self) {
        match self {
            Self::Wayland(data) => data.disable(),
            Self::X11(data) => data.disable(),
        }
    }

    fn drop(&self) {
        match self {
            Self::Wayland(data) => data.drop(),
            Self::X11(data) => data.drop(),
        }
    }

    fn validated(&self) -> bool {
        match self {
            Self::Wayland(data) => data.validated(),
            Self::X11(data) => data.validated(),
        }
    }
}

impl DndFocus<LeafState> for PointerFocusTarget {
    type OfferData<S: Source> = PointerDndOfferData<S>;

    fn enter<S: Source>(
        &self,
        data: &mut LeafState,
        dh: &DisplayHandle,
        source: Arc<S>,
        seat: &Seat<LeafState>,
        location: Point<f64, Logical>,
        serial: &Serial,
    ) -> Option<Self::OfferData<S>> {
        match self {
            Self::Wayland(surface) => {
                DndFocus::enter(surface, data, dh, source, seat, location, serial)
                    .map(PointerDndOfferData::Wayland)
            }
            Self::X11(x11) => {
                DndFocus::enter(x11.as_ref(), data, dh, source, seat, location, serial)
                    .map(PointerDndOfferData::X11)
            }
        }
    }

    fn motion<S: Source>(
        &self,
        data: &mut LeafState,
        offer: Option<&mut Self::OfferData<S>>,
        seat: &Seat<LeafState>,
        location: Point<f64, Logical>,
        time: InputTime,
    ) {
        match self {
            Self::Wayland(surface) => {
                let offer = match offer {
                    Some(PointerDndOfferData::Wayland(offer)) => Some(offer),
                    None => None,
                    Some(PointerDndOfferData::X11(_)) => return,
                };
                DndFocus::motion(surface, data, offer, seat, location, time);
            }
            Self::X11(x11) => {
                let offer = match offer {
                    Some(PointerDndOfferData::X11(offer)) => Some(offer),
                    None => None,
                    Some(PointerDndOfferData::Wayland(_)) => return,
                };
                DndFocus::motion(x11.as_ref(), data, offer, seat, location, time);
            }
        }
    }

    fn leave<S: Source>(
        &self,
        data: &mut LeafState,
        offer: Option<&mut Self::OfferData<S>>,
        seat: &Seat<LeafState>,
    ) {
        match self {
            Self::Wayland(surface) => {
                let offer = match offer {
                    Some(PointerDndOfferData::Wayland(offer)) => Some(offer),
                    None => None,
                    Some(PointerDndOfferData::X11(_)) => return,
                };
                DndFocus::leave(surface, data, offer, seat);
            }
            Self::X11(x11) => {
                let offer = match offer {
                    Some(PointerDndOfferData::X11(offer)) => Some(offer),
                    None => None,
                    Some(PointerDndOfferData::Wayland(_)) => return,
                };
                DndFocus::leave(x11.as_ref(), data, offer, seat);
            }
        }
    }

    fn drop<S: Source>(
        &self,
        data: &mut LeafState,
        offer: Option<&mut Self::OfferData<S>>,
        seat: &Seat<LeafState>,
    ) {
        match self {
            Self::Wayland(surface) => {
                let offer = match offer {
                    Some(PointerDndOfferData::Wayland(offer)) => Some(offer),
                    None => None,
                    Some(PointerDndOfferData::X11(_)) => return,
                };
                DndFocus::drop(surface, data, offer, seat);
            }
            Self::X11(x11) => {
                let offer = match offer {
                    Some(PointerDndOfferData::X11(offer)) => Some(offer),
                    None => None,
                    Some(PointerDndOfferData::Wayland(_)) => return,
                };
                DndFocus::drop(x11.as_ref(), data, offer, seat);
            }
        }
    }
}

impl SeatHandler for LeafState {
    type KeyboardFocus = KeyboardFocusTarget;
    type PointerFocus = PointerFocusTarget;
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

    fn led_state_changed(&mut self, _seat: &Seat<Self>, led_state: LedState) {
        self.current_led_state = led_state;
        self.pending_led_sync = true;
    }
}

impl TabletSeatHandler for LeafState {
    type ToolFocus = WlSurface;

    fn tablet_tool_image(&mut self, _tool: &TabletToolDescriptor, image: CursorImageStatus) {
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

impl WaylandDndGrabHandler for LeafState {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: GrabType,
    ) {
        let wl_data_source = (&source as &dyn Any)
            .downcast_ref::<WlDataSource>()
            .cloned();
        if let Some(ref wl_source) = wl_data_source {
            toplevel_drag::record_used_source(self, wl_source);
        }

        if self.is_session_locked() {
            debug!("rejecting wl_data_device.start_drag while session is locked");
            source.cancel();
            return;
        }
        if self.pointer.grab.is_some() {
            debug!("rejecting wl_data_device.start_drag while compositor pointer grab is active");
            source.cancel();
            return;
        }

        let attach_dnd_icon = |state: &mut Self, icon: Option<WlSurface>| {
            state.dnd_icon = icon.map(|surface| {
                let mut offset = Point::from((0, 0));
                compositor::with_states(&surface, |states| {
                    if let Some(delta) = states
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .buffer_delta
                        .take()
                    {
                        offset += delta;
                    }
                });
                let mid = pointer::monitor_at(state, state.pointer.location)
                    .or(state.pointer.last_cursor_monitor);
                state.sync_surface_output(&surface, mid);
                DndIcon { surface, offset }
            });
            state.request_cursor_redraw();
        };

        match type_ {
            GrabType::Pointer => {
                let Some(pointer) = seat.get_pointer() else {
                    source.cancel();
                    return;
                };
                let Some(start_data) = pointer.grab_start_data() else {
                    source.cancel();
                    return;
                };

                self.dismiss_popup_grabs();
                pointer_constraints::deactivate_active_constraint(self, false);
                pointer.set_grab(
                    self,
                    DnDGrab::new_pointer(&self.display_handle, start_data, source, seat),
                    serial,
                    Focus::Keep,
                );
                self.dnd_grab_active = true;
                attach_dnd_icon(self, icon);
                if let Some(ref wl_source) = wl_data_source {
                    toplevel_drag::on_dnd_started(self, wl_source);
                }
            }
            GrabType::Touch => {
                let Some(touch) = seat.get_touch() else {
                    source.cancel();
                    return;
                };
                let Some(start_data) = touch.grab_start_data() else {
                    source.cancel();
                    return;
                };

                self.dismiss_popup_grabs();
                pointer_constraints::deactivate_active_constraint(self, false);
                touch.set_grab(
                    self,
                    DnDGrab::new_touch(&self.display_handle, start_data, source, seat),
                    serial,
                );
                self.dnd_grab_active = true;
                attach_dnd_icon(self, icon);
            }
        }
    }
}

impl DndGrabHandler for LeafState {
    fn dropped(
        &mut self,
        target: Option<DndTarget<'_, Self>>,
        validated: bool,
        _seat: Seat<Self>,
        location: Point<f64, Logical>,
    ) {
        self.dnd_grab_active = false;
        toplevel_drag::on_drag_ended(self);
        if self.dnd_icon.take().is_some() {
            self.request_cursor_redraw();
        }

        if self.is_session_locked() {
            return;
        }

        if validated
            && let Some(surface) = target.and_then(|t| match t {
                DndTarget::Pointer(focus) => focus.wl_surface(),
                DndTarget::Touch(surface) => Some(surface.clone()),
            })
        {
            let root = root_surface_of(&surface);
            if let Some(&window_id) = self.surface_to_window.get(&root.id()) {
                self.apply_core_event(CoreEvent::PointerFocusWindow { window_id });
                return;
            }
        }

        if let Some(monitor_id) = pointer::monitor_at(self, location)
            && self.core.focused_monitor != Some(monitor_id)
            && let Some(mon_name) = self
                .core
                .monitors
                .get(monitor_id)
                .map(|m| m.output_name.clone())
        {
            let _ = self.apply_core_action(CoreAction::FocusMonitor {
                target: MonitorTarget::Name(mon_name),
            });
        }
    }

    fn cancelled(&mut self, _seat: Seat<Self>, _location: Point<f64, Logical>) {
        self.dnd_grab_active = false;
        toplevel_drag::on_drag_ended(self);
        if self.dnd_icon.take().is_some() {
            self.request_cursor_redraw();
        }
    }
}
