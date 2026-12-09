//! Nested Wayland (`winit`) backend with `GlesRenderer`, `zwp_linux_dmabuf_v1`
//! EGL import, `OutputDamageTracker`, and `wl_surface.frame` callbacks.

use std::error::Error;
use std::mem;
use std::time::{Duration, Instant};

use calloop::EventLoop;
use leaf_config::{Config, Modifier};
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
use smithay::reexports::winit::icon::{Icon, RgbaIcon};
use smithay::reexports::winit::window::{Window as WinitWindow, WindowAttributes};
use smithay::utils::Transform;
use smithay::wayland::presentation::Refresh;
use tracing::{debug, info, warn};

use crate::backend;
use crate::backend::virtual_output::VirtualOutputManager;
use crate::config_reload::ConfigSource;
use crate::handlers::{export_dmabuf, image_capture, screencopy};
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
    backend::set_wayland_default_max_buffer_size(&mut display);
    let display_handle = display.handle();

    let mut state = LeafState::new(display_handle, event_loop.handle(), config)?;
    state.config_source = config_source;
    state.nested_mod = nested_mod;

    let socket_name = backend::bind_wayland_and_ipc(&event_loop, &mut display, &mut state)?;

    // Initialize winit window + GlesRenderer.
    let attrs = WindowAttributes::default()
        .with_title(format!("leaf ({socket_name})"))
        .with_surface_size(LogicalSize::new(1280.0, 800.0))
        .with_window_icon(build_window_icon())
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
    let mut virtual_outputs = VirtualOutputManager::new();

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
                    state.cancel_all_input_grabs();
                    state.pointer.last_absolute_location = None;
                }
            }
            WinitEvent::Input(input_event) => {
                input::handle_input_event(state, input_event, Some(monitor_id));
            }
        })?;

    let start_time = Instant::now();
    let mut last_winit_cursor: Option<(bool, CursorIcon)> = None;

    while state.running {
        let has_winit_redraw = state.redraw_requested.contains(&monitor_id);
        let has_unarmed_virtual_redraw = !virtual_outputs.has_armed_timer()
            && state.redraw_requested.iter().any(|&mid| mid != monitor_id);
        let mut dispatch_timeout = if has_winit_redraw || has_unarmed_virtual_redraw {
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
        if state.output_config_dirty {
            state.output_config_dirty = false;
            state.reconcile_virtual_outputs();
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

        let elapsed = start_time.elapsed();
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
            render::send_output_frame_callbacks(&state, monitor_id, layout.as_deref(), elapsed);
            let now = state.clock.now().into();
            render::signal_output_commit_barriers(&mut state, monitor_id, layout.as_deref(), now);
            state.flush_x11_coalesced_configures();
        }

        // Drive any runtime virtual outputs on the shared `GlesRenderer` (without GBM allocator).
        virtual_outputs.tick(
            &mut state,
            backend.renderer(),
            &mut cursor_cache,
            None,
            &event_loop.handle(),
            Instant::now(),
            elapsed,
        );

        if !state.pending_screencopies.is_empty() {
            screencopy::process_pending_screencopies(
                &mut state,
                backend.renderer(),
                &mut cursor_cache,
                monitor_id,
                elapsed,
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
                elapsed,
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

/// Build the embedded `leaf` window icon for nested `winit` sessions.
fn build_window_icon() -> Option<Icon> {
    const ICON_SIZE: u32 = 64;
    RgbaIcon::new(rasterize_leaf_icon(ICON_SIZE), ICON_SIZE, ICON_SIZE)
        .ok()
        .map(Icon::from)
}

/// Rasterize the canonical `assets/leaf.svg` 4-pane tiled leaf mark into a
/// `size × size` RGBA8 buffer using 4×4 supersampling.
fn rasterize_leaf_icon(size: u32) -> Vec<u8> {
    const SLATE: [f32; 3] = [0x43 as f32, 0x4C as f32, 0x5E as f32];
    const SAGE: [f32; 3] = [0xA3 as f32, 0xBE as f32, 0x8C as f32];
    const SAMPLES: u32 = 4;

    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let inv_size = 128.0 / size as f32;
    let inv_samples = 1.0 / (SAMPLES * SAMPLES) as f32;

    for py in 0..size {
        for px in 0..size {
            let mut r = 0.0f32;
            let mut g = 0.0f32;
            let mut b = 0.0f32;
            let mut a = 0.0f32;

            for sy in 0..SAMPLES {
                let y = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * inv_size;
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * inv_size;
                    let color = if (78.0..=120.0).contains(&x) && (8.0..=50.0).contains(&y) {
                        Some(SAGE)
                    } else if (8.0..=68.0).contains(&x) && (78.0..=120.0).contains(&y) {
                        Some(SLATE)
                    } else if (8.0..=68.0).contains(&x) && (8.0..=68.0).contains(&y) {
                        if x < 50.0 && y < 50.0 {
                            let dx = x - 50.0;
                            let dy = y - 50.0;
                            (dx * dx + dy * dy <= 42.0 * 42.0).then_some(SLATE)
                        } else {
                            Some(SLATE)
                        }
                    } else if (78.0..=120.0).contains(&x) && (60.0..=120.0).contains(&y) {
                        if x > 78.0 && y > 78.0 {
                            let dx = x - 78.0;
                            let dy = y - 78.0;
                            (dx * dx + dy * dy <= 42.0 * 42.0).then_some(SLATE)
                        } else {
                            Some(SLATE)
                        }
                    } else {
                        None
                    };

                    if let Some(rgb) = color {
                        r += rgb[0];
                        g += rgb[1];
                        b += rgb[2];
                        a += 1.0;
                    }
                }
            }

            let idx = ((py * size + px) * 4) as usize;
            if a > 0.0 {
                let coverage = a * inv_samples;
                rgba[idx] = (r / a).round() as u8;
                rgba[idx + 1] = (g / a).round() as u8;
                rgba[idx + 2] = (b / a).round() as u8;
                rgba[idx + 3] = (coverage * 255.0).round() as u8;
            }
        }
    }

    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_window_icon_rasterizes_canonical_panes() {
        assert!(build_window_icon().is_some());

        let rgba = rasterize_leaf_icon(64);
        assert_eq!(rgba.len(), 64 * 64 * 4);

        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * 64 + x) * 4) as usize;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };

        // Outer top-left corner is outside the rounded leaf arc (transparent).
        assert_eq!(pixel(4, 4)[3], 0);
        // Top-right pane center (~(99, 29) in 128-space -> (49, 14) in 64-space) is sage green.
        assert_eq!(pixel(49, 14), [0xA3, 0xBE, 0x8C, 0xFF]);
        // Bottom-left pane center (~(38, 99) -> (19, 49)) is slate.
        assert_eq!(pixel(19, 49), [0x43, 0x4C, 0x5E, 0xFF]);
        // Vertical gutter (~x=73 -> 36) is transparent.
        assert_eq!(pixel(36, 32)[3], 0);
    }
}
