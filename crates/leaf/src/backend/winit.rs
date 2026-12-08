//! Nested Wayland (`winit`) backend with `GlesRenderer`, `zwp_linux_dmabuf_v1`
//! EGL import, `OutputDamageTracker`, and `wl_surface.frame` callbacks.

use std::error::Error;
use std::mem;
use std::time::{Duration, Instant};

use calloop::EventLoop;
use leaf_config::{Config, Modifier};
use smithay::backend::input::InputTime;
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::winit::{self, WinitEvent};
use smithay::input::keyboard::KeyboardSource;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::output::{PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_frame_v1::CancelReason;
use smithay::reexports::wayland_server::Display;
use smithay::reexports::winit::dpi::LogicalSize;
use smithay::reexports::winit::window::{Window as WinitWindow, WindowAttributes};
use smithay::utils::{SERIAL_COUNTER, Transform};
use smithay::wayland::presentation::Refresh;
use tracing::{debug, info, warn};

use crate::backend;
use crate::config_reload::{self, ConfigSource};
use crate::handlers::{export_dmabuf, image_capture, pointer_constraints, screencopy};
use crate::input;
use crate::render;
use crate::render::cursor::CursorThemeCache;
use crate::state::LeafState;

/// Run `leaf` nested inside an existing Wayland/X11 session using the `winit` backend.
pub fn run_winit(
    config: Config,
    config_source: Option<ConfigSource>,
    nested_mod: Option<Modifier>,
) -> Result<(), Box<dyn Error>> {
    let mut event_loop: EventLoop<'static, LeafState> = EventLoop::try_new()?;
    let mut display: Display<LeafState> = Display::new()?;
    let display_handle = display.handle();

    let mut state = LeafState::new(display_handle, event_loop.handle(), config)?;
    state.config_source = config_source;
    state.nested_mod = nested_mod;

    let socket_name = backend::bind_wayland_and_ipc(&event_loop, &mut display, &mut state)?;

    // Initialize winit window + GlesRenderer.
    let attrs = WindowAttributes::default()
        .with_title(format!("leaf ({socket_name})"))
        .with_surface_size(LogicalSize::new(1280.0, 800.0))
        .with_visible(true);
    let (mut backend, winit_event_loop) = winit::init_from_attributes::<GlesRenderer>(attrs)?;

    // Advertise `zwp_linux_dmabuf_v1` with GL-supported formats and enable EGL validation.
    let dmabuf_formats = backend.renderer().dmabuf_formats();
    state.init_dmabuf_global(dmabuf_formats);

    // Register the nested winit output in `LeafState` and `leaf-core`.
    // `winit` EGL window framebuffers have bottom-left origin (`Transform::Flipped180`).
    let initial_size = backend.window_size();
    let initial_scale = backend.scale_factor();
    let monitor_id = state.add_output(
        "winit-1".to_string(),
        (initial_size.w, initial_size.h),
        60_000,
        initial_scale,
        (0, 0),
        Transform::Flipped180,
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "leaf".into(),
            model: "winit".into(),
            serial_number: "unknown".into(),
        },
    );
    state.redraw_requested.insert(monitor_id);

    backend::start_session_services(&mut state);

    let winit_output = state
        .outputs
        .get(&monitor_id)
        .expect("winit output must exist");
    let mut damage_tracker = OutputDamageTracker::from_output(winit_output);
    let mut cursor_cache = CursorThemeCache::from_config(&state.config.cursor);

    event_loop
        .handle()
        .insert_source(winit_event_loop, move |event, _, state| match event {
            WinitEvent::Resized { size, scale_factor } => {
                debug!("winit resized: {}x{} @ {scale_factor}", size.w, size.h);
                state.update_output_geometry(
                    monitor_id,
                    (size.w, size.h),
                    60_000,
                    scale_factor,
                    (0, 0),
                    Transform::Flipped180,
                );
                state.redraw_requested.insert(monitor_id);
            }
            WinitEvent::Redraw => {
                state.redraw_requested.insert(monitor_id);
            }
            WinitEvent::CloseRequested => {
                info!("winit close requested; exiting leaf");
                state.running = false;
            }
            WinitEvent::Focus(focused) => {
                if !focused {
                    if let Some(keyboard) = state.seat.get_keyboard() {
                        keyboard.release_source(state, KeyboardSource::MAIN);
                    }
                    state.keybinds.clear_suppressed();
                    state.reset_interaction_mode();
                    state.gestures.reset();
                    input::pointer::cancel_active_grab(state);
                    if let Some(pointer) = state.seat.get_pointer() {
                        pointer.unset_grab(
                            state,
                            SERIAL_COUNTER.next_serial(),
                            InputTime::from_millis(0),
                        );
                    }
                    if let Some(touch) = state.seat.get_touch() {
                        touch.cancel(state);
                        touch.unset_grab(state);
                    }
                    input::tablet::cancel_all_tools(state);
                    state.dnd_icon = None;
                    pointer_constraints::deactivate_active_constraint(state, false);
                    state.pointer.last_absolute_location = None;
                    state.pointer.suppressed_buttons.clear();
                    state.pointer.pressed_buttons.clear();
                }
            }
            WinitEvent::Input(input_event) => {
                input::handle_input_event(state, input_event, Some(monitor_id));
            }
        })?;

    let start_time = Instant::now();
    let mut last_winit_cursor: Option<(bool, CursorIcon)> = None;

    while state.running {
        let mut dispatch_timeout = if !state.redraw_requested.is_empty() {
            Some(Duration::from_millis(16))
        } else {
            None
        };
        if let Some(timer_wait) = render::commit_timer_timeout(&state) {
            dispatch_timeout = Some(match dispatch_timeout {
                Some(cur) => cur.min(timer_wait),
                None => timer_wait,
            });
        }
        event_loop.dispatch(dispatch_timeout, &mut state)?;
        display.dispatch_clients(&mut state)?;
        if render::commit_timer_timeout(&state) == Some(Duration::ZERO) {
            let now = state.clock.now().into();
            render::signal_expired_commit_timers(&mut state, now);
        }
        state.flush_ipc_events();
        if state.cursor_config_dirty {
            state.cursor_config_dirty = false;
            cursor_cache = CursorThemeCache::from_config(&state.config.cursor);
        }
        let effective_cursor = state.effective_cursor_status();
        sync_winit_cursor(backend.window(), &effective_cursor, &mut last_winit_cursor);

        // Validate any queued `zwp_linux_dmabuf_v1` buffer imports against EGL/GlesRenderer.
        if !state.pending_dmabuf_imports.is_empty() {
            let pending = mem::take(&mut state.pending_dmabuf_imports);
            for (dmabuf, notifier) in pending {
                match backend.renderer().import_dmabuf(&dmabuf, None) {
                    Ok(_) => {
                        let _ = notifier.successful::<LeafState>();
                    }
                    Err(err) => {
                        warn!("EGL dmabuf import failed: {err}");
                        notifier.failed();
                    }
                }
            }
        }

        let mut frame_damaged = false;
        if state.redraw_requested.remove(&monitor_id) {
            let layout = (!state.is_session_locked())
                .then(|| state.cached_layout(monitor_id))
                .flatten();
            let age = backend.buffer_age().unwrap_or(0);
            let (render_damage, render_states) = {
                let (renderer, mut fb) = backend.bind()?;
                let elements = render::assemble_output_elements(
                    renderer,
                    &mut state,
                    monitor_id,
                    layout.as_deref(),
                );
                let clear_color = render::output_clear_color(
                    &state.config.general,
                    !state.is_session_locked()
                        && layout.as_deref().is_some_and(|l| l.fullscreen.is_some()),
                );
                let res =
                    damage_tracker.render_output(renderer, &mut fb, age, &elements, clear_color)?;
                (res.damage.cloned(), res.states)
            };
            if let Some(damage) = render_damage
                && !damage.is_empty()
            {
                frame_damaged = true;
                backend.submit(Some(&damage))?;
                if let Some(mut feedback) = render::take_output_presentation_feedback(
                    &state,
                    monitor_id,
                    layout.as_deref(),
                    &render_states,
                ) {
                    feedback.presented(
                        state.clock.now(),
                        Refresh::Fixed(Duration::from_nanos(16_666_667)),
                        0,
                        wp_presentation_feedback::Kind::empty(),
                    );
                }
            }
            render::send_output_frame_callbacks(
                &state,
                monitor_id,
                layout.as_deref(),
                start_time.elapsed(),
            );
            let now = state.clock.now().into();
            render::signal_output_commit_barriers(&mut state, monitor_id, layout.as_deref(), now);
            state.flush_x11_coalesced_configures();
        }

        if !state.pending_screencopies.is_empty() {
            screencopy::process_pending_screencopies(
                &mut state,
                backend.renderer(),
                &mut cursor_cache,
                monitor_id,
                start_time.elapsed(),
                frame_damaged,
            );
        }

        if state.image_capture_manager_state.has_pending_frames() {
            image_capture::process_pending_image_captures(
                &mut state,
                backend.renderer(),
                &mut cursor_cache,
                None,
                true,
                start_time.elapsed(),
            );
        }

        if !state.pending_export_dmabufs.is_empty() {
            let reason = if state.is_session_locked() {
                CancelReason::Temporary
            } else {
                CancelReason::Permanent
            };
            export_dmabuf::cancel_all_pending(&mut state, reason);
        }

        display.flush_clients()?;
    }

    config_reload::stop_session_target();
    Ok(())
}

fn sync_winit_cursor(
    window: &dyn WinitWindow,
    status: &CursorImageStatus,
    last: &mut Option<(bool, CursorIcon)>,
) {
    let desired = match status {
        CursorImageStatus::Hidden => (false, CursorIcon::Default),
        CursorImageStatus::Named(icon) => (true, *icon),
        CursorImageStatus::Surface(_) => (true, CursorIcon::Default),
    };
    if *last == Some(desired) {
        return;
    }
    window.set_cursor_visible(desired.0);
    if desired.0 {
        window.set_cursor(desired.1.into());
    }
    *last = Some(desired);
}
