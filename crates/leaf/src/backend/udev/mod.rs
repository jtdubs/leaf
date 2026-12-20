//! Native bare-metal TTY backend (`libseat` + `udev` + `drm` + `gbm` + `libinput`)
//! with multi-output hotplug, independent per-CRTC vblank scheduling, and fallback frame timers.

pub mod drm;
pub mod input;
pub mod surface;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::env;
use std::error::Error;
use std::io::{self, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, RegistrationToken};
use leaf_config::Config;
use smithay::backend::drm::{DrmEvent, DrmEventMetadata, DrmNode, NodeType};
use smithay::backend::input::{
    Event as BackendEvent, GestureSwipeUpdateEvent as BackendSwipeUpdateEvent, InputEvent,
};
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{UdevBackend, UdevEvent, primary_gpu};
use smithay::input::keyboard::KeyboardSource;
use smithay::input::tablet::{TabletDescriptor, TabletSeatTrait};
use smithay::output::{Output, PhysicalProperties, Subpixel};
use smithay::reexports::drm::control::crtc;
use smithay::reexports::input as libinput;
use smithay::reexports::input::event::gesture::GestureEventCoordinates;
use smithay::reexports::wayland_server::Display;
use smithay::utils::Point;
use tracing::{debug, error, info, warn};

use crate::backend;
use crate::backend::udev::drm::DrmManager;
use crate::backend::udev::input::LibinputDeviceTracker;
use crate::config_reload::{self, ConfigSource};
use crate::input::{self as leaf_input, gestures};
use crate::logging;
use crate::render;
use crate::state::LeafState;

/// 1 Hz fallback frame-callback timer interval for occluded, unviewed, or DPMS-off windows.
const FALLBACK_FRAME_INTERVAL: Duration = Duration::from_secs(1);

/// Events queued by `calloop` sources and drained sequentially in the main loop with full
/// mutable access to both [`LeafState`] and [`DrmManager`].
pub enum UdevLoopEvent {
    Session(SessionEvent),
    Udev(UdevEvent),
    Drm {
        node: DrmNode,
        event: DrmEvent,
        metadata: Option<DrmEventMetadata>,
    },
    DeferredVBlank {
        node: DrmNode,
        crtc: crtc::Handle,
        metadata: Option<DrmEventMetadata>,
    },
    RenderDeadline {
        node: DrmNode,
        crtc: crtc::Handle,
    },
    InputDeviceAdded(libinput::Device),
    InputDeviceRemoved(libinput::Device),
    FallbackFrameTick,
}

/// Run `leaf` directly on a bare-metal TTY using `libseat`, `udev`, `drm`/`gbm`, and `libinput`.
pub fn run_udev(config: Config, config_source: Option<ConfigSource>) -> Result<(), Box<dyn Error>> {
    let mut event_loop: EventLoop<'static, LeafState> = EventLoop::try_new()?;
    let mut display: Display<LeafState> = Display::new()?;
    backend::set_wayland_default_max_buffer_size(&mut display);
    let display_handle = display.handle();

    let mut state = LeafState::new(display_handle, event_loop.handle(), config)?;
    state.config_source = config_source;
    state.udev_backend_active = true;
    state.manages_user_session =
        !env::var_os("LEAF_NO_SESSION_TARGET").is_some_and(|v| !v.is_empty() && v != "0");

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
    backend::bind_wayland_and_ipc(&event_loop, &mut display, &mut state)?;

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
    state.drm_session_paused = !session.is_active();
    if !session.is_active() {
        info!("libseat session is inactive at startup; suspending libinput until VT activation");
        libinput_context.suspend();
    }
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
            InputEvent::GestureSwipeUpdate { event } => {
                let delta = BackendSwipeUpdateEvent::delta(&event);
                let delta_unaccelerated = Point::from((
                    GestureEventCoordinates::dx_unaccelerated(&event),
                    GestureEventCoordinates::dy_unaccelerated(&event),
                ));
                gestures::handle_gesture_swipe_update_raw(
                    state,
                    delta,
                    delta_unaccelerated,
                    BackendEvent::time(&event),
                );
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

    let drm_manager = Rc::new(RefCell::new(DrmManager::new(
        primary_gpu_node,
        &state.config.cursor,
        event_loop.handle(),
    )?));
    state.drm_lease_backend = Some(Rc::clone(&drm_manager));

    // Open primary GPU first so `zwp_linux_dmabuf_v1` feedback anchors on it.
    for (node, path) in &initial_devices {
        if *node == primary_gpu_node
            && let Err(err) = drm_manager.borrow_mut().add_device(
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
            && let Err(err) = drm_manager.borrow_mut().add_device(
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
    backend::start_session_services(&mut state);

    let start_time = Instant::now();
    let mut session_active = session.is_active();
    let mut fallback_timer_token: Option<RegistrationToken> = None;
    let mut pending_added_devices: Vec<(DrmNode, PathBuf)> = Vec::new();
    let mut pending_removed_devices: Vec<DrmNode> = Vec::new();
    let mut last_fallback_check: Option<(u64, usize, usize, usize, bool, bool)> = None;
    let mut fallback_topology_dirty = true;

    while state.running {
        let (has_pending_redraws, context_lost_retry) = {
            let dm = drm_manager.borrow();
            let has_non_virtual_redraws = state
                .redraw_requested
                .iter()
                .any(|mid| !dm.virtual_outputs.is_active(*mid));
            let has_unarmed_virtual_redraws = !dm.virtual_outputs.has_armed_timer()
                && state
                    .redraw_requested
                    .iter()
                    .any(|mid| dm.virtual_outputs.is_active(*mid));
            (
                has_non_virtual_redraws
                    || has_unarmed_virtual_redraws
                    || !dm.mirror_redraw_pending.is_empty(),
                dm.recovery_retry_timeout(&state, Instant::now()),
            )
        };
        let dispatch_timeout = compute_udev_dispatch_timeout(
            session_active,
            has_pending_redraws,
            context_lost_retry,
            render::commit_timer_timeout(&state),
        );
        event_loop.dispatch(dispatch_timeout, &mut state)?;
        let post_dispatch_wake = Instant::now();
        display.dispatch_clients(&mut state)?;
        if session_active && render::commit_timer_timeout(&state) == Some(Duration::ZERO) {
            let now = state.clock.now().into();
            render::signal_expired_commit_timers(&mut state, now);
        }

        // Drain queued backend events sequentially.
        while let Some(ev) = event_queue.borrow_mut().pop_front() {
            match ev {
                UdevLoopEvent::Session(SessionEvent::PauseSession) => {
                    info!("libseat session paused (VT switch away)");
                    session_active = false;
                    fallback_topology_dirty = true;
                    libinput_context.suspend();
                    drm_manager.borrow_mut().pause(&mut state);
                    if let Some(keyboard) = state.seat.get_keyboard() {
                        keyboard.release_source(&mut state, KeyboardSource::MAIN);
                    }
                    state.keybinds.clear_suppressed();
                    state.reset_interaction_mode();
                    state.cancel_all_input_grabs();
                }
                UdevLoopEvent::Session(SessionEvent::ActivateSession) => {
                    info!("libseat session activated (VT switch back)");
                    session_active = true;
                    fallback_topology_dirty = true;
                    if let Err(err) = libinput_context.resume() {
                        warn!("failed to resume libinput context: {err:?}");
                    }
                    // Drain deferred device removals BEFORE `activate()` so `activate()` never
                    // touches a DRM device that was unplugged while switched away.
                    for node in pending_removed_devices.drain(..) {
                        drm_manager.borrow_mut().remove_device(
                            node,
                            &mut session,
                            &event_loop.handle(),
                            &mut state,
                        );
                    }
                    drm_manager.borrow_mut().activate(&mut state);
                    for (node, path) in pending_added_devices.drain(..) {
                        if let Err(err) = drm_manager.borrow_mut().add_device(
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
                    fallback_topology_dirty = true;
                    match DrmNode::from_dev_id(device_id) {
                        Ok(node) => {
                            if session_active {
                                if let Err(err) = drm_manager.borrow_mut().add_device(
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
                                // Keep any prior `pending_removed_devices` entry intact so an
                                // unplug+replug while switched away still tears down the stale FD
                                // before `activate()` and then opens the fresh FD below.
                                if !pending_added_devices.iter().any(|(n, _)| *n == node) {
                                    pending_added_devices.push((node, path));
                                }
                            }
                        }
                        Err(err) => warn!("ignoring udev Added with invalid DRM node: {err}"),
                    }
                }
                UdevLoopEvent::Udev(UdevEvent::Changed { device_id }) => {
                    fallback_topology_dirty = true;
                    match DrmNode::from_dev_id(device_id) {
                        Ok(node) => {
                            if session_active {
                                drm_manager.borrow_mut().device_changed(node, &mut state);
                            } else {
                                state.output_config_dirty = true;
                            }
                        }
                        Err(err) => debug!("ignoring udev Changed for non-DRM node: {err}"),
                    }
                }
                UdevLoopEvent::Udev(UdevEvent::Removed { device_id }) => {
                    fallback_topology_dirty = true;
                    match DrmNode::from_dev_id(device_id) {
                        Ok(node) => {
                            pending_added_devices.retain(|(n, _)| *n != node);
                            if session_active {
                                drm_manager.borrow_mut().remove_device(
                                    node,
                                    &mut session,
                                    &event_loop.handle(),
                                    &mut state,
                                );
                            } else {
                                info!(
                                    "deferring removed DRM device {node} while session is paused"
                                );
                                if !pending_removed_devices.contains(&node) {
                                    pending_removed_devices.push(node);
                                }
                            }
                        }
                        Err(err) => debug!("ignoring udev Removed for non-DRM node: {err}"),
                    }
                }
                UdevLoopEvent::Drm {
                    node,
                    event,
                    metadata,
                } => {
                    if session_active {
                        drm_manager.borrow_mut().handle_drm_event(
                            node,
                            event,
                            metadata,
                            &event_queue,
                            &mut state,
                            start_time.elapsed(),
                        );
                    }
                }
                UdevLoopEvent::DeferredVBlank {
                    node,
                    crtc,
                    metadata,
                } => {
                    if session_active {
                        drm_manager.borrow_mut().handle_deferred_vblank(
                            node,
                            crtc,
                            metadata,
                            &mut state,
                            start_time.elapsed(),
                        );
                    }
                }
                UdevLoopEvent::RenderDeadline { node, crtc } => {
                    if session_active {
                        drm_manager
                            .borrow_mut()
                            .handle_render_deadline(node, crtc, &mut state);
                    }
                }
                UdevLoopEvent::InputDeviceAdded(device) => {
                    if device.has_capability(libinput::DeviceCapability::TabletTool) {
                        let desc = TabletDescriptor::from(&device);
                        debug!(
                            "registering tablet device '{}' (sysname={})",
                            device.name(),
                            device.sysname()
                        );
                        state
                            .seat
                            .tablet_seat()
                            .add_wp_tablet(&state.display_handle, &desc);
                    }
                    let snap = input::snapshot_libinput_device(&device);
                    state.input_devices.retain(|d| d.sysname != snap.sysname);
                    state.input_devices.push(snap);
                    state
                        .input_devices
                        .sort_by(|a, b| a.sysname.cmp(&b.sysname));
                    device_tracker.on_device_added(
                        device,
                        &state.config.input,
                        state.current_led_state,
                        &mut state.pointer.device_scroll_factors,
                        &mut state.touch_output_map,
                        &mut state.tablet_sizes,
                    );
                }
                UdevLoopEvent::InputDeviceRemoved(device) => {
                    if device.has_capability(libinput::DeviceCapability::TabletTool) {
                        let desc = TabletDescriptor::from(&device);
                        debug!(
                            "removing tablet device '{}' (sysname={})",
                            device.name(),
                            device.sysname()
                        );
                        let tablet_seat = state.seat.tablet_seat();
                        tablet_seat.remove_tablet(&desc);
                        if tablet_seat.count_tablets() == 0 {
                            tablet_seat.clear_tools();
                        }
                    }
                    let removed_sysname = device.sysname();
                    state.input_devices.retain(|d| d.sysname != removed_sysname);
                    device_tracker.on_device_removed(
                        &device,
                        &mut state.pointer.device_scroll_factors,
                        &mut state.touch_output_map,
                        &mut state.tablet_sizes,
                    );
                }
                UdevLoopEvent::FallbackFrameTick => {
                    if session_active {
                        let active_monitors = drm_manager.borrow().active_monitor_ids();
                        render::send_fallback_frame_callbacks(
                            &state,
                            &active_monitors,
                            &fallback_output,
                            start_time.elapsed(),
                        );
                        let now = state.clock.now().into();
                        render::signal_fallback_commit_barriers(&mut state, &active_monitors, now);
                    }
                }
            }
        }

        // Sync hardware keyboard LEDs (CapsLock / NumLock / ScrollLock) whenever XKB lock state changes.
        if state.pending_led_sync {
            state.pending_led_sync = false;
            device_tracker.update_keyboard_leds(state.current_led_state);
        }

        // Execute pending VT switch (`Ctrl+Alt+F1..F12`).
        if let Some(vt) = state.pending_vt_switch.take() {
            info!("requesting VT switch to VT {vt}");
            if let Err(err) = session.change_vt(vt) {
                warn!("session.change_vt({vt}) failed: {err}");
            }
        }

        // Re-apply per-device libinput config on live reload.
        if state.input_config_dirty {
            state.input_config_dirty = false;
            device_tracker.apply_input_config(
                &state.config.input,
                &mut state.pointer.device_scroll_factors,
                &mut state.touch_output_map,
            );
        }

        // Rebuild xcursor theme cache on live reload.
        if state.cursor_config_dirty {
            state.cursor_config_dirty = false;
            drm_manager
                .borrow_mut()
                .rebuild_cursor_cache(&state.config.cursor);
        }

        // Suspend keyboard focus (and flush `wl_keyboard::leave` to clients) before any
        // potentially blocking DRM modeset / DPMS transition so client-side key repeat cannot
        // fire while `libinput` key-release events are queued behind a slow `ALLOW_MODESET` ioctl.
        let needs_drm_reconcile = session_active
            && (state.pending_system_resume
                || state.output_config_dirty
                || !state.pending_output_configs.is_empty()
                || state.output_power_dirty);
        let suspended_kb_focus =
            if needs_drm_reconcile && state.suspend_keyboard_focus_for_modeset() {
                let _ = display.flush_clients();
                true
            } else {
                false
            };

        // Recover DRM surfaces, connectors, and gamma LUTs after system resume
        // (`org.freedesktop.login1` `PrepareForSleep(false)`) when resuming directly onto our
        // active VT without a `libseat` `PauseSession`/`ActivateSession` cycle.
        if state.pending_system_resume {
            state.pending_system_resume = false;
            if session_active {
                info!("system resumed on active VT; running DRM resume recovery");
                drm_manager.borrow_mut().on_system_resumed(&mut state);
                fallback_topology_dirty = true;
            } else {
                debug!(
                    "system resumed while session is paused; deferring DRM recovery to ActivateSession"
                );
            }
        }

        // Reconcile outputs on live reload or `OutputEnable` / `OutputDisable` / `OutputToggle`
        // (e.g. lid switch or hotkey/IPC) when the DRM session is active; while paused,
        // `ActivateSession` will re-scan & reconcile.
        if session_active && state.output_config_dirty {
            state.output_config_dirty = false;
            drm_manager.borrow_mut().reconcile_outputs(&mut state);
            fallback_topology_dirty = true;
        }

        // Validate and apply queued `zwlr_output_manager_v1` `test` / `apply` configurations.
        if session_active && !state.pending_output_configs.is_empty() {
            drm_manager
                .borrow_mut()
                .process_pending_output_configs(&mut state);
            fallback_topology_dirty = true;
        }

        // Apply `zwlr_output_power_management_v1` DPMS On/Off transitions.
        if session_active && state.output_power_dirty {
            state.output_power_dirty = false;
            drm_manager.borrow_mut().reconcile_output_power(&mut state);
            fallback_topology_dirty = true;
        }

        if suspended_kb_focus {
            state.reevaluate_focus();
        }

        state.flush_ipc_events();
        drm_manager.borrow_mut().process_dmabuf_imports(&mut state);

        // Flush input events, wl_surface.frame callbacks, and wp_presentation feedback to
        // clients before GPU rendering / DRM commits / screencopies so client CPU/GPU work
        // overlaps with compositor rendering rather than waiting behind it.
        display.flush_clients()?;
        state
            .perf_metrics
            .record_event_to_flush(post_dispatch_wake.elapsed());

        if session_active {
            let elapsed = start_time.elapsed();
            drm_manager
                .borrow_mut()
                .flush_redraws(&mut state, &event_queue, elapsed);
            // Apply pending `zwlr_gamma_control_manager_v1` CRTC gamma LUT updates after
            // `flush_redraws` so newly enabled / DPMS-On / VT-activated CRTCs have an active
            // modeset committed before `drmModeCrtcSetGamma` is invoked.
            if state.has_dirty_gamma() {
                drm_manager.borrow_mut().reconcile_gamma(&mut state);
            }
            drm_manager
                .borrow_mut()
                .process_pending_screencopies(&mut state, elapsed);
        }

        // Dynamically arm/disarm the 1 Hz fallback frame timer so idle sessions with all
        // mapped windows visible sleep completely without unconditional wakeups.
        let need_fallback_timer = if !session_active {
            last_fallback_check = None;
            false
        } else {
            let layout_gen = state.core.layout_generation();
            let mapped_len = state.mapped_windows.len();
            let layer_len = state.layer_surface_to_monitor.len();
            let lock_surface_len = state.lock_surface_count();
            let is_locked = state.is_session_locked();
            if !fallback_topology_dirty
                && let Some((
                    last_gen,
                    last_len,
                    last_layer_len,
                    last_lock_len,
                    last_locked,
                    cached,
                )) = last_fallback_check
                && last_gen == layout_gen
                && last_len == mapped_len
                && last_layer_len == layer_len
                && last_lock_len == lock_surface_len
                && last_locked == is_locked
            {
                cached
            } else {
                let need = render::has_occluded_or_unviewed_windows(&state, |mid| {
                    drm_manager.borrow().is_monitor_active(mid)
                });
                last_fallback_check = Some((
                    layout_gen,
                    mapped_len,
                    layer_len,
                    lock_surface_len,
                    is_locked,
                    need,
                ));
                fallback_topology_dirty = false;
                need
            }
        };
        match (need_fallback_timer, fallback_timer_token) {
            (true, None) => {
                let timer_queue = Rc::clone(&event_queue);
                match event_loop.handle().insert_source(
                    Timer::from_duration(FALLBACK_FRAME_INTERVAL),
                    move |_, _, _| {
                        timer_queue
                            .borrow_mut()
                            .push_back(UdevLoopEvent::FallbackFrameTick);
                        TimeoutAction::ToDuration(FALLBACK_FRAME_INTERVAL)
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

        // Flush any events generated during `flush_redraws` or `process_pending_screencopies`
        // (e.g., empty-damage frame callbacks or screencopy ready notifications).
        display.flush_clients()?;
    }

    state.drm_lease_backend = None;
    config_reload::stop_session_target();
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

/// Compute the `calloop` dispatch timeout for `run_udev`.
///
/// - When `session_active` is `false` (VT switched away), waits indefinitely (`None`).
/// - When redraws are pending and a `ContextLost` recovery backoff is active, sleeps cleanly
///   until `retry_at` (`Some(retry_wait)`) instead of busy-spinning at 16 ms — and returns
///   `Some(Duration::ZERO)` once `retry_at` has elapsed so the retry executes immediately.
/// - Otherwise uses the 16 ms fallback timeout when redraws are pending, clamped by any active
///   `wp_commit_timing_v1` timer.
#[must_use]
fn compute_udev_dispatch_timeout(
    session_active: bool,
    has_pending_redraws: bool,
    context_lost_retry_wait: Option<Duration>,
    commit_timer_wait: Option<Duration>,
) -> Option<Duration> {
    if !session_active {
        return None;
    }

    let mut dispatch_timeout = if has_pending_redraws {
        match context_lost_retry_wait {
            Some(retry_wait) => Some(retry_wait),
            None => Some(Duration::from_millis(16)),
        }
    } else {
        None
    };

    if let Some(timer_wait) = commit_timer_wait {
        dispatch_timeout = Some(match dispatch_timeout {
            Some(cur) => cur.min(timer_wait),
            None => timer_wait,
        });
    }

    dispatch_timeout
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_udev_dispatch_timeout_clamps_context_lost_backoff_without_busy_spin() {
        // Inactive session always blocks indefinitely regardless of pending redraws or timers.
        assert_eq!(
            compute_udev_dispatch_timeout(
                false,
                true,
                Some(Duration::from_secs(2)),
                Some(Duration::from_millis(5)),
            ),
            None
        );

        // Normal pending redraws without backoff use the 16ms fallback timeout.
        assert_eq!(
            compute_udev_dispatch_timeout(true, true, None, None),
            Some(Duration::from_millis(16))
        );

        // Future ContextLost backoff sleeps directly until retry_at (no 16ms busy-spin).
        assert_eq!(
            compute_udev_dispatch_timeout(true, true, Some(Duration::from_millis(2500)), None),
            Some(Duration::from_millis(2500))
        );

        // Already-elapsed ContextLost backoff wakes immediately (Duration::ZERO).
        assert_eq!(
            compute_udev_dispatch_timeout(true, true, Some(Duration::ZERO), None),
            Some(Duration::ZERO)
        );

        // An earlier commit timer still clamps the backoff wakeup, while a later commit timer
        // does not delay an earlier backoff wakeup.
        assert_eq!(
            compute_udev_dispatch_timeout(
                true,
                true,
                Some(Duration::from_secs(2)),
                Some(Duration::from_millis(8)),
            ),
            Some(Duration::from_millis(8))
        );
        assert_eq!(
            compute_udev_dispatch_timeout(
                true,
                true,
                Some(Duration::from_millis(50)),
                Some(Duration::from_secs(1)),
            ),
            Some(Duration::from_millis(50))
        );

        // No pending redraws and no commit timer -> block indefinitely even if backoff is set.
        assert_eq!(
            compute_udev_dispatch_timeout(true, false, Some(Duration::from_secs(2)), None),
            None
        );
    }
}
