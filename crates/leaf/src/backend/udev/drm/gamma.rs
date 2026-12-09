//! Per-CRTC DRM gamma LUT management preferring atomic `GAMMA_LUT` property blobs with
//! fallback to legacy `drmModeCrtcSetGamma`.

use std::io;
use std::mem::{self, size_of};
use std::num::NonZeroU64;
use std::os::fd::{AsFd, AsRawFd};

use smithay::backend::drm::DrmDevice;
use smithay::reexports::drm::control::{Device as ControlDevice, crtc, property};
use tracing::{debug, warn};

use crate::handlers::gamma_control::GammaLut;

/// Kernel `struct drm_color_lut` (`<drm/drm_mode.h>`): 16-bit per-channel LUT entry.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrmColorLut {
    pub red: u16,
    pub green: u16,
    pub blue: u16,
    pub reserved: u16,
}

/// Kernel `struct drm_mode_create_blob` (`<drm/drm_mode.h>`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrmModeCreateBlob {
    pub data: u64,
    pub length: u32,
    pub blob_id: u32,
}

/// Encode Linux `_IOWR('d', nr, size)` for DRM ioctls (`x86_64` / `aarch64` `asm-generic/ioctl.h`).
const fn drm_iowr(nr: u32, size: usize) -> libc::Ioctl {
    const IOC_READ_WRITE: u32 = 3; // _IOC_READ (2) | _IOC_WRITE (1)
    const DRM_IOCTL_BASE: u32 = b'd' as u32;
    let raw = (IOC_READ_WRITE << 30) | ((size as u32) << 16) | (DRM_IOCTL_BASE << 8) | nr;
    raw as libc::Ioctl
}

/// `DRM_IOCTL_MODE_CREATEPROPBLOB` (`_IOWR('d', 0xBD, struct drm_mode_create_blob)`).
pub const DRM_IOCTL_MODE_CREATEPROPBLOB: libc::Ioctl =
    drm_iowr(0xBD, size_of::<DrmModeCreateBlob>());

/// Pack separate per-channel 16-bit gamma ramps into a contiguous kernel `drm_color_lut` slice.
///
/// Returns `None` if the ramps are empty or have mismatched lengths.
#[must_use]
pub fn pack_drm_color_lut(red: &[u16], green: &[u16], blue: &[u16]) -> Option<Vec<DrmColorLut>> {
    let len = red.len();
    if len == 0 || green.len() != len || blue.len() != len {
        return None;
    }
    let mut entries = Vec::with_capacity(len);
    for i in 0..len {
        entries.push(DrmColorLut {
            red: red[i],
            green: green[i],
            blue: blue[i],
            reserved: 0,
        });
    }
    Some(entries)
}

/// Construct a linear identity `drm_color_lut` table of `size` entries (empty when `size == 0`).
#[must_use]
pub fn identity_drm_color_lut(size: u32) -> Vec<DrmColorLut> {
    let lut = GammaLut::identity(size);
    pack_drm_color_lut(&lut.red, &lut.green, &lut.blue).unwrap_or_default()
}

/// Create a DRM property blob for a dynamically-sized [`DrmColorLut`] slice via
/// `DRM_IOCTL_MODE_CREATEPROPBLOB`.
///
/// Needed because `drm 0.14`'s `ControlDevice::create_property_blob<T>` requires `T: Sized`.
fn create_gamma_lut_blob(drm: &DrmDevice, entries: &[DrmColorLut]) -> io::Result<NonZeroU64> {
    let byte_len = mem::size_of_val(entries);
    let length = u32::try_from(byte_len)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "gamma LUT blob too large"))?;
    let mut req = DrmModeCreateBlob {
        data: entries.as_ptr() as usize as u64,
        length,
        blob_id: 0,
    };
    let fd = drm.as_fd().as_raw_fd();
    loop {
        // SAFETY: `fd` is a valid open DRM device FD, `req` is `#[repr(C)]` matching kernel
        // `struct drm_mode_create_blob`, and `entries` remains live for the duration of the ioctl.
        let ret = unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_CREATEPROPBLOB, &mut req) };
        if ret == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
    NonZeroU64::new(u64::from(req.blob_id))
        .ok_or_else(|| io::Error::other("DRM_IOCTL_MODE_CREATEPROPBLOB returned blob_id 0"))
}

/// Per-CRTC gamma LUT upload mechanism.
#[derive(Debug, Clone)]
pub enum GammaMode {
    /// Atomic DRM CRTC `GAMMA_LUT` property blob (`GAMMA_LUT` + `GAMMA_LUT_SIZE`).
    AtomicLut {
        gamma_lut_prop: property::Handle,
        gamma_lut_size: u32,
        active_blob: Option<NonZeroU64>,
    },
    /// Legacy `drmModeCrtcSetGamma` fallback.
    Legacy { gamma_size: u32 },
    /// CRTC does not advertise hardware gamma LUT support.
    Unsupported,
}

impl GammaMode {
    /// Probe `crtc` on `drm`, preferring atomic `GAMMA_LUT` / `GAMMA_LUT_SIZE` properties and
    /// falling back to legacy `crtc.gamma_length()`.
    #[must_use]
    pub fn probe(drm: &DrmDevice, crtc: crtc::Handle, output_name: &str) -> Self {
        if drm.is_atomic()
            && let Ok(props) = drm.get_properties(crtc)
        {
            let mut gamma_lut_prop = None;
            let mut gamma_lut_size = None;
            let (handles, values) = props.as_props_and_values();
            for (&prop_handle, &raw_value) in handles.iter().zip(values.iter()) {
                let Ok(info) = drm.get_property(prop_handle) else {
                    continue;
                };
                match info.name().to_str() {
                    Ok("GAMMA_LUT") if matches!(info.value_type(), property::ValueType::Blob) => {
                        gamma_lut_prop = Some(prop_handle);
                    }
                    Ok("GAMMA_LUT_SIZE")
                        if matches!(
                            info.value_type(),
                            property::ValueType::UnsignedRange(_, _)
                        ) && raw_value > 0 =>
                    {
                        gamma_lut_size = u32::try_from(raw_value).ok();
                    }
                    _ => {}
                }
            }
            if let (Some(gamma_lut_prop), Some(gamma_lut_size)) = (gamma_lut_prop, gamma_lut_size) {
                debug!(
                    output = %output_name,
                    ?crtc,
                    gamma_lut_size,
                    "using atomic GAMMA_LUT property for CRTC gamma control"
                );
                return Self::AtomicLut {
                    gamma_lut_prop,
                    gamma_lut_size,
                    active_blob: None,
                };
            }
        }

        match drm.get_crtc(crtc) {
            Ok(info) if info.gamma_length() > 0 => Self::Legacy {
                gamma_size: info.gamma_length(),
            },
            Ok(_) => Self::Unsupported,
            Err(err) => {
                warn!(
                    "failed to query CRTC gamma_length for '{output_name}' (crtc={crtc:?}): {err}"
                );
                Self::Unsupported
            }
        }
    }

    /// Hardware gamma LUT entry count (`0` if unsupported).
    #[must_use]
    pub const fn gamma_size(&self) -> u32 {
        match self {
            Self::AtomicLut { gamma_lut_size, .. } => *gamma_lut_size,
            Self::Legacy { gamma_size } => *gamma_size,
            Self::Unsupported => 0,
        }
    }

    /// Upload a custom gamma LUT to `crtc`.
    pub fn apply(&mut self, drm: &DrmDevice, crtc: crtc::Handle, lut: &GammaLut) -> io::Result<()> {
        match self {
            Self::AtomicLut {
                gamma_lut_prop,
                gamma_lut_size,
                active_blob,
            } => {
                let expected = *gamma_lut_size as usize;
                if lut.red.len() != expected
                    || lut.green.len() != expected
                    || lut.blue.len() != expected
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "gamma LUT length mismatch: expected {expected}, got ({}, {}, {})",
                            lut.red.len(),
                            lut.green.len(),
                            lut.blue.len()
                        ),
                    ));
                }
                let entries =
                    pack_drm_color_lut(&lut.red, &lut.green, &lut.blue).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "empty or mismatched gamma LUT")
                    })?;
                let blob = create_gamma_lut_blob(drm, &entries)?;
                if let Err(err) = drm.set_property(crtc, *gamma_lut_prop, blob.get()) {
                    if let Err(destroy_err) = drm.destroy_property_blob(blob.get()) {
                        debug!(
                            "failed to destroy unused GAMMA_LUT blob {} after set_property error: {destroy_err}",
                            blob.get()
                        );
                    }
                    return Err(err);
                }
                if let Some(prev) = active_blob.replace(blob)
                    && let Err(err) = drm.destroy_property_blob(prev.get())
                {
                    debug!(
                        "failed to destroy previous GAMMA_LUT blob {}: {err}",
                        prev.get()
                    );
                }
                Ok(())
            }
            Self::Legacy { .. } => drm.set_gamma(crtc, &lut.red, &lut.green, &lut.blue),
            Self::Unsupported => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "CRTC does not support gamma LUT",
            )),
        }
    }

    /// Reset `crtc` to a linear identity gamma ramp (blob ID `0` on atomic `GAMMA_LUT`, or
    /// linear identity ramp via `set_gamma` on legacy DRM).
    pub fn reset_to_identity(&mut self, drm: &DrmDevice, crtc: crtc::Handle) -> io::Result<()> {
        match self {
            Self::AtomicLut {
                gamma_lut_prop,
                active_blob,
                ..
            } => {
                drm.set_property(crtc, *gamma_lut_prop, 0)?;
                if let Some(prev) = active_blob.take()
                    && let Err(err) = drm.destroy_property_blob(prev.get())
                {
                    debug!(
                        "failed to destroy previous GAMMA_LUT blob {} on identity reset: {err}",
                        prev.get()
                    );
                }
                Ok(())
            }
            Self::Legacy { gamma_size } => {
                let lut = GammaLut::identity(*gamma_size);
                drm.set_gamma(crtc, &lut.red, &lut.green, &lut.blue)
            }
            Self::Unsupported => Ok(()),
        }
    }

    /// Destroy any kernel property blob owned by this surface (called on surface teardown).
    pub fn destroy_active_blob(&mut self, drm: &DrmDevice) {
        if let Self::AtomicLut { active_blob, .. } = self
            && let Some(blob) = active_blob.take()
            && let Err(err) = drm.destroy_property_blob(blob.get())
        {
            debug!(
                "failed to destroy GAMMA_LUT blob {} on surface teardown: {err}",
                blob.get()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drm_gamma_ioctl_structs_and_request_code_match_linux_abi() {
        assert_eq!(size_of::<DrmColorLut>(), 8);
        assert_eq!(size_of::<DrmModeCreateBlob>(), 16);
        assert_eq!(DRM_IOCTL_MODE_CREATEPROPBLOB, 0xC010_64BDu32 as libc::Ioctl);
    }

    #[test]
    fn drm_color_lut_packing_and_identity_ramp_are_exact_and_zero_safe() {
        // Zero-size identity is empty and never panics.
        assert!(identity_drm_color_lut(0).is_empty());

        // Single-entry identity maps to full scale (u16::MAX) with reserved = 0.
        assert_eq!(
            identity_drm_color_lut(1),
            vec![DrmColorLut {
                red: u16::MAX,
                green: u16::MAX,
                blue: u16::MAX,
                reserved: 0,
            }]
        );

        // 256-entry identity spans 0..=u16::MAX monotonically with reserved = 0.
        let ramp = identity_drm_color_lut(256);
        assert_eq!(ramp.len(), 256);
        assert_eq!(
            ramp[0],
            DrmColorLut {
                red: 0,
                green: 0,
                blue: 0,
                reserved: 0,
            }
        );
        assert_eq!(
            ramp[255],
            DrmColorLut {
                red: u16::MAX,
                green: u16::MAX,
                blue: u16::MAX,
                reserved: 0,
            }
        );
        for window in ramp.windows(2) {
            assert!(window[0].red < window[1].red);
            assert_eq!(window[0].red, window[0].green);
            assert_eq!(window[0].green, window[0].blue);
            assert_eq!(window[0].reserved, 0);
        }

        // Custom per-channel packing preserves exact channel values and rejects empty/mismatched.
        let packed = pack_drm_color_lut(&[100, 200], &[300, 400], &[500, 600]).unwrap();
        assert_eq!(
            packed,
            vec![
                DrmColorLut {
                    red: 100,
                    green: 300,
                    blue: 500,
                    reserved: 0,
                },
                DrmColorLut {
                    red: 200,
                    green: 400,
                    blue: 600,
                    reserved: 0,
                },
            ]
        );
        assert_eq!(pack_drm_color_lut(&[], &[], &[]), None);
        assert_eq!(pack_drm_color_lut(&[1, 2], &[1], &[1, 2]), None);
        assert_eq!(pack_drm_color_lut(&[1, 2], &[1, 2], &[1]), None);
    }
}
