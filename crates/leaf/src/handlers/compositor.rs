//! `wl_compositor`, `wl_shm`, `wl_buffer`, and `wp_fractional_scale_v1` handlers.

use std::sync::atomic::{AtomicU64, Ordering};

use calloop::Interest;
use leaf_core::CoreAction;
use smithay::backend::renderer::utils;
use smithay::desktop;
use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::wayland::alpha_modifier::AlphaModifierSurfaceCachedState;
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::commit_timing::{CommitTimerBarrierStateUserData, CommitTimerStateUserData};
use smithay::wayland::compositor::{
    self, BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
    SurfaceAttributes,
};
use smithay::wayland::content_type::ContentTypeSurfaceCachedState;
use smithay::wayland::dmabuf;
use smithay::wayland::drm_syncobj::DrmSyncobjCachedState;
use smithay::wayland::fifo::FifoBarrierCachedState;
use smithay::wayland::fractional_scale::{self, FractionalScaleHandler};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::xwayland::XWaylandClientData;

use tracing::warn;

use crate::handlers::{input_method, layer_shell, session_lock, xdg_shell};
use crate::state::{ClientState, LayerSurfaceMeta, LeafState, root_surface_of};

/// Per-surface cached `wp_alpha_modifier_v1` multiplier (`u64::MAX` encodes `None`), used to
/// detect alpha-only commits that do not attach a new buffer.
struct LastAlphaMultiplier(AtomicU64);

impl Default for LastAlphaMultiplier {
    fn default() -> Self {
        Self(AtomicU64::new(u64::MAX))
    }
}

impl CompositorHandler for LeafState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(state) = client.get_data::<XWaylandClientData>() {
            return &state.compositor_state;
        }
        &client
            .get_data::<ClientState>()
            .expect("ClientState missing from Wayland client")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
        compositor::add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            let mut acquire_point = None;
            let mut has_commit_timer = false;
            let maybe_dmabuf = compositor::with_states(surface, |states| {
                if states
                    .data_map
                    .get::<CommitTimerStateUserData>()
                    .is_some_and(|timer| timer.borrow().timestamp.is_some())
                    || states
                        .data_map
                        .get::<CommitTimerBarrierStateUserData>()
                        .is_some_and(|barriers| {
                            barriers
                                .lock()
                                .ok()
                                .is_some_and(|guard| guard.next_deadline().is_some())
                        })
                {
                    has_commit_timer = true;
                }
                acquire_point.clone_from(
                    &states
                        .cached_state
                        .get::<DrmSyncobjCachedState>()
                        .pending()
                        .acquire_point,
                );
                states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .pending()
                    .buffer
                    .as_ref()
                    .and_then(|assignment| match assignment {
                        BufferAssignment::NewBuffer(buffer) => {
                            dmabuf::get_dmabuf(buffer).cloned().ok()
                        }
                        _ => None,
                    })
            });
            if has_commit_timer {
                state.has_pending_commit_timers.set(true);
            }

            if let Some(dmabuf) = maybe_dmabuf
                && let Some(client) = surface.client()
            {
                if let Some(acquire_point) = acquire_point
                    && let Ok((blocker, source)) = acquire_point.generate_blocker()
                {
                    let sync_client = client.clone();
                    let res = state.loop_handle.insert_source(source, move |_, _, data| {
                        let dh = data.display_handle.clone();
                        data.client_compositor_state(&sync_client)
                            .blocker_cleared(data, &dh);
                        Ok(())
                    });
                    if res.is_ok() {
                        compositor::add_blocker(surface, blocker);
                        return;
                    }
                }

                if let Ok((blocker, source)) = dmabuf.generate_blocker(Interest::READ) {
                    let res = state.loop_handle.insert_source(source, move |_, _, data| {
                        let dh = data.display_handle.clone();
                        data.client_compositor_state(&client)
                            .blocker_cleared(data, &dh);
                        Ok(())
                    });
                    if res.is_ok() {
                        compositor::add_blocker(surface, blocker);
                    }
                }
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        // Detect whether a new non-null buffer, a buffer removal, a `wl_surface.offset` delta,
        // or a `wl_surface.frame` callback is being committed before `on_commit_buffer_handler`
        // consumes `SurfaceAttributes`.
        let (buffer_commit, needs_redraw, has_content_type) =
            compositor::with_states(surface, |states| {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                let current = attrs.current();
                let commit = match current.buffer {
                    Some(BufferAssignment::NewBuffer(_)) => xdg_shell::BufferCommit::NewBuffer,
                    Some(BufferAssignment::Removed) => xdg_shell::BufferCommit::Removed,
                    None => xdg_shell::BufferCommit::None,
                };
                let alpha = states
                    .cached_state
                    .get::<AlphaModifierSurfaceCachedState>()
                    .current()
                    .multiplier();
                let encoded_alpha = alpha.map_or(u64::MAX, u64::from);
                states
                    .data_map
                    .insert_if_missing(LastAlphaMultiplier::default);
                let alpha_changed =
                    states
                        .data_map
                        .get::<LastAlphaMultiplier>()
                        .is_some_and(|last| {
                            last.0.swap(encoded_alpha, Ordering::AcqRel) != encoded_alpha
                        });
                let has_fifo_barrier = states
                    .cached_state
                    .get::<FifoBarrierCachedState>()
                    .current()
                    .barrier
                    .as_ref()
                    .is_some_and(|b| !b.is_signaled());
                let content_type_non_default = *states
                    .cached_state
                    .get::<ContentTypeSurfaceCachedState>()
                    .current()
                    .content_type()
                    != wp_content_type_v1::Type::None;
                let redraw = current.buffer.is_some()
                    || current.buffer_delta.is_some()
                    || !current.frame_callbacks.is_empty()
                    || alpha_changed
                    || has_fifo_barrier;
                (commit, redraw, content_type_non_default)
            });
        if has_content_type {
            self.has_content_type_surfaces = true;
        }

        utils::on_commit_buffer_handler::<Self>(surface);
        if self.has_active_popups() {
            self.popups.commit(surface);
        }

        if self.is_session_locked() && session_lock::handle_surface_commit(self, surface).is_some()
        {
            return;
        }

        let surface_id = surface.id();
        if let Some(meta) = self.layer_surface_to_monitor.get(&surface_id).copied() {
            layer_shell::handle_surface_commit(
                self,
                surface,
                meta.monitor_id,
                buffer_commit,
                false,
            );
            return;
        }
        if buffer_commit != xdg_shell::BufferCommit::Removed
            && let Some((monitor_id, desktop_layer)) =
                self.unmapped_layer_surfaces.remove(&surface_id)
        {
            if let Some(output) = self.outputs.get(&monitor_id) {
                let mut map = desktop::layer_map_for_output(output);
                if let Err(err) = map.map_layer(&desktop_layer) {
                    warn!("failed to re-map layer surface: {err}");
                    return;
                }
            } else {
                return;
            }
            let cached = desktop_layer.cached_state();
            self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
            self.layer_surface_to_monitor.insert(
                surface_id,
                LayerSurfaceMeta {
                    monitor_id,
                    keyboard_interactivity: cached.keyboard_interactivity,
                    layer: cached.layer,
                    has_committed_buffer: false,
                },
            );
            layer_shell::handle_surface_commit(self, surface, monitor_id, buffer_commit, true);
            return;
        }

        if self.pending_toplevels.contains_key(&surface_id)
            || buffer_commit == xdg_shell::BufferCommit::Removed
            || self.has_active_popups()
        {
            xdg_shell::handle_surface_commit(self, surface, buffer_commit);
        } else if let Some(&wid) = self.surface_to_window.get(&surface_id) {
            self.sync_window_size_hints(wid);
            self.sync_floating_committed_size(wid);
        }

        if let Some(&wid) = self.surface_to_window.get(&surface_id) {
            let buffer_delta = compositor::with_states(surface, |states| {
                states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .buffer_delta
                    .take()
            });
            if let Some(delta) = buffer_delta
                && (delta.x != 0 || delta.y != 0)
            {
                let is_floating_non_fs = self.core.windows.get(wid).is_some_and(|win| {
                    win.floating
                        && !win
                            .workspace
                            .and_then(|ws_id| self.core.workspaces.get(ws_id))
                            .is_some_and(|ws| ws.fullscreen == Some(wid))
                });
                if is_floating_non_fs {
                    let _ = self.apply_core_action(CoreAction::MoveFloating {
                        window_id: wid,
                        dx: delta.x,
                        dy: delta.y,
                    });
                }
            }
        }

        if needs_redraw && !self.pending_toplevels.contains_key(&surface_id) {
            if self.is_session_locked() {
                return;
            }
            // Fast path: root toplevel window commit without subsurface parent walk.
            if let Some(&wid) = self.surface_to_window.get(&surface_id) {
                self.request_window_redraw(wid);
                return;
            }
            let root = root_surface_of(surface);
            let root_id = root.id();
            if let Some(&wid) = self.surface_to_window.get(&root_id) {
                self.request_window_redraw(wid);
            } else if self.layer_surface_to_monitor.contains_key(&root_id) {
                self.request_layer_redraw_by_id(&root_id);
            } else if self.has_active_popups()
                && let Some(popup) = self.popups.find_popup(&root)
                && let Ok(popup_root) = desktop::find_popup_root_surface(&popup)
            {
                let popup_root_id = popup_root.id();
                if let Some(&wid) = self.surface_to_window.get(&popup_root_id) {
                    self.request_window_redraw(wid);
                } else if self.layer_surface_to_monitor.contains_key(&popup_root_id) {
                    self.request_layer_redraw_by_id(&popup_root_id);
                }
            } else if input_method::handle_surface_commit(self, surface) {
                // IME popup output sync & redraw already scheduled.
            } else {
                let is_dnd_icon = self
                    .dnd_icon
                    .as_ref()
                    .is_some_and(|icon| &icon.surface == surface || icon.surface == root);
                if let Some(ref mut dnd_icon) = self.dnd_icon
                    && &dnd_icon.surface == surface
                {
                    compositor::with_states(surface, |states| {
                        if let Some(delta) = states
                            .cached_state
                            .get::<SurfaceAttributes>()
                            .current()
                            .buffer_delta
                            .take()
                        {
                            dnd_icon.offset += delta;
                        }
                    });
                }
                let is_root_cursor_surface = matches!(
                    &self.cursor_status,
                    CursorImageStatus::Surface(s) if s == surface
                ) || matches!(
                    &self.client_cursor_status,
                    CursorImageStatus::Surface(s) if s == surface
                );
                if is_root_cursor_surface {
                    compositor::with_states(surface, |states| {
                        if let Some(cursor_attrs) = states.data_map.get::<CursorImageSurfaceData>()
                            && let Ok(mut attrs) = cursor_attrs.lock()
                            && let Some(delta) = states
                                .cached_state
                                .get::<SurfaceAttributes>()
                                .current()
                                .buffer_delta
                                .take()
                        {
                            attrs.hotspot -= delta;
                        }
                    });
                }
                let is_cursor_surface = is_root_cursor_surface
                    || matches!(
                        &self.cursor_status,
                        CursorImageStatus::Surface(s) if s == &root
                    )
                    || matches!(
                        &self.client_cursor_status,
                        CursorImageStatus::Surface(s) if s == &root
                    );
                if is_cursor_surface || is_dnd_icon {
                    self.request_cursor_redraw();
                } else if let Some(or_rect) =
                    self.override_redirect_rect_for_surface(surface, &root)
                {
                    self.request_redraw_for_rect(or_rect);
                } else if let Some(mid) = self
                    .monitor_for_surface(surface)
                    .or_else(|| self.monitor_for_surface(&root))
                {
                    self.redraw_requested.insert(mid);
                }
            }
        }
    }
    fn new_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
        self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
        if let Some(mid) = self.monitor_for_surface(parent) {
            self.sync_surface_output(surface, Some(mid));
        }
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
            .monitor_for_surface(&surface)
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
