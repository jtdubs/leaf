//! DRM connector scanning, CRTC backtracking allocation, mode matching, multi-GPU
//! name disambiguation, and unit tests.

use std::collections::{HashMap, HashSet};

use smithay::backend::drm::DrmDevice;
use smithay::output::{PhysicalProperties, Subpixel};
use smithay::reexports::drm::control::{
    Device as ControlDevice, Mode as DrmMode, ModeFlags, ModeTypeFlags, connector, crtc, property,
};
use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1;
use tracing::{info, warn};

use crate::backend::output_config::ConnectorMode;

use super::edid::{self, EdidInfo};

/// Resolved DRM connector `"content type"` enum property handle and variant values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectorContentTypeProp {
    pub property: property::Handle,
    pub no_data: Option<u64>,
    pub graphics: Option<u64>,
    pub photo: Option<u64>,
    pub cinema: Option<u64>,
    pub game: Option<u64>,
}

impl ConnectorContentTypeProp {
    /// Map a `wp_content_type_v1::Type` onto the connector's supported DRM enum value.
    #[must_use]
    pub const fn value_for(&self, content_type: wp_content_type_v1::Type) -> Option<u64> {
        match content_type {
            wp_content_type_v1::Type::Game => match self.game {
                Some(v) => Some(v),
                None => self.no_data,
            },
            wp_content_type_v1::Type::Video => match self.cinema {
                Some(v) => Some(v),
                None => self.no_data,
            },
            wp_content_type_v1::Type::Photo => match self.photo {
                Some(v) => Some(v),
                None => self.no_data,
            },
            wp_content_type_v1::Type::None | _ => match self.no_data {
                Some(v) => Some(v),
                None => self.graphics,
            },
        }
    }
}

/// Metadata for a physically connected DRM connector discovered during a scan.
#[derive(Debug, Clone)]
pub struct ScannedConnector {
    pub handle: connector::Handle,
    pub name: String,
    pub modes: Vec<(ConnectorMode, DrmMode)>,
    pub physical_properties: PhysicalProperties,
    pub current_crtc: Option<crtc::Handle>,
    pub possible_crtcs: Vec<crtc::Handle>,
    /// Whether the DRM connector advertises `"vrr_capable"` (`1`) at scan time, allowing
    /// disabled connectors to report VRR capability before CRTC/surface creation.
    pub vrr_capable: bool,
    /// Optional DRM connector `"content type"` enum property for `wp_content_type_v1`.
    pub content_type_prop: Option<ConnectorContentTypeProp>,
}

/// Compute a valid distinct CRTC assignment for every connector in `conns` via backtracking.
///
/// Returns `Some(plan)` mapping connector name to its assigned `crtc::Handle`, or `None` if no
/// valid assignment exists.
pub(super) fn can_assign_crtcs(
    conns: &[&ScannedConnector],
) -> Option<HashMap<String, crtc::Handle>> {
    assign_crtcs_with_reserved(conns, &HashSet::new())
}

/// Compute a valid distinct CRTC assignment for `conns` via backtracking while avoiding any CRTCs
/// already occupied in `reserved`. Prefers each connector's `current_crtc` first.
pub(super) fn assign_crtcs_with_reserved(
    conns: &[&ScannedConnector],
    reserved: &HashSet<crtc::Handle>,
) -> Option<HashMap<String, crtc::Handle>> {
    fn search(
        idx: usize,
        conns: &[&ScannedConnector],
        reserved: &HashSet<crtc::Handle>,
        used: &mut Vec<crtc::Handle>,
    ) -> bool {
        if idx == conns.len() {
            return true;
        }
        let conn = conns[idx];
        // Prefer `current_crtc` first (when present and valid), then remaining `possible_crtcs`.
        if let Some(current) = conn.current_crtc
            && conn.possible_crtcs.contains(&current)
            && !reserved.contains(&current)
            && !used.contains(&current)
        {
            used.push(current);
            if search(idx + 1, conns, reserved, used) {
                return true;
            }
            used.pop();
        }
        for &crtc in &conn.possible_crtcs {
            if Some(crtc) == conn.current_crtc {
                continue;
            }
            if !reserved.contains(&crtc) && !used.contains(&crtc) {
                used.push(crtc);
                if search(idx + 1, conns, reserved, used) {
                    return true;
                }
                used.pop();
            }
        }
        false
    }
    let mut used = Vec::with_capacity(conns.len());
    if search(0, conns, reserved, &mut used) {
        let plan = conns
            .iter()
            .zip(used)
            .map(|(conn, crtc)| (conn.name.clone(), crtc))
            .collect();
        Some(plan)
    } else {
        None
    }
}

/// Disambiguate connector names that collide with connectors already exposed by another GPU,
/// appending `-card{node_minor}` cleanly instead of silently overwriting.
///
/// Preserves any EDID-derived `physical_properties.model` while still disambiguating fallback
/// models that matched the raw connector name.
pub(super) fn disambiguate_connectors(
    node_minor: u32,
    scanned: HashMap<String, ScannedConnector>,
    other_gpu_names: &HashSet<String>,
) -> HashMap<String, ScannedConnector> {
    let mut out = HashMap::with_capacity(scanned.len());
    for (raw_name, mut conn) in scanned {
        let final_name = if other_gpu_names.contains(&raw_name) {
            let disambiguated = format!("{raw_name}-card{node_minor}");
            info!(
                "disambiguating duplicate DRM connector '{raw_name}' on card{node_minor} -> '{disambiguated}'"
            );
            if conn.physical_properties.model == raw_name {
                conn.physical_properties.model = disambiguated.clone();
            }
            conn.name = disambiguated.clone();
            disambiguated
        } else {
            raw_name
        };
        out.insert(final_name, conn);
    }
    out
}

/// Read the DRM connector's `"EDID"` blob, `"vrr_capable"`, and `"content type"` properties.
fn read_connector_properties(
    drm: &DrmDevice,
    conn_handle: connector::Handle,
) -> (Option<EdidInfo>, bool, Option<ConnectorContentTypeProp>) {
    let Ok(props) = drm.get_properties(conn_handle) else {
        return (None, false, None);
    };
    let mut edid_info = None;
    let mut vrr_capable = false;
    let mut content_type_prop = None;
    for (&prop_handle, &raw_value) in props
        .as_props_and_values()
        .0
        .iter()
        .zip(props.as_props_and_values().1.iter())
    {
        let Ok(prop_info) = drm.get_property(prop_handle) else {
            continue;
        };
        match prop_info.name().to_str() {
            Ok("EDID") if raw_value != 0 => {
                if let Ok(blob) = drm.get_property_blob(raw_value) {
                    edid_info = edid::parse_edid(&blob);
                }
            }
            Ok("vrr_capable") => {
                vrr_capable = raw_value != 0;
            }
            Ok("content type") => {
                if let property::ValueType::Enum(values) = prop_info.value_type() {
                    let mut parsed = ConnectorContentTypeProp {
                        property: prop_handle,
                        no_data: None,
                        graphics: None,
                        photo: None,
                        cinema: None,
                        game: None,
                    };
                    for item in values.values().1 {
                        match item.name().to_str() {
                            Ok("No Data") => parsed.no_data = Some(item.value()),
                            Ok("Graphics") => parsed.graphics = Some(item.value()),
                            Ok("Photo") => parsed.photo = Some(item.value()),
                            Ok("Cinema") => parsed.cinema = Some(item.value()),
                            Ok("Game") => parsed.game = Some(item.value()),
                            _ => {}
                        }
                    }
                    content_type_prop = Some(parsed);
                }
            }
            _ => {}
        }
    }
    (edid_info, vrr_capable, content_type_prop)
}

/// Scan all connectors on `drm` and return metadata for every physically connected output.
pub(super) fn scan_connectors(drm: &DrmDevice) -> HashMap<String, ScannedConnector> {
    let mut result = HashMap::new();
    let Ok(res) = drm.resource_handles() else {
        warn!("failed to query DRM resource handles");
        return result;
    };

    for &conn_handle in res.connectors() {
        let Ok(info) = drm.get_connector(conn_handle, true) else {
            continue;
        };
        if info.state() != connector::State::Connected {
            continue;
        }

        let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
        let modes: Vec<(ConnectorMode, DrmMode)> = info
            .modes()
            .iter()
            .copied()
            .map(|m| (drm_mode_to_connector_mode(m), m))
            .collect();

        let current_crtc = info
            .current_encoder()
            .and_then(|enc| drm.get_encoder(enc).ok())
            .and_then(|enc| enc.crtc());

        let mut possible_crtcs: Vec<crtc::Handle> = Vec::new();
        for &enc_handle in info.encoders() {
            if let Ok(enc) = drm.get_encoder(enc_handle) {
                for crtc_handle in res.filter_crtcs(enc.possible_crtcs()) {
                    if !possible_crtcs.contains(&crtc_handle) {
                        possible_crtcs.push(crtc_handle);
                    }
                }
            }
        }

        let (edid_info, vrr_capable, content_type_prop) =
            read_connector_properties(drm, conn_handle);
        let (make, model, serial_number) = match edid_info {
            Some(edid) => (
                edid.make.unwrap_or_else(|| "Unknown".into()),
                edid.model.unwrap_or_else(|| name.clone()),
                edid.serial_number.unwrap_or_else(|| "Unknown".into()),
            ),
            None => ("Unknown".into(), name.clone(), "Unknown".into()),
        };

        let (phys_w, phys_h) = info.size().unwrap_or((0, 0));
        let physical_properties = PhysicalProperties {
            size: (phys_w as i32, phys_h as i32).into(),
            subpixel: map_drm_subpixel(info.subpixel()),
            make,
            model,
            serial_number,
        };

        result.insert(
            name.clone(),
            ScannedConnector {
                handle: conn_handle,
                name,
                modes,
                physical_properties,
                current_crtc,
                possible_crtcs,
                vrr_capable,
                content_type_prop,
            },
        );
    }

    result
}

/// Pick a free CRTC for `conn`, preferring the connector's current CRTC if available.
pub(super) fn select_free_crtc<V>(
    conn: &ScannedConnector,
    active_surfaces: &HashMap<crtc::Handle, V>,
) -> Option<crtc::Handle> {
    if let Some(current) = conn.current_crtc
        && !active_surfaces.contains_key(&current)
    {
        return Some(current);
    }
    conn.possible_crtcs
        .iter()
        .copied()
        .find(|crtc| !active_surfaces.contains_key(crtc))
}

/// Convert a DRM kernel [`DrmMode`] into a [`ConnectorMode`] with precise
/// millihertz refresh rate calculation.
#[must_use]
pub fn drm_mode_to_connector_mode(mode: DrmMode) -> ConnectorMode {
    let (w, h) = mode.size();
    let refresh_mhz = compute_mode_refresh_mhz(mode);
    let preferred = mode.mode_type().contains(ModeTypeFlags::PREFERRED);
    ConnectorMode {
        width: i32::from(w),
        height: i32::from(h),
        refresh_mhz,
        preferred,
    }
}

/// Calculate precise refresh rate in millihertz from a DRM mode's pixel clock and timings.
fn compute_mode_refresh_mhz(mode: DrmMode) -> i32 {
    compute_mode_refresh_mhz_from_timings(
        mode.clock(),
        mode.hsync().2,
        mode.vsync().2,
        mode.vrefresh(),
        mode.flags(),
    )
}

fn compute_mode_refresh_mhz_from_timings(
    clock_khz: u32,
    htotal: u16,
    vtotal: u16,
    vrefresh: u32,
    flags: ModeFlags,
) -> i32 {
    let htotal = u64::from(htotal);
    let vtotal = u64::from(vtotal);
    let clock_khz = u64::from(clock_khz);
    if htotal == 0 || vtotal == 0 || clock_khz == 0 {
        return (vrefresh as i32).saturating_mul(1000).max(1);
    }

    // clock is in kHz; multiplying by 1_000_000 gives mHz before dividing by htotal * vtotal.
    let mut refresh = (clock_khz * 1_000_000) / (htotal * vtotal);
    if flags.contains(ModeFlags::INTERLACE) {
        refresh *= 2;
    }
    if flags.contains(ModeFlags::DBLSCAN) {
        refresh /= 2;
    }
    (refresh as i32).max(1)
}

/// Find the exact mode payload corresponding to a reconciled [`ConnectorMode`], falling back to
/// the first mode matching width and height if no exact refresh match exists.
pub(super) fn find_matching_drm_mode<M: Copy>(
    modes: &[(ConnectorMode, M)],
    target: ConnectorMode,
) -> Option<M> {
    modes
        .iter()
        .find(|(cm, _)| {
            cm.width == target.width
                && cm.height == target.height
                && cm.refresh_mhz == target.refresh_mhz
        })
        .or_else(|| {
            modes
                .iter()
                .find(|(cm, _)| cm.width == target.width && cm.height == target.height)
        })
        .map(|(_, drm_mode)| *drm_mode)
}

fn map_drm_subpixel(subpixel: connector::SubPixel) -> Subpixel {
    match subpixel {
        connector::SubPixel::HorizontalRgb => Subpixel::HorizontalRgb,
        connector::SubPixel::HorizontalBgr => Subpixel::HorizontalBgr,
        connector::SubPixel::VerticalRgb => Subpixel::VerticalRgb,
        connector::SubPixel::VerticalBgr => Subpixel::VerticalBgr,
        connector::SubPixel::None => Subpixel::None,
        _ => Subpixel::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    fn crtc_handle(id: u32) -> crtc::Handle {
        crtc::Handle::from(NonZeroU32::new(id).unwrap())
    }

    fn connector_handle(id: u32) -> connector::Handle {
        connector::Handle::from(NonZeroU32::new(id).unwrap())
    }

    fn make_scanned_connector(
        id: u32,
        name: &str,
        current_crtc: Option<u32>,
        possible_crtcs: &[u32],
    ) -> ScannedConnector {
        ScannedConnector {
            handle: connector_handle(id),
            name: name.to_string(),
            modes: Vec::new(),
            physical_properties: PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Test".into(),
                model: name.to_string(),
                serial_number: "0".into(),
            },
            current_crtc: current_crtc.map(crtc_handle),
            possible_crtcs: possible_crtcs.iter().copied().map(crtc_handle).collect(),
            vrr_capable: false,
            content_type_prop: None,
        }
    }

    #[test]
    fn can_assign_crtcs_backtracks_when_greedy_order_conflicts() {
        // Connector A prefers CRTC 1 (and can use 1 or 2).
        // Connector B can ONLY use CRTC 1.
        // Greedy assignment gives CRTC 1 to A and fails B; backtracking gives A=2, B=1.
        let conn_a = make_scanned_connector(1, "DP-1", Some(1), &[1, 2]);
        let conn_b = make_scanned_connector(2, "HDMI-A-1", None, &[1]);

        let plan = can_assign_crtcs(&[&conn_a, &conn_b]).expect("backtracking must succeed");
        assert_eq!(plan.get("DP-1"), Some(&crtc_handle(2)));
        assert_eq!(plan.get("HDMI-A-1"), Some(&crtc_handle(1)));

        // Three connectors sharing only two CRTCs is unsatisfiable.
        let conn_c = make_scanned_connector(3, "DP-2", None, &[1, 2]);
        assert!(can_assign_crtcs(&[&conn_a, &conn_b, &conn_c]).is_none());
    }

    #[test]
    fn assign_crtcs_with_reserved_skips_occupied_crtcs() {
        let conn_a = make_scanned_connector(1, "DP-1", Some(1), &[1, 2]);
        let conn_b = make_scanned_connector(2, "DP-2", None, &[2, 3]);
        let reserved: HashSet<crtc::Handle> = [crtc_handle(1)].into_iter().collect();

        let plan =
            assign_crtcs_with_reserved(&[&conn_a, &conn_b], &reserved).expect("plan must succeed");
        assert_eq!(plan.get("DP-1"), Some(&crtc_handle(2)));
        assert_eq!(plan.get("DP-2"), Some(&crtc_handle(3)));
    }

    #[test]
    fn select_free_crtc_prefers_current_then_falls_back() {
        let conn = make_scanned_connector(1, "DP-1", Some(2), &[1, 2, 3]);

        // Empty active set -> chooses current_crtc (2).
        let mut active: HashMap<crtc::Handle, ()> = HashMap::new();
        assert_eq!(select_free_crtc(&conn, &active), Some(crtc_handle(2)));

        // When current_crtc (2) is busy -> falls back to first free possible_crtc (1).
        active.insert(crtc_handle(2), ());
        assert_eq!(select_free_crtc(&conn, &active), Some(crtc_handle(1)));

        // When all possible_crtcs are busy -> returns None.
        active.insert(crtc_handle(1), ());
        active.insert(crtc_handle(3), ());
        assert_eq!(select_free_crtc(&conn, &active), None);
    }

    #[test]
    fn compute_mode_refresh_mhz_handles_normal_zero_total_interlace_and_dblscan() {
        // Standard 1920x1080@60Hz: clock=148500 kHz, htotal=2200, vtotal=1125 -> 60_000 mHz.
        assert_eq!(
            compute_mode_refresh_mhz_from_timings(148_500, 2200, 1125, 60, ModeFlags::empty()),
            60_000
        );

        // Zero timing totals fall back to vrefresh * 1000.
        assert_eq!(
            compute_mode_refresh_mhz_from_timings(148_500, 0, 1125, 75, ModeFlags::empty()),
            75_000
        );

        // Zero clock also falls back to vrefresh * 1000 (clamped to >= 1).
        assert_eq!(
            compute_mode_refresh_mhz_from_timings(0, 2200, 1125, 0, ModeFlags::empty()),
            1
        );

        // INTERLACE doubles field rate.
        assert_eq!(
            compute_mode_refresh_mhz_from_timings(74_250, 2200, 1125, 60, ModeFlags::INTERLACE),
            60_000
        );

        // DBLSCAN halves refresh rate.
        assert_eq!(
            compute_mode_refresh_mhz_from_timings(148_500, 2200, 1125, 30, ModeFlags::DBLSCAN),
            30_000
        );
    }

    #[test]
    fn find_matching_drm_mode_prefers_exact_refresh_then_resolution_fallback() {
        let cm60 = ConnectorMode {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            preferred: true,
        };
        let cm120 = ConnectorMode {
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            preferred: false,
        };
        let modes = vec![(cm60, 60u32), (cm120, 120u32)];

        // Exact width+height+refresh match selects 120 Hz.
        let exact = ConnectorMode {
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            preferred: false,
        };
        assert_eq!(find_matching_drm_mode(&modes, exact), Some(120));

        // Non-matching refresh falls back to first mode with matching resolution (60 Hz).
        let fallback = ConnectorMode {
            width: 1920,
            height: 1080,
            refresh_mhz: 144_000,
            preferred: false,
        };
        assert_eq!(find_matching_drm_mode(&modes, fallback), Some(60));

        // Unmatched resolution returns None.
        let missing = ConnectorMode {
            width: 3840,
            height: 2160,
            refresh_mhz: 60_000,
            preferred: false,
        };
        assert_eq!(find_matching_drm_mode(&modes, missing), None);
    }

    #[test]
    fn map_drm_subpixel_maps_all_variants() {
        assert_eq!(
            map_drm_subpixel(connector::SubPixel::HorizontalRgb),
            Subpixel::HorizontalRgb
        );
        assert_eq!(
            map_drm_subpixel(connector::SubPixel::HorizontalBgr),
            Subpixel::HorizontalBgr
        );
        assert_eq!(
            map_drm_subpixel(connector::SubPixel::VerticalRgb),
            Subpixel::VerticalRgb
        );
        assert_eq!(
            map_drm_subpixel(connector::SubPixel::VerticalBgr),
            Subpixel::VerticalBgr
        );
        assert_eq!(map_drm_subpixel(connector::SubPixel::None), Subpixel::None);
        assert_eq!(
            map_drm_subpixel(connector::SubPixel::Unknown),
            Subpixel::Unknown
        );
    }

    #[test]
    fn disambiguate_connectors_suffixes_only_colliding_names() {
        let mut scanned = HashMap::new();
        scanned.insert(
            "DP-1".to_string(),
            make_scanned_connector(1, "DP-1", None, &[1]),
        );
        scanned.insert(
            "HDMI-A-1".to_string(),
            make_scanned_connector(2, "HDMI-A-1", None, &[2]),
        );
        let other_names: HashSet<String> = ["DP-1".to_string()].into_iter().collect();

        let result = disambiguate_connectors(1, scanned, &other_names);
        assert!(result.contains_key("DP-1-card1"));
        assert_eq!(result["DP-1-card1"].name, "DP-1-card1");
        assert!(result.contains_key("HDMI-A-1"));
        assert_eq!(result["HDMI-A-1"].name, "HDMI-A-1");
        assert!(!result.contains_key("DP-1"));
    }

    #[test]
    fn disambiguate_connectors_preserves_edid_model_and_updates_fallback_model() {
        let mut with_edid = make_scanned_connector(1, "DP-1", None, &[1]);
        with_edid.physical_properties.make = "DEL".into();
        with_edid.physical_properties.model = "DELL U2723QE".into();
        with_edid.physical_properties.serial_number = "CN0ABC12345".into();

        // Fallback model equals raw connector name ("DP-2").
        let without_edid = make_scanned_connector(2, "DP-2", None, &[2]);

        let mut scanned = HashMap::new();
        scanned.insert("DP-1".to_string(), with_edid);
        scanned.insert("DP-2".to_string(), without_edid);

        let other_names: HashSet<String> = ["DP-1".to_string(), "DP-2".to_string()]
            .into_iter()
            .collect();

        let result = disambiguate_connectors(1, scanned, &other_names);
        assert_eq!(result["DP-1-card1"].name, "DP-1-card1");
        assert_eq!(
            result["DP-1-card1"].physical_properties.model, "DELL U2723QE",
            "EDID-derived model must be preserved on multi-GPU disambiguation"
        );
        assert_eq!(result["DP-1-card1"].physical_properties.make, "DEL");
        assert_eq!(
            result["DP-1-card1"].physical_properties.serial_number,
            "CN0ABC12345"
        );

        assert_eq!(result["DP-2-card1"].name, "DP-2-card1");
        assert_eq!(
            result["DP-2-card1"].physical_properties.model, "DP-2-card1",
            "fallback connector-name model must be disambiguated alongside connector name"
        );
    }
}
