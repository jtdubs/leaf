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

use crate::backend::output_config::{self, ConnectorMode};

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
    /// Whether the DRM connector advertises `"non-desktop"` (non-zero), marking it as a
    /// VR headset / HMD excluded from desktop output management and eligible for DRM leasing.
    pub non_desktop: bool,
}

/// Result of diffing the currently advertised DRM lease connectors against a fresh scan.
#[derive(Debug, Clone)]
pub struct LeasableConnectorDiff {
    /// Newly discovered `non-desktop` connectors not yet present in `advertised`, sorted by
    /// connector name for deterministic advertisement order.
    pub added: Vec<ScannedConnector>,
    /// Previously advertised connector handles that are no longer connected as `non-desktop`,
    /// sorted by raw handle value for determinism.
    pub removed: Vec<connector::Handle>,
}

/// Format a human-readable `wp_drm_lease_connector_v1` description from EDID `make`/`model`,
/// ignoring `"Unknown"` or empty metadata and falling back to `conn.name`.
#[must_use]
pub fn format_lease_connector_description(conn: &ScannedConnector) -> String {
    let make = output_config::non_empty_metadata(&conn.physical_properties.make);
    let model = output_config::non_empty_metadata(&conn.physical_properties.model);
    match (make, model) {
        (Some(make), Some(model)) => format!("{make} {model}"),
        (Some(make), None) => make.to_string(),
        (None, Some(model)) => model.to_string(),
        (None, None) => conn.name.clone(),
    }
}

/// Compute newly added `non-desktop` connectors and removed handles relative to the set of
/// connector handles currently advertised via `wp_drm_lease_device_v1`.
#[must_use]
pub fn diff_leasable_connectors(
    advertised: &HashSet<connector::Handle>,
    scanned: &HashMap<String, ScannedConnector>,
) -> LeasableConnectorDiff {
    let mut current_non_desktop: HashSet<connector::Handle> = HashSet::new();
    let mut added: Vec<ScannedConnector> = Vec::new();

    for conn in scanned.values() {
        if !conn.non_desktop {
            continue;
        }
        current_non_desktop.insert(conn.handle);
        if !advertised.contains(&conn.handle) {
            added.push(conn.clone());
        }
    }
    added.sort_by(|a, b| a.name.cmp(&b.name));

    let mut removed: Vec<connector::Handle> = advertised
        .iter()
        .copied()
        .filter(|handle| !current_non_desktop.contains(handle))
        .collect();
    removed.sort_by_key(|handle| u32::from(*handle));

    LeasableConnectorDiff { added, removed }
}

/// Plan a distinct free CRTC for every requested `non-desktop` connector via backtracking,
/// avoiding CRTCs occupied by active desktop outputs or existing DRM leases.
///
/// Returns `None` if `requested` is empty, contains duplicate connector handles, references an
/// unknown/disconnected/desktop connector, or has no satisfiable CRTC assignment.
#[must_use]
pub fn plan_lease_crtc_assignment(
    requested: &[connector::Handle],
    scanned: &HashMap<String, ScannedConnector>,
    desktop_crtcs: &HashSet<crtc::Handle>,
    leased_crtcs: &HashSet<crtc::Handle>,
) -> Option<Vec<(connector::Handle, crtc::Handle)>> {
    if requested.is_empty() {
        return None;
    }

    let mut seen: HashSet<connector::Handle> = HashSet::with_capacity(requested.len());
    let mut conns: Vec<&ScannedConnector> = Vec::with_capacity(requested.len());
    for &handle in requested {
        if !seen.insert(handle) {
            return None;
        }
        let conn = scanned.values().find(|c| c.handle == handle)?;
        if !conn.non_desktop {
            return None;
        }
        conns.push(conn);
    }

    let mut reserved: HashSet<crtc::Handle> =
        HashSet::with_capacity(desktop_crtcs.len() + leased_crtcs.len());
    reserved.extend(desktop_crtcs.iter().copied());
    reserved.extend(leased_crtcs.iter().copied());

    let plan = assign_crtcs_with_reserved(&conns, &reserved)?;
    let mut assignments = Vec::with_capacity(conns.len());
    for conn in conns {
        let crtc = *plan.get(&conn.name)?;
        assignments.push((conn.handle, crtc));
    }
    Some(assignments)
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

/// Parsed DRM connector properties read at scan time.
#[derive(Default)]
struct ConnectorProperties {
    edid_info: Option<EdidInfo>,
    vrr_capable: bool,
    content_type_prop: Option<ConnectorContentTypeProp>,
    non_desktop: bool,
}

/// Read the DRM connector's `"EDID"` blob, `"vrr_capable"`, `"content type"`, and
/// `"non-desktop"` properties.
fn read_connector_properties(
    drm: &DrmDevice,
    conn_handle: connector::Handle,
) -> ConnectorProperties {
    let Ok(props) = drm.get_properties(conn_handle) else {
        return ConnectorProperties::default();
    };
    let mut parsed_props = ConnectorProperties::default();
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
                    parsed_props.edid_info = edid::parse_edid(&blob);
                }
            }
            Ok("vrr_capable") => {
                parsed_props.vrr_capable = raw_value != 0;
            }
            Ok("non-desktop") => {
                parsed_props.non_desktop = raw_value != 0;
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
                    parsed_props.content_type_prop = Some(parsed);
                }
            }
            _ => {}
        }
    }
    parsed_props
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

        let ConnectorProperties {
            edid_info,
            vrr_capable,
            content_type_prop,
            non_desktop,
        } = read_connector_properties(drm, conn_handle);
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
                non_desktop,
            },
        );
    }

    result
}

/// Pick a free CRTC for `conn`, preferring the connector's current CRTC if available and not
/// present in `reserved` (active desktop surfaces or leased CRTCs).
pub(super) fn select_free_crtc(
    conn: &ScannedConnector,
    reserved: &HashSet<crtc::Handle>,
) -> Option<crtc::Handle> {
    if let Some(current) = conn.current_crtc
        && conn.possible_crtcs.contains(&current)
        && !reserved.contains(&current)
    {
        return Some(current);
    }
    conn.possible_crtcs
        .iter()
        .copied()
        .find(|crtc| !reserved.contains(crtc))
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
            non_desktop: false,
        }
    }

    fn make_non_desktop_connector(
        id: u32,
        name: &str,
        current_crtc: Option<u32>,
        possible_crtcs: &[u32],
    ) -> ScannedConnector {
        let mut conn = make_scanned_connector(id, name, current_crtc, possible_crtcs);
        conn.non_desktop = true;
        conn
    }

    #[test]
    fn assign_crtcs_with_reserved_backtracks_when_greedy_order_conflicts() {
        // Connector A prefers CRTC 1 (and can use 1 or 2).
        // Connector B can ONLY use CRTC 1.
        // Greedy assignment gives CRTC 1 to A and fails B; backtracking gives A=2, B=1.
        let conn_a = make_scanned_connector(1, "DP-1", Some(1), &[1, 2]);
        let conn_b = make_scanned_connector(2, "HDMI-A-1", None, &[1]);
        let empty = HashSet::new();

        let plan = assign_crtcs_with_reserved(&[&conn_a, &conn_b], &empty)
            .expect("backtracking must succeed");
        assert_eq!(plan.get("DP-1"), Some(&crtc_handle(2)));
        assert_eq!(plan.get("HDMI-A-1"), Some(&crtc_handle(1)));

        // Three connectors sharing only two CRTCs is unsatisfiable.
        let conn_c = make_scanned_connector(3, "DP-2", None, &[1, 2]);
        assert!(assign_crtcs_with_reserved(&[&conn_a, &conn_b, &conn_c], &empty).is_none());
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

        // Empty reserved set -> chooses current_crtc (2).
        let mut reserved: HashSet<crtc::Handle> = HashSet::new();
        assert_eq!(select_free_crtc(&conn, &reserved), Some(crtc_handle(2)));

        // When current_crtc (2) is busy (desktop or leased) -> falls back to first free possible_crtc (1).
        reserved.insert(crtc_handle(2));
        assert_eq!(select_free_crtc(&conn, &reserved), Some(crtc_handle(1)));

        // When all possible_crtcs are busy -> returns None.
        reserved.insert(crtc_handle(1));
        reserved.insert(crtc_handle(3));
        assert_eq!(select_free_crtc(&conn, &reserved), None);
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

    #[test]
    fn non_desktop_connectors_partition_cleanly_from_desktop_outputs() {
        let desktop = make_scanned_connector(1, "DP-1", Some(1), &[1, 2]);
        let hmd = make_non_desktop_connector(2, "DP-2", None, &[1, 2]);

        let mut scanned = HashMap::new();
        scanned.insert(desktop.name.clone(), desktop);
        scanned.insert(hmd.name.clone(), hmd);

        let desktop_names: Vec<&str> = scanned
            .values()
            .filter(|c| !c.non_desktop)
            .map(|c| c.name.as_str())
            .collect();
        let leasable_names: Vec<&str> = scanned
            .values()
            .filter(|c| c.non_desktop)
            .map(|c| c.name.as_str())
            .collect();

        assert_eq!(desktop_names, vec!["DP-1"]);
        assert_eq!(leasable_names, vec!["DP-2"]);
    }

    #[test]
    fn format_lease_connector_description_handles_make_model_and_fallbacks() {
        // Both make and model present.
        let mut conn = make_non_desktop_connector(1, "DP-3", None, &[1]);
        conn.physical_properties.make = "VLV".into();
        conn.physical_properties.model = "Index HMD".into();
        assert_eq!(format_lease_connector_description(&conn), "VLV Index HMD");

        // Model only ("Unknown" make ignored).
        conn.physical_properties.make = "Unknown".into();
        conn.physical_properties.model = "Beyond".into();
        assert_eq!(format_lease_connector_description(&conn), "Beyond");

        // Make only (empty / "Unknown" model ignored).
        conn.physical_properties.make = "HTC".into();
        conn.physical_properties.model = "Unknown".into();
        assert_eq!(format_lease_connector_description(&conn), "HTC");

        conn.physical_properties.model = "   ".into();
        assert_eq!(format_lease_connector_description(&conn), "HTC");

        // Both "Unknown" or empty -> falls back to connector name.
        conn.physical_properties.make = "Unknown".into();
        conn.physical_properties.model = "Unknown".into();
        assert_eq!(format_lease_connector_description(&conn), "DP-3");

        conn.physical_properties.make = String::new();
        conn.physical_properties.model = String::new();
        assert_eq!(format_lease_connector_description(&conn), "DP-3");
    }

    #[test]
    fn diff_leasable_connectors_tracks_adds_removes_unchanged_and_ignores_desktop() {
        let mut scanned = HashMap::new();
        scanned.insert(
            "DP-1".into(),
            make_scanned_connector(1, "DP-1", Some(1), &[1, 2]),
        );
        scanned.insert(
            "DP-2".into(),
            make_non_desktop_connector(2, "DP-2", None, &[1, 2]),
        );
        scanned.insert(
            "HDMI-A-1".into(),
            make_non_desktop_connector(3, "HDMI-A-1", None, &[2, 3]),
        );

        // Initial advertisement: DP-2 already advertised, handle 4 was unplugged, HDMI-A-1 is new.
        // DP-1 is a desktop monitor and must be ignored.
        let advertised: HashSet<connector::Handle> = [connector_handle(2), connector_handle(4)]
            .into_iter()
            .collect();

        let diff = diff_leasable_connectors(&advertised, &scanned);
        assert_eq!(diff.added.len(), 1);
        assert_eq!(diff.added[0].handle, connector_handle(3));
        assert_eq!(diff.added[0].name, "HDMI-A-1");
        assert_eq!(diff.removed, vec![connector_handle(4)]);

        // Unchanged state produces empty diff.
        let advertised_all: HashSet<connector::Handle> = [connector_handle(2), connector_handle(3)]
            .into_iter()
            .collect();
        let steady = diff_leasable_connectors(&advertised_all, &scanned);
        assert!(steady.added.is_empty());
        assert!(steady.removed.is_empty());

        // If a previously advertised connector flips to desktop, it is reported as removed.
        scanned.get_mut("DP-2").unwrap().non_desktop = false;
        let flipped = diff_leasable_connectors(&advertised_all, &scanned);
        assert!(flipped.added.is_empty());
        assert_eq!(flipped.removed, vec![connector_handle(2)]);
    }

    #[test]
    fn plan_lease_crtc_assignment_rejects_invalid_and_conflicting_requests() {
        let mut scanned = HashMap::new();
        scanned.insert(
            "DP-1".into(),
            make_scanned_connector(1, "DP-1", Some(1), &[1, 2]),
        );
        scanned.insert(
            "DP-2".into(),
            make_non_desktop_connector(2, "DP-2", Some(1), &[1, 2]),
        );
        scanned.insert(
            "DP-3".into(),
            make_non_desktop_connector(3, "DP-3", None, &[1]),
        );

        let empty: HashSet<crtc::Handle> = HashSet::new();

        // Empty request rejected.
        assert!(plan_lease_crtc_assignment(&[], &scanned, &empty, &empty).is_none());

        // Duplicate connector handle rejected.
        assert!(
            plan_lease_crtc_assignment(
                &[connector_handle(2), connector_handle(2)],
                &scanned,
                &empty,
                &empty,
            )
            .is_none()
        );

        // Desktop connector rejected.
        assert!(
            plan_lease_crtc_assignment(&[connector_handle(1)], &scanned, &empty, &empty).is_none()
        );

        // Unknown / disconnected connector rejected.
        assert!(
            plan_lease_crtc_assignment(&[connector_handle(99)], &scanned, &empty, &empty).is_none()
        );

        // Conflict with active desktop CRTC rejected when no alternate CRTC exists.
        let desktop_crtcs: HashSet<crtc::Handle> = [crtc_handle(1)].into_iter().collect();
        assert!(
            plan_lease_crtc_assignment(&[connector_handle(3)], &scanned, &desktop_crtcs, &empty)
                .is_none()
        );

        // Conflict with already-leased CRTC rejected when all possible CRTCs are occupied.
        let leased_crtcs: HashSet<crtc::Handle> = [crtc_handle(2)].into_iter().collect();
        assert!(
            plan_lease_crtc_assignment(
                &[connector_handle(2)],
                &scanned,
                &desktop_crtcs,
                &leased_crtcs,
            )
            .is_none()
        );

        // Single connector avoids desktop CRTC 1 and takes free CRTC 2.
        let single =
            plan_lease_crtc_assignment(&[connector_handle(2)], &scanned, &desktop_crtcs, &empty)
                .expect("free CRTC 2 must be assigned");
        assert_eq!(single, vec![(connector_handle(2), crtc_handle(2))]);
    }

    #[test]
    fn plan_lease_crtc_assignment_backtracks_for_multi_connector_requests() {
        // HMD-A prefers CRTC 1 (can use 1 or 2). HMD-B can ONLY use CRTC 1.
        // Backtracking must assign HMD-A -> CRTC 2, HMD-B -> CRTC 1 while avoiding desktop CRTC 3
        // and leased CRTC 4.
        let mut scanned = HashMap::new();
        scanned.insert(
            "DP-2".into(),
            make_non_desktop_connector(2, "DP-2", Some(1), &[1, 2, 3, 4]),
        );
        scanned.insert(
            "DP-3".into(),
            make_non_desktop_connector(3, "DP-3", None, &[1, 3, 4]),
        );

        let desktop_crtcs: HashSet<crtc::Handle> = [crtc_handle(3)].into_iter().collect();
        let leased_crtcs: HashSet<crtc::Handle> = [crtc_handle(4)].into_iter().collect();

        let plan = plan_lease_crtc_assignment(
            &[connector_handle(2), connector_handle(3)],
            &scanned,
            &desktop_crtcs,
            &leased_crtcs,
        )
        .expect("backtracking must find distinct CRTCs");

        assert_eq!(
            plan,
            vec![
                (connector_handle(2), crtc_handle(2)),
                (connector_handle(3), crtc_handle(1)),
            ]
        );
    }
}
