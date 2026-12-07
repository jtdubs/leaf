//! `zwlr_export_dmabuf_manager_v1` zero-copy GPU DMA-BUF screen capture handler.
//!
//! Security & lifecycle invariants:
//! - `zwlr_export_dmabuf_manager_v1` is hidden from `wp_security_context_v1` sandboxed clients
//!   via `!ClientState::is_client_sandboxed(client)`.
//! - While `SessionLockState != Unlocked`, frames are immediately cancelled with
//!   `CancelReason::Temporary` so desktop pixels are never exported while locked.
//! - On non-DRM backends (winit / headless) without a GBM allocator, pending frames are cleanly
//!   cancelled with `CancelReason::Permanent`.

use std::time::Duration;

use leaf_core::MonitorId;
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::GbmAllocator;
use smithay::backend::allocator::{Allocator, Buffer as AllocBuffer, Fourcc, Modifier};
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{Bind, Color32F};
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_frame_v1::{
    self, CancelReason, Flags as ExportDmabufFlags, ZwlrExportDmabufFrameV1,
};
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_manager_v1::{
    self, ZwlrExportDmabufManagerV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::{Physical, Scale, Size, Transform};
use tracing::warn;

use crate::render;
use crate::render::cursor::CursorThemeCache;
use crate::render::geometry::sanitize_scale;
use crate::state::{ClientState, LeafState};

const EXPORT_DMABUF_MANAGER_VERSION: u32 = 1;

/// Registered `zwlr_export_dmabuf_manager_v1` Wayland global state.
#[derive(Debug)]
pub struct ExportDmabufManagerState {
    global: GlobalId,
}

impl ExportDmabufManagerState {
    /// Register the `zwlr_export_dmabuf_manager_v1` global on `display`.
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<LeafState, ZwlrExportDmabufManagerV1, _>(
            EXPORT_DMABUF_MANAGER_VERSION,
            (),
        );
        Self { global }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }
}

/// Per-frame user data attached to each `zwlr_export_dmabuf_frame_v1` resource.
#[derive(Debug, Clone, Copy)]
pub struct ExportDmabufFrameData;

/// A validated `zwlr_export_dmabuf_frame_v1` request queued for zero-copy GPU export.
#[derive(Debug)]
pub struct PendingExportDmabuf {
    pub frame: ZwlrExportDmabufFrameV1,
    pub monitor_id: MonitorId,
    pub overlay_cursor: bool,
}

impl GlobalDispatch<ZwlrExportDmabufManagerV1, ()> for LeafState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        !ClientState::is_client_sandboxed(&client)
    }

    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrExportDmabufManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrExportDmabufManagerV1, ()> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrExportDmabufManagerV1,
        request: zwlr_export_dmabuf_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_export_dmabuf_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => {
                let frame = data_init.init(frame, ExportDmabufFrameData);

                if state.is_session_locked() {
                    frame.cancel(CancelReason::Temporary);
                    return;
                }

                let Some(target_output) = Output::from_resource(&output) else {
                    frame.cancel(CancelReason::Permanent);
                    return;
                };
                let Some((&monitor_id, out)) =
                    state.outputs.iter().find(|(_, out)| **out == target_output)
                else {
                    frame.cancel(CancelReason::Permanent);
                    return;
                };
                let valid_mode = out
                    .current_mode()
                    .is_some_and(|mode| mode.size.w > 0 && mode.size.h > 0);
                if !valid_mode {
                    frame.cancel(CancelReason::Permanent);
                    return;
                }

                state.pending_export_dmabufs.push(PendingExportDmabuf {
                    frame,
                    monitor_id,
                    overlay_cursor: overlay_cursor != 0,
                });
                state.redraw_requested.insert(monitor_id);
            }
            zwlr_export_dmabuf_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrExportDmabufFrameV1, ExportDmabufFrameData> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        frame: &ZwlrExportDmabufFrameV1,
        request: zwlr_export_dmabuf_frame_v1::Request,
        _data: &ExportDmabufFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, zwlr_export_dmabuf_frame_v1::Request::Destroy) {
            state
                .pending_export_dmabufs
                .retain(|pending| pending.frame != *frame);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        frame: &ZwlrExportDmabufFrameV1,
        _data: &ExportDmabufFrameData,
    ) {
        state
            .pending_export_dmabufs
            .retain(|pending| pending.frame != *frame);
    }
}

/// Cancel all queued `zwlr_export_dmabuf_frame_v1` requests for `monitor_id`.
pub fn cancel_pending_for_output(
    state: &mut LeafState,
    monitor_id: MonitorId,
    reason: CancelReason,
) {
    let mut remaining = Vec::new();
    for pending in state.pending_export_dmabufs.drain(..) {
        if pending.monitor_id == monitor_id {
            if pending.frame.is_alive() {
                pending.frame.cancel(reason);
            }
        } else {
            remaining.push(pending);
        }
    }
    state.pending_export_dmabufs = remaining;
}

/// Cancel all queued `zwlr_export_dmabuf_frame_v1` requests across all outputs (e.g. on session
/// lock or on backends without GBM DMA-BUF allocation).
pub fn cancel_all_pending(state: &mut LeafState, reason: CancelReason) {
    for pending in state.pending_export_dmabufs.drain(..) {
        if pending.frame.is_alive() {
            pending.frame.cancel(reason);
        }
    }
}

/// Validated, cursor-grouped `zwlr_export_dmabuf_frame_v1` requests ready for GPU export.
#[derive(Debug)]
pub struct PreparedExportDmabufs {
    pub phys_size: Size<i32, Physical>,
    pub output_transform: Transform,
    pub scale: f64,
    pub clear_color: Color32F,
    pub without_cursor: Vec<PendingExportDmabuf>,
    pub with_cursor: Vec<PendingExportDmabuf>,
}

/// Drain pending `zwlr_export_dmabuf_frame_v1` requests for `monitor_id`, enforce session-lock
/// and output-mode guards (cancelling frames with the appropriate [`CancelReason`]), and
/// partition live requests by `overlay_cursor`.
pub fn prepare_pending_export_dmabufs(
    state: &mut LeafState,
    monitor_id: MonitorId,
) -> Option<PreparedExportDmabufs> {
    let mut matching = Vec::new();
    let mut remaining = Vec::new();
    for pending in state.pending_export_dmabufs.drain(..) {
        if pending.monitor_id == monitor_id {
            if pending.frame.is_alive() {
                matching.push(pending);
            }
        } else {
            remaining.push(pending);
        }
    }
    state.pending_export_dmabufs = remaining;

    if matching.is_empty() {
        return None;
    }

    if state.is_session_locked() {
        for req in matching {
            req.frame.cancel(CancelReason::Temporary);
        }
        return None;
    }

    let Some(output) = state.outputs.get(&monitor_id) else {
        for req in matching {
            req.frame.cancel(CancelReason::Permanent);
        }
        return None;
    };
    let Some(mode) = output.current_mode() else {
        for req in matching {
            req.frame.cancel(CancelReason::Permanent);
        }
        return None;
    };
    if mode.size.w <= 0 || mode.size.h <= 0 {
        for req in matching {
            req.frame.cancel(CancelReason::Permanent);
        }
        return None;
    }

    let phys_size = mode.size;
    let output_transform = output.current_transform();
    let scale = sanitize_scale(output.current_scale().fractional_scale());
    let layout = state.cached_layout(monitor_id);
    let clear_color = render::output_clear_color(
        &state.config.general,
        layout.as_deref().is_some_and(|l| l.fullscreen.is_some()),
    );

    let mut without_cursor = Vec::new();
    let mut with_cursor = Vec::new();
    for req in matching {
        if req.overlay_cursor {
            with_cursor.push(req);
        } else {
            without_cursor.push(req);
        }
    }

    Some(PreparedExportDmabufs {
        phys_size,
        output_transform,
        scale,
        clear_color,
        without_cursor,
        with_cursor,
    })
}

/// Service queued `zwlr_export_dmabuf_frame_v1` requests for `monitor_id` via zero-copy GPU
/// rendering into a GBM-allocated `Dmabuf`.
#[allow(clippy::too_many_arguments)]
pub fn process_pending_export_dmabufs(
    state: &mut LeafState,
    renderer: &mut GlesRenderer,
    allocator: &mut GbmAllocator<DrmDeviceFd>,
    render_node: DrmNode,
    cursor_cache: &mut CursorThemeCache,
    monitor_id: MonitorId,
    timestamp: Duration,
) {
    let Some(prepared) = prepare_pending_export_dmabufs(state, monitor_id) else {
        return;
    };

    if !prepared.without_cursor.is_empty() {
        export_group(
            state,
            renderer,
            allocator,
            render_node,
            cursor_cache,
            monitor_id,
            prepared.phys_size,
            prepared.output_transform,
            prepared.scale,
            prepared.clear_color,
            false,
            timestamp,
            prepared.without_cursor,
        );
    }

    if !prepared.with_cursor.is_empty() {
        export_group(
            state,
            renderer,
            allocator,
            render_node,
            cursor_cache,
            monitor_id,
            prepared.phys_size,
            prepared.output_transform,
            prepared.scale,
            prepared.clear_color,
            true,
            timestamp,
            prepared.with_cursor,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn export_group(
    state: &mut LeafState,
    renderer: &mut GlesRenderer,
    allocator: &mut GbmAllocator<DrmDeviceFd>,
    render_node: DrmNode,
    cursor_cache: &mut CursorThemeCache,
    monitor_id: MonitorId,
    phys_size: Size<i32, Physical>,
    output_transform: Transform,
    scale: f64,
    clear_color: Color32F,
    overlay_cursor: bool,
    timestamp: Duration,
    requests: Vec<PendingExportDmabuf>,
) {
    let render_modifiers: Vec<Modifier> = renderer
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .filter(|fmt| fmt.code == Fourcc::Abgr8888)
        .map(|fmt| fmt.modifier)
        .collect();
    let fallback_modifiers = [Modifier::Linear, Modifier::Invalid];
    let preferred_modifiers = if render_modifiers.is_empty() {
        fallback_modifiers.as_slice()
    } else {
        render_modifiers.as_slice()
    };

    let width = phys_size.w as u32;
    let height = phys_size.h as u32;
    let bo = match allocator.create_buffer(width, height, Fourcc::Abgr8888, preferred_modifiers) {
        Ok(bo) => bo,
        Err(first_err) => {
            match allocator.create_buffer(width, height, Fourcc::Abgr8888, &fallback_modifiers) {
                Ok(bo) => bo,
                Err(fallback_err) => {
                    warn!(
                        "export-dmabuf GBM allocation failed ({first_err}; linear fallback: {fallback_err})"
                    );
                    for req in requests {
                        req.frame.cancel(CancelReason::Temporary);
                    }
                    return;
                }
            }
        }
    };

    let mut dmabuf = match bo.export() {
        Ok(dmabuf) => dmabuf,
        Err(err) => {
            warn!("export-dmabuf GBM export failed: {err}");
            for req in requests {
                req.frame.cancel(CancelReason::Temporary);
            }
            return;
        }
    };
    dmabuf.set_node(render_node);

    let layout = state.cached_layout(monitor_id);
    let elements = if overlay_cursor {
        render::assemble_output_elements_with_cursor(
            renderer,
            state,
            monitor_id,
            layout.as_deref(),
            cursor_cache,
        )
    } else {
        render::assemble_output_elements(renderer, state, monitor_id, layout.as_deref())
    };

    {
        let mut fb = match renderer.bind(&mut dmabuf) {
            Ok(fb) => fb,
            Err(err) => {
                warn!("export-dmabuf Dmabuf bind failed: {err}");
                for req in requests {
                    req.frame.cancel(CancelReason::Temporary);
                }
                return;
            }
        };
        let mut tracker = OutputDamageTracker::new(phys_size, Scale::from(scale), output_transform);
        match tracker.render_output(renderer, &mut fb, 0, &elements, clear_color) {
            Ok(res) => {
                drop(fb);
                if let Err(err) = res.sync.wait() {
                    warn!("export-dmabuf sync wait interrupted: {err}");
                }
            }
            Err(err) => {
                warn!("export-dmabuf render_output failed: {err}");
                for req in requests {
                    req.frame.cancel(CancelReason::Temporary);
                }
                return;
            }
        }
    }

    let format = dmabuf.format();
    let mod_u64: u64 = format.modifier.into();
    let mod_high = (mod_u64 >> 32) as u32;
    let mod_low = (mod_u64 & 0xffff_ffff) as u32;
    let num_objects = dmabuf.num_planes() as u32;

    let secs = timestamp.as_secs();
    let tv_sec_hi = (secs >> 32) as u32;
    let tv_sec_lo = (secs & 0xffff_ffff) as u32;
    let tv_nsec = timestamp.subsec_nanos();

    for req in requests {
        req.frame.frame(
            width,
            height,
            0,
            0,
            0,
            ExportDmabufFlags::Transient,
            format.code as u32,
            mod_high,
            mod_low,
            num_objects,
        );
        for (idx, (fd, (offset, stride))) in dmabuf
            .handles()
            .zip(dmabuf.offsets().zip(dmabuf.strides()))
            .enumerate()
        {
            let obj_size = stride.saturating_mul(height).saturating_add(offset);
            req.frame
                .object(idx as u32, fd, obj_size, offset, stride, idx as u32);
        }
        req.frame.ready(tv_sec_hi, tv_sec_lo, tv_nsec);
    }
}
