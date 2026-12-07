//! Native bare-metal TTY backend (`libseat` + `udev` + `drm` + `gbm` + `libinput`)
//! with multi-output hotplug, independent per-CRTC vblank scheduling, and fallback frame timers.

pub mod drm;
pub mod input;
pub mod surface;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::error::Error;
use std::io::{self, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, Interest, Mode, PostAction, RegistrationToken};
use leaf_config::Config;
use smithay::backend::drm::{DrmEvent, DrmNode, NodeType};
use smithay::backend::input::InputEvent;
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{UdevBackend, UdevEvent, primary_gpu};
use smithay::output::{Output, PhysicalProperties, Subpixel};
use smithay::reexports::input as libinput;
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;
use tracing::{debug, error, info, warn};

use crate::backend::udev::drm::DrmManager;
use crate::backend::udev::input::LibinputDeviceTracker;
use crate::config_reload;
use crate::handlers::pointer_constraints;
use crate::input as leaf_input;
use crate::ipc;
use crate::logging;
use crate::render;
use crate::state::{ClientState, LeafState};

/// Events queued by `calloop` sources and drained sequentially in the main loop with full
/// mutable access to both [`LeafState`] and [`DrmManager`].
pub enum UdevLoopEvent {
    Session(SessionEvent),
    Udev(UdevEvent),
    Drm { node: DrmNode, event: DrmEvent },
    InputDeviceAdded(libinput::Device),
    InputDeviceRemoved(libinput::Device),
    FallbackFrameTick,
}

/// Run `leaf` directly on a bare-metal TTY using `libseat`, `udev`, `drm`/`gbm`, and `libinput`.
pub fn run_udev(config: Config, config_path: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    let mut event_loop: EventLoop<'static, LeafState> = EventLoop::try_new()?;
    let mut display: Display<LeafState> = Display::new()?;
    let display_handle = display.handle();

    let mut state = LeafState::new(display_handle.clone(), event_loop.handle(), config);
    state.config_path = config_path;
    state.udev_backend_active = true;

    // 1. Open `libseat` session and register crash-safe TTY teardown callback.
    let (mut session, session_notifier) = LibSeatSession::new()?;
    let seat_name = session.seat();
    info!("opened libseat session on seat '{seat_name}'");

    logging::register_teardown_callback(|| {
        let _ = io::stderr().write_all(
            b"leaf: panic teardown -- releasing libseat/DRM session and returning to TTY\n",
        );
        let _ = io::stderr().flush();
    });

    // 2. Bind Wayland listening socket (`WAYLAND_DISPLAY`) and IPC socket (`LEAF_SOCKET`).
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

    let ipc_socket_path = ipc::default_socket_path(&socket_name);
    state.start_ipc(ipc_socket_path)?;

    let display_poll_fd = display.backend().poll_fd().try_clone_to_owned()?;
    event_loop.handle().insert_source(
        Generic::new(display_poll_fd, Interest::READ, Mode::Level),
        |_, _, _| Ok(PostAction::Continue),
    )?;

    // Shared event queue populated by calloop callbacks and drained each loop iteration.
    let event_queue: Rc<RefCell<VecDeque<UdevLoopEvent>>> = Rc::new(RefCell::new(VecDeque::new()));

    // 3. Attach `libseat` session notifier (PauseSession / ActivateSession).
    let session_queue = Rc::clone(&event_queue);
    event_loop
        .handle()
        .insert_source(session_notifier, move |event, _, _| {
            session_queue
                .borrow_mut()
                .push_back(UdevLoopEvent::Session(event));
        })?;

    // 4. Attach `libinput` backend via `libseat` session interface.
    let mut libinput_context = libinput::Libinput::new_with_udev::<
        LibinputSessionInterface<LibSeatSession>,
    >(session.clone().into());
    libinput_context
        .udev_assign_seat(&seat_name)
        .map_err(|()| format!("failed to assign libinput udev seat '{seat_name}'"))?;
    let libinput_backend = LibinputInputBackend::new(libinput_context.clone());

    let input_queue = Rc::clone(&event_queue);
    event_loop
        .handle()
        .insert_source(libinput_backend, move |event, _, state| match event {
            InputEvent::DeviceAdded { device } => {
                input_queue
                    .borrow_mut()
                    .push_back(UdevLoopEvent::InputDeviceAdded(device));
            }
            InputEvent::DeviceRemoved { device } => {
                input_queue
                    .borrow_mut()
                    .push_back(UdevLoopEvent::InputDeviceRemoved(device));
            }
            other => {
                leaf_input::handle_input_event(state, other, None);
            }
        })?;

    let mut device_tracker = LibinputDeviceTracker::default();

    // 5. Initialize `udev` backend and discover initial DRM GPUs.
    let udev_backend = UdevBackend::new(&seat_name)?;
    let initial_devices: Vec<(DrmNode, PathBuf)> = udev_backend
        .device_list()
        .filter_map(|(dev_id, path)| {
            DrmNode::from_dev_id(dev_id)
                .ok()
                .map(|node| (node, path.to_path_buf()))
        })
        .collect();

    let primary_gpu_node = resolve_primary_gpu(&seat_name, &initial_devices)?;
    info!("selected primary GPU node: {primary_gpu_node}");

    let mut drm_manager = DrmManager::new(primary_gpu_node, &state.config.cursor)?;

    // Open primary GPU first so `zwp_linux_dmabuf_v1` feedback anchors on it.
    for (node, path) in &initial_devices {
        if *node == primary_gpu_node
            && let Err(err) = drm_manager.add_device(
                *node,
                path,
                &mut session,
                &event_loop.handle(),
                &event_queue,
                &mut state,
            )
        {
            error!(
                "failed to open primary GPU {node} ({}): {err}",
                path.display()
            );
        }
    }
    for (node, path) in &initial_devices {
        if *node != primary_gpu_node
            && let Err(err) = drm_manager.add_device(
                *node,
                path,
                &mut session,
                &event_loop.handle(),
                &event_queue,
                &mut state,
            )
        {
            warn!(
                "failed to open secondary GPU {node} ({}): {err}",
                path.display()
            );
        }
    }

    let udev_queue = Rc::clone(&event_queue);
    event_loop
        .handle()
        .insert_source(udev_backend, move |event, _, _| {
            udev_queue
                .borrow_mut()
                .push_back(UdevLoopEvent::Udev(event));
        })?;

    // Unregistered fallback `Output` handle used solely for `SurfaceFrameThrottlingState`
    // bookkeeping when delivering fallback frame callbacks while outputs are occluded/DPMS-off.
    let fallback_output = Output::new(
        "leaf-fallback".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "leaf".into(),
            model: "fallback".into(),
            serial_number: "0".into(),
        },
    );

    // 6. Eagerly spawn rootless XWayland, export session environment (`WAYLAND_DISPLAY`,
    //    `XDG_CURRENT_DESKTOP=leaf`, `DISPLAY`), and launch `spawn-at-startup` commands.
    if let Err(err) = state.start_xwayland() {
        warn!("failed to start XWayland (continuing without X11 support): {err}");
    }
    config_reload::export_session_environment(&state);
    config_reload::run_startup_commands(&mut state);

    let start_time = Instant::now();
    let mut session_active = session.is_active();
    let mut fallback_timer_token: Option<RegistrationToken> = None;
    let mut pending_added_devices: Vec<(DrmNode, PathBuf)> = Vec::new();

    while state.running {
        let dispatch_timeout = if session_active && !state.redraw_requested.is_empty() {
            Some(Duration::from_millis(16))
        } else {
            None
        };
        event_loop.dispatch(dispatch_timeout, &mut state)?;
        display.dispatch_clients(&mut state)?;

        // Drain queued backend events sequentially.
        while let Some(ev) = event_queue.borrow_mut().pop_front() {
            match ev {
                UdevLoopEvent::Session(SessionEvent::PauseSession) => {
                    info!("libseat session paused (VT switch away)");
                    session_active = false;
                    libinput_context.suspend();
                    drm_manager.pause();
                    state.keybinds.clear_suppressed();
                    state.reset_interaction_mode();
                    leaf_input::pointer::cancel_active_grab(&mut state);
                    pointer_constraints::deactivate_active_constraint(&mut state, false);
                    state.pointer.suppressed_buttons.clear();
                    state.pointer.pressed_buttons.clear();
                }
                UdevLoopEvent::Session(SessionEvent::ActivateSession) => {
                    info!("libseat session activated (VT switch back)");
                    session_active = true;
                    if let Err(err) = libinput_context.resume() {
                        warn!("failed to resume libinput context: {err:?}");
                    }
                    drm_manager.activate(&mut state);
                    for (node, path) in pending_added_devices.drain(..) {
                        if let Err(err) = drm_manager.add_device(
                            node,
                            &path,
                            &mut session,
                            &event_loop.handle(),
                            &event_queue,
                            &mut state,
                        ) {
                            warn!("failed to add deferred hotplugged DRM device {node}: {err}");
                        }
                    }
                }
                UdevLoopEvent::Udev(UdevEvent::Added { device_id, path }) => {
                    match DrmNode::from_dev_id(device_id) {
                        Ok(node) => {
                            if session_active {
                                if let Err(err) = drm_manager.add_device(
                                    node,
                                    &path,
                                    &mut session,
                                    &event_loop.handle(),
                                    &event_queue,
                                    &mut state,
                                ) {
                                    warn!("failed to add hotplugged DRM device {node}: {err}");
                                }
                            } else {
                                info!(
                                    "deferring hotplugged DRM device {node} ({}) while session is paused",
                                    path.display()
                                );
                                if !pending_added_devices.iter().any(|(n, _)| *n == node) {
                                    pending_added_devices.push((node, path));
                                }
                            }
                        }
                        Err(err) => warn!("ignoring udev Added with invalid DRM node: {err}"),
                    }
                }
                UdevLoopEvent::Udev(UdevEvent::Changed { device_id }) => {
                    match DrmNode::from_dev_id(device_id) {
                        Ok(node) => {
                            if session_active {
                                drm_manager.device_changed(node, &mut state);
                            } else {
                                state.output_config_dirty = true;
                            }
                        }
                        Err(err) => debug!("ignoring udev Changed for non-DRM node: {err}"),
                    }
                }
                UdevLoopEvent::Udev(UdevEvent::Removed { device_id }) => {
                    match DrmNode::from_dev_id(device_id) {
                        Ok(node) => {
                            pending_added_devices.retain(|(n, _)| *n != node);
                            drm_manager.remove_device(node, &event_loop.handle(), &mut state);
                        }
                        Err(err) => debug!("ignoring udev Removed for non-DRM node: {err}"),
                    }
                }
                UdevLoopEvent::Drm { node, event } => {
                    if session_active {
                        drm_manager.handle_drm_event(node, event, &mut state, start_time.elapsed());
                    }
                }
                UdevLoopEvent::InputDeviceAdded(device) => {
                    device_tracker.on_device_added(device, &state.config.input.touchpad);
                }
                UdevLoopEvent::InputDeviceRemoved(device) => {
                    device_tracker.on_device_removed(&device);
                }
                UdevLoopEvent::FallbackFrameTick => {
                    if session_active {
                        let active_monitors = drm_manager.active_monitor_ids();
                        render::send_fallback_frame_callbacks(
                            &state,
                            &active_monitors,
                            &fallback_output,
                            start_time.elapsed(),
                        );
                    }
                }
            }
        }

        // Execute pending VT switch (`Ctrl+Alt+F1..F12`).
        if let Some(vt) = state.pending_vt_switch.take() {
            info!("requesting VT switch to VT {vt}");
            if let Err(err) = session.change_vt(vt) {
                warn!("session.change_vt({vt}) failed: {err}");
            }
        }

        // Re-apply touchpad config on live reload.
        if state.input_config_dirty {
            state.input_config_dirty = false;
            device_tracker.apply_touchpad_config(&state.config.input.touchpad);
        }

        // Rebuild xcursor theme cache on live reload.
        if state.cursor_config_dirty {
            state.cursor_config_dirty = false;
            drm_manager.rebuild_cursor_cache(&state.config.cursor);
        }

        // Reconcile outputs on live reload or `OutputEnable` / `OutputDisable` (e.g. lid switch)
        // when the DRM session is active; while paused, `ActivateSession` will re-scan & reconcile.
        if session_active && state.output_config_dirty {
            state.output_config_dirty = false;
            drm_manager.reconcile_outputs(&mut state);
        }

        // Validate and apply queued `zwlr_output_manager_v1` `test` / `apply` configurations.
        if session_active && !state.pending_output_configs.is_empty() {
            drm_manager.process_pending_output_configs(&mut state);
        }

        // Apply `zwlr_output_power_management_v1` DPMS On/Off transitions.
        if session_active && state.output_power_dirty {
            state.output_power_dirty = false;
            drm_manager.reconcile_output_power(&mut state);
        }

        state.flush_ipc_events();
        drm_manager.process_dmabuf_imports(&mut state);

        if session_active {
            let elapsed = start_time.elapsed();
            drm_manager.flush_redraws(&mut state, elapsed);
            drm_manager.process_pending_screencopies(&mut state, elapsed);
        }

        // Dynamically arm/disarm the ~60 Hz fallback frame timer so idle sessions with all
        // mapped windows visible sleep completely without unconditional 60 Hz wakeups.
        let need_fallback_timer = session_active
            && render::has_occluded_or_unviewed_windows(&state, |mid| {
                drm_manager.is_monitor_active(mid)
            });
        match (need_fallback_timer, fallback_timer_token) {
            (true, None) => {
                let timer_queue = Rc::clone(&event_queue);
                match event_loop.handle().insert_source(
                    Timer::from_duration(Duration::from_millis(16)),
                    move |_, _, _| {
                        timer_queue
                            .borrow_mut()
                            .push_back(UdevLoopEvent::FallbackFrameTick);
                        TimeoutAction::ToDuration(Duration::from_millis(16))
                    },
                ) {
                    Ok(token) => fallback_timer_token = Some(token),
                    Err(err) => warn!("failed to arm fallback frame timer: {err}"),
                }
            }
            (false, Some(token)) => {
                event_loop.handle().remove(token);
                fallback_timer_token = None;
            }
            _ => {}
        }

        display.flush_clients()?;
    }

    logging::clear_teardown_callback();
    info!("leaf DRM/udev backend exited cleanly");
    Ok(())
}

/// Resolve the primary GPU [`DrmNode`] for `seat_name`, preferring the boot VGA GPU
/// reported by `udev::primary_gpu` and falling back to the first discovered DRM device.
fn resolve_primary_gpu(
    seat_name: &str,
    initial_devices: &[(DrmNode, PathBuf)],
) -> Result<DrmNode, Box<dyn Error>> {
    if let Ok(Some(path)) = primary_gpu(seat_name)
        && let Ok(node) = DrmNode::from_path(&path)
    {
        let primary = node.node_with_type(NodeType::Primary).and_then(Result::ok);
        return Ok(primary.unwrap_or(node));
    }

    initial_devices
        .first()
        .map(|(node, _)| *node)
        .ok_or_else(|| "no DRM GPU devices found on seat".into())
}
