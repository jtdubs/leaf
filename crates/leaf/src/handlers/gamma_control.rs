//! `zwlr_gamma_control_manager_v1` (`wlsunset`, `gammastep`, `redshift`) Wayland protocol handlers.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::ErrorKind;
use std::mem::{self, size_of};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use leaf_core::MonitorId;
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::gamma_control::v1::server::zwlr_gamma_control_manager_v1::{
    self, ZwlrGammaControlManagerV1,
};
use smithay::reexports::wayland_protocols_wlr::gamma_control::v1::server::zwlr_gamma_control_v1::{
    self, ZwlrGammaControlV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use tracing::debug;

use crate::state::{ClientState, LeafState};

const GAMMA_CONTROL_MANAGER_VERSION: u32 = 1;

/// Per-channel 16-bit gamma lookup table for a single output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GammaLut {
    pub red: Vec<u16>,
    pub green: Vec<u16>,
    pub blue: Vec<u16>,
}

impl GammaLut {
    /// Construct a linear identity gamma ramp of `size` entries per channel.
    #[must_use]
    pub fn identity(size: u32) -> Self {
        let len = size as usize;
        let ramp: Vec<u16> = match len {
            0 => Vec::new(),
            1 => vec![u16::MAX],
            _ => {
                let max_idx = (len - 1) as u64;
                (0..len)
                    .map(|i| ((i as u64 * u64::from(u16::MAX)) / max_idx) as u16)
                    .collect()
            }
        };
        Self {
            red: ramp.clone(),
            green: ramp.clone(),
            blue: ramp,
        }
    }
}

/// Per-output gamma capability, exclusive controller ownership, and active LUT.
#[derive(Debug, Default)]
struct OutputGammaState {
    /// Hardware CRTC gamma LUT size (`0` when unsupported or uninitialized).
    gamma_size: u32,
    /// Exclusive active `zwlr_gamma_control_v1` controller for this output, if any.
    active_control: Option<ZwlrGammaControlV1>,
    /// Active custom gamma LUT uploaded by `active_control` (`None` means linear identity).
    active_lut: Option<GammaLut>,
}

/// Registered `zwlr_gamma_control_manager_v1` Wayland global and per-output gamma state.
pub struct GammaControlManagerState {
    global: GlobalId,
    outputs: HashMap<MonitorId, OutputGammaState>,
    dirty: HashSet<MonitorId>,
}

impl GammaControlManagerState {
    /// Register the `zwlr_gamma_control_manager_v1` global on `display`.
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<LeafState, ZwlrGammaControlManagerV1, _>(
            GAMMA_CONTROL_MANAGER_VERSION,
            (),
        );
        Self {
            global,
            outputs: HashMap::new(),
            dirty: HashSet::new(),
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    /// Publish or update the hardware gamma LUT length for `monitor_id`.
    ///
    /// If `gamma_size` becomes `0` or changes while an active controller is bound, the
    /// active controller is notified with `failed` and its LUT is cleared.
    pub fn set_output_gamma_size(&mut self, monitor_id: MonitorId, gamma_size: u32) {
        let entry = self.outputs.entry(monitor_id).or_default();
        if entry.gamma_size == gamma_size {
            return;
        }
        entry.gamma_size = gamma_size;
        if let Some(ctrl) = entry.active_control.take() {
            if ctrl.is_alive() {
                ctrl.failed();
            }
            if entry.active_lut.take().is_some() && gamma_size > 0 {
                self.dirty.insert(monitor_id);
            }
        } else if entry.active_lut.take().is_some() && gamma_size > 0 {
            self.dirty.insert(monitor_id);
        }
        if gamma_size == 0 {
            self.dirty.remove(&monitor_id);
        }
    }

    /// Return the reported CRTC gamma LUT size for `monitor_id` (`0` if unsupported/unknown).
    #[must_use]
    pub fn gamma_size(&self, monitor_id: MonitorId) -> u32 {
        self.outputs
            .get(&monitor_id)
            .map_or(0, |entry| entry.gamma_size)
    }

    /// Return the currently active custom [`GammaLut`] for `monitor_id`, or `None` if at identity.
    #[must_use]
    pub fn active_lut(&self, monitor_id: MonitorId) -> Option<&GammaLut> {
        self.outputs
            .get(&monitor_id)
            .and_then(|entry| entry.active_lut.as_ref())
    }

    /// Return the effective [`GammaLut`] to upload to hardware for `monitor_id` (the active custom
    /// LUT if set, otherwise the linear identity ramp), or `None` if `gamma_size == 0`.
    #[must_use]
    pub fn effective_lut(&self, monitor_id: MonitorId) -> Option<GammaLut> {
        let entry = self.outputs.get(&monitor_id)?;
        if entry.gamma_size == 0 {
            return None;
        }
        Some(
            entry
                .active_lut
                .clone()
                .unwrap_or_else(|| GammaLut::identity(entry.gamma_size)),
        )
    }

    /// Whether any output has a pending gamma LUT change or identity reset for the backend.
    #[must_use]
    pub fn has_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Whether `monitor_id` currently has a pending gamma LUT update for the backend.
    #[must_use]
    pub fn is_dirty(&self, monitor_id: MonitorId) -> bool {
        self.dirty.contains(&monitor_id)
    }

    /// Mark `monitor_id` as needing a hardware gamma LUT upload (if `gamma_size > 0`).
    pub fn mark_dirty(&mut self, monitor_id: MonitorId) {
        if self.gamma_size(monitor_id) > 0 {
            self.dirty.insert(monitor_id);
        }
    }

    /// Mark every output that currently has an active custom gamma LUT as dirty (e.g. after
    /// VT switch resume so hardware CRTC gamma is restored).
    pub fn mark_active_luts_dirty(&mut self) {
        for (&monitor_id, entry) in &self.outputs {
            if entry.gamma_size > 0 && entry.active_lut.is_some() {
                self.dirty.insert(monitor_id);
            }
        }
    }

    /// Drain and return all monitor IDs with pending gamma LUT updates.
    pub fn take_dirty(&mut self) -> HashSet<MonitorId> {
        mem::take(&mut self.dirty)
    }

    /// Notify the active controller (if any) that `monitor_id` was removed and clear its state.
    pub fn notify_output_removed(&mut self, monitor_id: MonitorId) {
        self.dirty.remove(&monitor_id);
        if let Some(mut entry) = self.outputs.remove(&monitor_id)
            && let Some(ctrl) = entry.active_control.take()
            && ctrl.is_alive()
        {
            ctrl.failed();
        }
    }

    /// Notify the active controller (if any) that DRM `set_gamma` failed for `monitor_id`,
    /// revoking its ownership and clearing the stored custom LUT.
    pub fn notify_apply_failed(&mut self, monitor_id: MonitorId) {
        if let Some(entry) = self.outputs.get_mut(&monitor_id) {
            entry.active_lut = None;
            if let Some(ctrl) = entry.active_control.take()
                && ctrl.is_alive()
            {
                ctrl.failed();
            }
        }
    }

    fn release_controller(&mut self, resource: &ZwlrGammaControlV1, monitor_id: Option<MonitorId>) {
        let Some(monitor_id) = monitor_id else {
            return;
        };
        if let Some(entry) = self.outputs.get_mut(&monitor_id)
            && entry.active_control.as_ref() == Some(resource)
        {
            entry.active_control = None;
            if entry.active_lut.take().is_some() && entry.gamma_size > 0 {
                self.dirty.insert(monitor_id);
            }
        }
    }
}

/// User data attached to each `zwlr_gamma_control_v1` resource.
#[derive(Debug, Clone, Copy)]
pub struct GammaControlData {
    /// Target monitor if this controller won exclusivity; `None` if it failed immediately.
    pub monitor_id: Option<MonitorId>,
}

/// Read and validate a gamma LUT from `fd` without `mmap` (preventing `SIGBUS`).
///
/// Uses `FileExt::read_exact_at` at offset `0` so non-rewound file descriptors are handled
/// cleanly, followed by a 1-byte `read_at` EOF probe at `expected_bytes` so both truncated
/// and oversized descriptors are rejected.
fn read_gamma_lut(fd: OwnedFd, gamma_size: u32) -> Result<GammaLut, &'static str> {
    let size = gamma_size as usize;
    let channel_bytes = size
        .checked_mul(size_of::<u16>())
        .ok_or("gamma size overflow")?;
    let expected_bytes = channel_bytes
        .checked_mul(3)
        .ok_or("gamma table byte length overflow")?;
    if expected_bytes == 0 {
        return Err("gamma size is zero");
    }

    let file = File::from(fd);
    let mut buf = vec![0u8; expected_bytes];
    file.read_exact_at(&mut buf, 0)
        .map_err(|_| "gamma table fd is truncated or unreadable")?;

    let mut trailing = [0u8; 1];
    loop {
        match file.read_at(&mut trailing, expected_bytes as u64) {
            Ok(0) => break,
            Ok(_) => return Err("gamma table fd is larger than expected"),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err("failed to verify gamma table fd length"),
        }
    }

    let decode_channel = |slice: &[u8]| -> Vec<u16> {
        slice
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_ne_bytes)
            .collect()
    };

    Ok(GammaLut {
        red: decode_channel(&buf[..channel_bytes]),
        green: decode_channel(&buf[channel_bytes..2 * channel_bytes]),
        blue: decode_channel(&buf[2 * channel_bytes..]),
    })
}

impl GlobalDispatch<ZwlrGammaControlManagerV1, ()> for LeafState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        !ClientState::is_client_sandboxed(&client)
    }

    fn bind(
        _state: &mut Self,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrGammaControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrGammaControlManagerV1, ()> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrGammaControlManagerV1,
        request: zwlr_gamma_control_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_gamma_control_manager_v1::Request::GetGammaControl { id, output } => {
                let monitor_id = Output::from_resource(&output).and_then(|out| {
                    state
                        .outputs
                        .iter()
                        .find(|(_, tracked)| *tracked == &out)
                        .map(|(&mid, _)| mid)
                });

                let Some(mid) = monitor_id else {
                    let control = data_init.init(id, GammaControlData { monitor_id: None });
                    control.failed();
                    return;
                };

                let entry = state.gamma_control_state.outputs.entry(mid).or_default();
                let gamma_size = entry.gamma_size;
                let has_live_owner = entry
                    .active_control
                    .as_ref()
                    .is_some_and(Resource::is_alive);

                if gamma_size == 0 || has_live_owner {
                    let control = data_init.init(id, GammaControlData { monitor_id: None });
                    control.failed();
                    return;
                }

                let control = data_init.init(
                    id,
                    GammaControlData {
                        monitor_id: Some(mid),
                    },
                );
                entry.active_control = Some(control.clone());
                control.gamma_size(gamma_size);
            }
            zwlr_gamma_control_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrGammaControlV1, GammaControlData> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrGammaControlV1,
        request: zwlr_gamma_control_v1::Request,
        data: &GammaControlData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_gamma_control_v1::Request::SetGamma { fd } => {
                let Some(monitor_id) = data.monitor_id else {
                    // Already failed on creation; per spec ignore all requests except destroy.
                    return;
                };

                let gamma_size = {
                    let Some(entry) = state.gamma_control_state.outputs.get(&monitor_id) else {
                        return;
                    };
                    if entry.active_control.as_ref() != Some(resource) {
                        // Control has already been invalidated/failed; ignore per spec.
                        return;
                    }
                    entry.gamma_size
                };

                if gamma_size == 0 {
                    state.gamma_control_state.notify_apply_failed(monitor_id);
                    return;
                }

                match read_gamma_lut(fd, gamma_size) {
                    Ok(lut) => {
                        if let Some(entry) = state.gamma_control_state.outputs.get_mut(&monitor_id)
                        {
                            entry.active_lut = Some(lut);
                            state.gamma_control_state.dirty.insert(monitor_id);
                            debug!(
                                "queued {gamma_size}-entry gamma LUT update for monitor {monitor_id:?}"
                            );
                        }
                    }
                    Err(msg) => {
                        resource.post_error(zwlr_gamma_control_v1::Error::InvalidGamma, msg);
                    }
                }
            }
            zwlr_gamma_control_v1::Request::Destroy => {
                state
                    .gamma_control_state
                    .release_controller(resource, data.monitor_id);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrGammaControlV1,
        data: &GammaControlData,
    ) {
        state
            .gamma_control_state
            .release_controller(resource, data.monitor_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_ramp_endpoints_and_monotonicity() {
        let empty = GammaLut::identity(0);
        assert!(empty.red.is_empty());
        assert!(empty.green.is_empty());
        assert!(empty.blue.is_empty());

        let single = GammaLut::identity(1);
        assert_eq!(single.red, vec![u16::MAX]);
        assert_eq!(single.green, vec![u16::MAX]);
        assert_eq!(single.blue, vec![u16::MAX]);

        let two = GammaLut::identity(2);
        assert_eq!(two.red, vec![0, u16::MAX]);

        let lut256 = GammaLut::identity(256);
        assert_eq!(lut256.red.len(), 256);
        assert_eq!(lut256.red[0], 0x0000);
        assert_eq!(lut256.red[1], 0x0101);
        assert_eq!(lut256.red[128], 0x8080);
        assert_eq!(lut256.red[255], 0xFFFF);
        assert_eq!(lut256.red, lut256.green);
        assert_eq!(lut256.green, lut256.blue);
        assert!(lut256.red.windows(2).all(|w| w[0] < w[1]));
    }
}
