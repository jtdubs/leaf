//! `wp_tearing_control_v1` Wayland protocol handlers and per-surface presentation hint tracking.

use std::cell::{Cell, RefCell};

use smithay::reexports::wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_manager_v1::{
    self, WpTearingControlManagerV1,
};
use smithay::reexports::wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_v1::{
    self, PresentationHint, WpTearingControlV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
};
use smithay::wayland::compositor::{self, Cacheable, TraversalAction};

use crate::state::LeafState;

const TEARING_CONTROL_MANAGER_VERSION: u32 = 1;

/// Registered `wp_tearing_control_manager_v1` Wayland global.
#[derive(Debug)]
pub struct TearingControlManagerState {
    global: GlobalId,
}

impl TearingControlManagerState {
    /// Register the `wp_tearing_control_manager_v1` global on `display`.
    ///
    /// Available to all clients (including `wp_security_context_v1` sandboxed games).
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<LeafState, WpTearingControlManagerV1, _>(
            TEARING_CONTROL_MANAGER_VERSION,
            (),
        );
        Self { global }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }
}

/// Normalized double-buffered presentation hint for a `wl_surface`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TearingHint {
    /// Tearing-free presentation synchronized to vblank (default per spec).
    #[default]
    Vsync,
    /// Asynchronous presentation accepting tearing for minimal latency.
    Async,
}

/// Double-buffered `wp_tearing_control_v1` surface state committed on `wl_surface.commit`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TearingControlCachedState {
    pub hint: TearingHint,
}

impl Cacheable for TearingControlCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// Internal per-surface marker tracking the currently bound `wp_tearing_control_v1` object
/// to enforce `wp_tearing_control_manager_v1::Error::TearingControlExists`.
struct TearingControlMarker(Option<WpTearingControlV1>);

/// User data attached to each `wp_tearing_control_v1` resource.
#[derive(Debug)]
pub struct TearingControlData(Weak<WlSurface>);

/// Return the currently committed [`TearingHint`] for `surface`.
#[must_use]
pub fn surface_presentation_hint(surface: &WlSurface) -> TearingHint {
    compositor::with_states(surface, |states| {
        states
            .cached_state
            .get::<TearingControlCachedState>()
            .current()
            .hint
    })
}

/// Returns `true` if `surface`'s committed presentation hint is [`TearingHint::Async`].
#[must_use]
pub fn surface_requests_async_flip(surface: &WlSurface) -> bool {
    surface_presentation_hint(surface) == TearingHint::Async
}

/// Returns `true` if `root` or any descendant subsurface in its tree has committed
/// [`TearingHint::Async`].
#[must_use]
pub fn surface_tree_requests_async_flip(root: &WlSurface) -> bool {
    let wants_async = Cell::new(false);
    compositor::with_surface_tree_downward(
        root,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, states, _| {
            if states
                .cached_state
                .get::<TearingControlCachedState>()
                .current()
                .hint
                == TearingHint::Async
            {
                wants_async.set(true);
            }
        },
        |_, _, _| !wants_async.get(),
    );
    wants_async.get()
}

fn clear_surface_tearing_control(surface: &WlSurface, resource_id: &ObjectId) {
    compositor::with_states(surface, |states| {
        let mut was_active = false;
        if let Some(marker) = states.data_map.get::<RefCell<TearingControlMarker>>() {
            let mut guard = marker.borrow_mut();
            if guard.0.as_ref().is_some_and(|r| r.id() == *resource_id) {
                guard.0 = None;
                was_active = true;
            }
        }
        if was_active {
            // Spec: destroying the tearing control object reverts the presentation hint to
            // `vsync`, applied on the next `wl_surface.commit`.
            states
                .cached_state
                .get::<TearingControlCachedState>()
                .pending()
                .hint = TearingHint::Vsync;
        }
    });
}

impl GlobalDispatch<WpTearingControlManagerV1, ()> for LeafState {
    fn bind(
        _state: &mut Self,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpTearingControlManagerV1, ()> for LeafState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } => {
                let already_exists = compositor::with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<RefCell<TearingControlMarker>>()
                        .is_some_and(|m| m.borrow().0.as_ref().is_some_and(Resource::is_alive))
                });

                if already_exists {
                    resource.post_error(
                        wp_tearing_control_manager_v1::Error::TearingControlExists,
                        "the surface already has a wp_tearing_control_v1 object associated",
                    );
                    return;
                }

                let control = data_init.init(id, TearingControlData(surface.downgrade()));
                compositor::with_states(&surface, |states| {
                    states
                        .data_map
                        .get_or_insert(|| RefCell::new(TearingControlMarker(None)))
                        .borrow_mut()
                        .0 = Some(control);
                });
            }
            wp_tearing_control_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpTearingControlV1, TearingControlData> for LeafState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        data: &TearingControlData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_v1::Request::SetPresentationHint { hint } => {
                let Ok(surface) = data.0.upgrade() else {
                    // Spec: if the associated wl_surface is destroyed, this object becomes inert.
                    return;
                };
                let parsed = match hint {
                    WEnum::Value(PresentationHint::Async) => TearingHint::Async,
                    WEnum::Value(PresentationHint::Vsync) | WEnum::Value(_) | WEnum::Unknown(_) => {
                        TearingHint::Vsync
                    }
                };
                compositor::with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<TearingControlCachedState>()
                        .pending()
                        .hint = parsed;
                });
            }
            wp_tearing_control_v1::Request::Destroy => {
                if let Ok(surface) = data.0.upgrade() {
                    clear_surface_tearing_control(&surface, &resource.id());
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        resource: &WpTearingControlV1,
        data: &TearingControlData,
    ) {
        if let Ok(surface) = data.0.upgrade() {
            clear_surface_tearing_control(&surface, &resource.id());
        }
    }
}
