//! Nested Wayland (`winit`) backend with `GlesRenderer`, `zwp_linux_dmabuf_v1`
//! EGL import, `OutputDamageTracker`, and `wl_surface.frame` callbacks.

use std::error::Error;
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{EventLoop, Interest, Mode, PostAction};
use leaf_config::{Config, Modifier};
use leaf_core::compute_layout;
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::winit::{self, WinitEvent};
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::output::{PhysicalProperties, Subpixel};
use smithay::reexports::wayland_server::Display;
use smithay::reexports::winit::dpi::LogicalSize;
use smithay::reexports::winit::window::{Window as WinitWindow, WindowAttributes};
use smithay::utils::Transform;
use smithay::wayland::socket::ListeningSocketSource;
use tracing::{debug, info, warn};

use crate::config_reload;
use crate::handlers::{pointer_constraints, screencopy};
use crate::input;
use crate::ipc;
use crate::render;
use crate::render::cursor::CursorThemeCache;
use crate::state::{ClientState, LeafState};

/// Run `leaf` nested inside an existing Wayland/X11 session using the `winit` backend.
pub fn run_winit(
    config: Config,
    config_path: Option<PathBuf>,
    nested_mod: Option<Modifier>,
) -> Result<(), Box<dyn Error>> {
    let mut event_loop: EventLoop<'static, LeafState> = EventLoop::try_new()?;
    let mut display: Display<LeafState> = Display::new()?;
    let display_handle = display.handle();

    let mut state = LeafState::new(display_handle.clone(), event_loop.handle(), config);
    state.config_path = config_path;
    state.nested_mod = nested_mod;

    // Bind Wayland listening socket (`WAYLAND_DISPLAY`).
    let socket_source = ListeningSocketSource::new_auto()?;
    let socket_name = socket_source.socket_name().to_string_lossy().into_owned();
    state.wayland_display = Some(socket_name.clone());
    info!("listening on WAYLAND_DISPLAY={socket_name}");

    let mut accept_dh = display_handle.clone();
    event_loop
        .handle()
        .insert_source(socket_source, move |client_stream, _, _| {
            if let Err(err) =
                accept_dh.insert_client(client_stream, Arc::new(ClientState::default()))
            {
                warn!("failed to accept Wayland client: {err}");
            }
        })?;

    // Bind Unix domain socket IPC server (`LEAF_SOCKET`).
    let ipc_socket_path = ipc::default_socket_path(&socket_name);
    state.start_ipc(ipc_socket_path)?;

    // Wake calloop whenever Wayland clients send requests on the display socket.
    let display_poll_fd = display.backend().poll_fd().try_clone_to_owned()?;
    event_loop.handle().insert_source(
        Generic::new(display_poll_fd, Interest::READ, Mode::Level),
        |_, _, _| Ok(PostAction::Continue),
    )?;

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

    // Eagerly spawn rootless XWayland so `DISPLAY=:<n>` is available to D-Bus/systemd and
    // `spawn-at-startup` commands.
    if let Err(err) = state.start_xwayland() {
        warn!("failed to start XWayland (continuing without X11 support): {err}");
    }

    // Export session environment (`WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP=leaf`, `DISPLAY`) and
    // launch `spawn-at-startup` commands once Wayland, IPC, and XWayland sockets are bound.
    config_reload::export_session_environment(&state);
    config_reload::run_startup_commands(&mut state);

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
                    state.keybinds.clear_suppressed();
                    input::pointer::cancel_active_grab(state);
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
        let dispatch_timeout = if !state.redraw_requested.is_empty() {
            Some(Duration::from_millis(16))
        } else {
            None
        };
        event_loop.dispatch(dispatch_timeout, &mut state)?;
        display.dispatch_clients(&mut state)?;
        state.flush_ipc_events();
        if state.cursor_config_dirty {
            state.cursor_config_dirty = false;
            cursor_cache = CursorThemeCache::from_config(&state.config.cursor);
        }
        sync_winit_cursor(
            backend.window(),
            &state.cursor_status,
            &mut last_winit_cursor,
        );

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
                .then(|| compute_layout(&state.core, monitor_id))
                .flatten();
            let age = backend.buffer_age().unwrap_or(0);
            let render_damage = {
                let (renderer, mut fb) = backend.bind()?;
                let elements = render::assemble_output_elements(
                    renderer,
                    &mut state,
                    monitor_id,
                    layout.as_ref(),
                );
                let clear_color = render::background_clear_color(&state.config.general);
                let res =
                    damage_tracker.render_output(renderer, &mut fb, age, &elements, clear_color)?;
                res.damage.cloned()
            };
            if let Some(damage) = render_damage
                && !damage.is_empty()
            {
                frame_damaged = true;
                backend.submit(Some(&damage))?;
            }
            render::send_output_frame_callbacks(
                &state,
                monitor_id,
                layout.as_ref(),
                start_time.elapsed(),
            );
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

        display.flush_clients()?;
    }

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
