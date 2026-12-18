//! Pure output configuration reconciliation: mode matching, transform mapping,
//! multi-monitor layout positioning, runtime enable/disable overrides, and live reload diffing.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use leaf_config::{OutputConfig, OutputMode, OutputTransform, VrrMode};
use smithay::output::Mode;
use smithay::utils::Transform;

use crate::render::geometry;

/// A single hardware display mode reported by a connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectorMode {
    pub width: i32,
    pub height: i32,
    /// Refresh rate in millihertz (e.g. `60_000` for 60 Hz).
    pub refresh_mhz: i32,
    pub preferred: bool,
}

impl ConnectorMode {
    /// Convert to a Smithay [`Mode`].
    #[must_use]
    pub fn to_smithay_mode(self) -> Mode {
        Mode {
            size: (self.width.max(1), self.height.max(1)).into(),
            refresh: self.refresh_mhz.max(1),
        }
    }
}

/// Normalize a Smithay `PhysicalProperties` metadata field (`make`, `model`, `serial_number`),
/// filtering out empty strings and the `"Unknown"` placeholder.
#[must_use]
pub fn non_empty_metadata(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty() && trimmed != "Unknown").then_some(trimmed)
}

/// A physically connected or runtime virtual output and its advertised modes + optional EDID metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredOutput {
    pub name: String,
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub modes: Vec<ConnectorMode>,
    pub is_virtual: bool,
}

/// Default refresh rate (mHz) for virtual outputs when a custom mode omits refresh (`0`).
pub const DEFAULT_VIRTUAL_REFRESH_MHZ: i32 = 60_000;

/// Validate and normalize an arbitrary custom mode for a virtual output.
///
/// Accepts any positive dimensions (`width > 0 && height > 0`) and non-negative refresh rate,
/// defaulting `refresh_mhz == 0` to `60_000` mHz (60 Hz).
#[must_use]
pub const fn custom_virtual_mode(
    width: i32,
    height: i32,
    refresh_mhz: i32,
) -> Option<ConnectorMode> {
    if width <= 0 || height <= 0 || refresh_mhz < 0 {
        return None;
    }
    Some(ConnectorMode {
        width,
        height,
        refresh_mhz: if refresh_mhz == 0 {
            DEFAULT_VIRTUAL_REFRESH_MHZ
        } else {
            refresh_mhz
        },
        preferred: false,
    })
}

/// Fully resolved output configuration ready to be applied to a backend CRTC and `LeafState`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedOutput {
    pub name: String,
    /// Matched `output-device` friendly name (e.g. `"desk-oled"`), if configured.
    pub device_name: Option<String>,
    pub enabled: bool,
    pub mode: ConnectorMode,
    pub scale: f64,
    pub transform: Transform,
    pub position: (i32, i32),
    pub logical_size: (i32, i32),
    /// When `Some(source_name)`, this output mirrors/clones `source_name` instead of creating
    /// an independent `leaf-core` `Monitor` / viewport or consuming logical layout space.
    pub mirror_of: Option<String>,
    /// Opt-in hardware overlay plane scanout flag resolved from `allow-overlay-scanout`.
    pub allow_overlay_scanout: bool,
}

/// Snapshot of a currently active output's live state, used to diff against a reloaded config.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveOutputSnapshot {
    pub mode: ConnectorMode,
    pub scale: f64,
    pub transform: Transform,
    pub position: (i32, i32),
    pub mirror_of: Option<String>,
    pub allow_overlay_scanout: bool,
}

/// Runtime output override applied dynamically via `zwlr_output_manager_v1` (e.g. `kanshi` /
/// `wdisplays`), taking precedence over static `config.kdl` `output-port` / `output-device`
/// blocks without fighting live config reloads or hotplug.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeOutputOverride {
    pub enabled: bool,
    pub mode: Option<ConnectorMode>,
    pub scale: Option<f64>,
    pub transform: Option<Transform>,
    pub position: Option<(i32, i32)>,
    /// Optional runtime VRR override; `None` preserves `config.kdl`'s `vrr` setting.
    pub vrr: Option<VrrMode>,
}

/// Resolve the effective [`VrrMode`] for a discovered output with precedence:
/// `wlr_overrides.vrr` > matched `output-device` / `output-port` `vrr` > [`VrrMode::Off`].
#[must_use]
pub fn resolve_output_vrr(
    name: &str,
    make: Option<&str>,
    model: Option<&str>,
    serial: Option<&str>,
    config_outputs: &[OutputConfig],
    wlr_overrides: &HashMap<String, RuntimeOutputOverride>,
) -> VrrMode {
    wlr_overrides
        .get(name)
        .and_then(|o| o.vrr)
        .or_else(|| {
            leaf_config::resolve_output_config(config_outputs, name, make, model, serial, false)
                .map(|o| o.vrr)
        })
        .unwrap_or(VrrMode::Off)
}

/// Resolve the effective [`leaf_config::MaxRenderTime`] for a discovered output, defaulting to
/// [`leaf_config::MaxRenderTime::Auto`].
#[must_use]
pub fn resolve_output_max_render_time(
    name: &str,
    make: Option<&str>,
    model: Option<&str>,
    serial: Option<&str>,
    config_outputs: &[OutputConfig],
) -> leaf_config::MaxRenderTime {
    leaf_config::resolve_output_config(config_outputs, name, make, model, serial, false)
        .and_then(|o| o.max_render_time)
        .unwrap_or(leaf_config::MaxRenderTime::Auto)
}

/// Concrete change required to reconcile live outputs against the target configuration.
#[derive(Debug, Clone, PartialEq)]
pub enum OutputChange {
    Enable(ResolvedOutput),
    Disable { name: String },
    Update(ResolvedOutput),
}

/// Map a declarative [`OutputTransform`] from `leaf-config` to a Smithay [`Transform`].
#[must_use]
pub const fn to_smithay_transform(transform: OutputTransform) -> Transform {
    match transform {
        OutputTransform::Normal => Transform::Normal,
        OutputTransform::Rot90 => Transform::_90,
        OutputTransform::Rot180 => Transform::_180,
        OutputTransform::Rot270 => Transform::_270,
        OutputTransform::Flipped => Transform::Flipped,
        OutputTransform::Flipped90 => Transform::Flipped90,
        OutputTransform::Flipped180 => Transform::Flipped180,
        OutputTransform::Flipped270 => Transform::Flipped270,
    }
}

/// Return the effective physical dimensions `(width, height)` after applying `transform`
/// (swapping width and height for 90° and 270° rotations).
#[must_use]
pub const fn transformed_physical_size(
    physical_size: (i32, i32),
    transform: Transform,
) -> (i32, i32) {
    match transform {
        Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270 => {
            (physical_size.1, physical_size.0)
        }
        Transform::Normal | Transform::_180 | Transform::Flipped | Transform::Flipped180 => {
            physical_size
        }
    }
}

/// Select the best hardware [`ConnectorMode`] matching an optional declarative [`OutputMode`]:
///
/// - `WxH@Hz`: matches exact resolution and picks the mode with the smallest refresh-rate delta
///   (breaking ties by higher refresh rate, then preferred flag).
/// - `WxH`: matches exact resolution and picks the highest refresh rate (breaking ties by
///   preferred flag).
/// - Unmatched resolution or `None`: falls back to the connector's preferred mode, or the first
///   advertised mode if none is marked preferred.
#[must_use]
pub fn select_mode(
    modes: &[ConnectorMode],
    requested: Option<OutputMode>,
) -> Option<ConnectorMode> {
    if modes.is_empty() {
        return None;
    }

    if let Some(req) = requested {
        let matching: Vec<ConnectorMode> = modes
            .iter()
            .copied()
            .filter(|m| {
                m.width > 0
                    && m.height > 0
                    && m.width as u32 == req.width
                    && m.height as u32 == req.height
            })
            .collect();

        if !matching.is_empty() {
            if let Some(hz) = req.refresh_hz {
                let target_mhz = (hz * 1000.0).round() as i32;
                return matching.into_iter().min_by_key(|m| {
                    let delta = (m.refresh_mhz - target_mhz).abs();
                    (delta, Reverse(m.refresh_mhz), !m.preferred)
                });
            }

            return matching
                .into_iter()
                .max_by_key(|m| (m.refresh_mhz, m.preferred));
        }
    }

    modes
        .iter()
        .copied()
        .find(|m| m.preferred)
        .or_else(|| modes.first().copied())
}

/// Reconcile discovered connector outputs against declarative [`OutputConfig`] entries,
/// runtime `zwlr_output_manager_v1` overrides (`wlr_overrides`), runtime
/// `output_enabled_overrides` (`OutputEnable`/`OutputDisable`), and runtime
/// `mirror_overrides` (`OutputMirror`).
///
/// Precedence (highest first):
/// - `enabled`: `enabled_overrides` > `wlr_overrides` > `config.kdl` > `true`
/// - `mode`/`scale`/`transform`/`position`: `wlr_overrides` > `config.kdl` > preferred/default
/// - `mirror`: `mirror_overrides` > `config.kdl` > `None`
///
/// Mirroring rules:
/// - Self-mirroring (`A -> A`), cycles (`A -> B -> A`), and chained mirrors (`A -> B -> C`) are
///   rejected cleanly and fall back to independent outputs.
/// - If a mirror's source output is disconnected or disabled, the mirrored output automatically
///   falls back to an independent monitor (`mirror_of = None`) so the remaining display stays
///   usable, and re-attaches as a mirror if the source reconnects.
/// - Active mirrored outputs (`mirror_of.is_some()`) do **not** consume logical layout space.
///
/// Positioning rules:
/// - Enabled independent outputs with an explicit `position` (from override or config) keep their
///   configured coordinates.
/// - Enabled independent outputs without an explicit `position` are stacked left-to-right starting
///   at the rightmost edge of all explicitly positioned enabled independent outputs (or `x = 0` if
///   none exist), advancing by each output's logical width (`ceil(transformed_phys / scale)`).
/// - Disabled and mirrored outputs do not consume layout space.
#[must_use]
pub fn reconcile_outputs(
    discovered: &[DiscoveredOutput],
    config_outputs: &[OutputConfig],
    enabled_overrides: &HashMap<String, bool>,
    wlr_overrides: &HashMap<String, RuntimeOutputOverride>,
    mirror_overrides: &HashMap<String, Option<String>>,
) -> Vec<ResolvedOutput> {
    struct PendingResolved {
        name: String,
        device_name: Option<String>,
        enabled: bool,
        mode: ConnectorMode,
        scale: f64,
        transform: Transform,
        explicit_position: Option<(i32, i32)>,
        logical_size: (i32, i32),
        raw_mirror: Option<String>,
        mirror_of: Option<String>,
        allow_overlay_scanout: bool,
    }

    let mut pending = Vec::with_capacity(discovered.len());

    for output in discovered {
        let cfg = leaf_config::resolve_output_config(
            config_outputs,
            &output.name,
            output.make.as_deref(),
            output.model.as_deref(),
            output.serial.as_deref(),
            output.is_virtual,
        );
        let device_name = cfg.and_then(|c| c.device_name().map(str::to_string));
        let wlr = wlr_overrides.get(&output.name);

        let mode = if output.is_virtual {
            let wlr_mode = wlr
                .and_then(|o| o.mode)
                .and_then(|m| custom_virtual_mode(m.width, m.height, m.refresh_mhz));
            let cfg_mode = cfg.and_then(|c| c.mode).and_then(|req| {
                let w = i32::try_from(req.width).ok()?;
                let h = i32::try_from(req.height).ok()?;
                let refresh = req.refresh_hz.map_or(DEFAULT_VIRTUAL_REFRESH_MHZ, |hz| {
                    (hz * 1000.0).round() as i32
                });
                custom_virtual_mode(w, h, refresh)
            });
            match wlr_mode
                .or(cfg_mode)
                .or_else(|| select_mode(&output.modes, None))
            {
                Some(m) => m,
                None => continue,
            }
        } else {
            let override_mode = wlr.and_then(|o| o.mode).and_then(|target| {
                output
                    .modes
                    .iter()
                    .copied()
                    .find(|m| {
                        m.width == target.width
                            && m.height == target.height
                            && m.refresh_mhz == target.refresh_mhz
                    })
                    .or_else(|| {
                        output
                            .modes
                            .iter()
                            .copied()
                            .find(|m| m.width == target.width && m.height == target.height)
                    })
            });
            match override_mode.or_else(|| select_mode(&output.modes, cfg.and_then(|c| c.mode))) {
                Some(m) => m,
                None => continue,
            }
        };

        let enabled = device_name
            .as_deref()
            .and_then(|dev| enabled_overrides.get(dev))
            .or_else(|| enabled_overrides.get(&output.name))
            .copied()
            .or_else(|| wlr.map(|o| o.enabled))
            .unwrap_or_else(|| cfg.is_none_or(|c| c.enabled));
        let scale = geometry::sanitize_scale(
            wlr.and_then(|o| o.scale)
                .or_else(|| cfg.and_then(|c| c.scale))
                .unwrap_or(1.0),
        );
        let transform = wlr.and_then(|o| o.transform).unwrap_or_else(|| {
            cfg.map_or(Transform::Normal, |c| to_smithay_transform(c.transform))
        });
        let transformed_phys = transformed_physical_size((mode.width, mode.height), transform);
        let logical_size = geometry::logical_output_size(transformed_phys, scale);
        let explicit_position = wlr
            .and_then(|o| o.position)
            .or_else(|| cfg.and_then(|c| c.position).map(|p| (p.x, p.y)));
        let raw_mirror = if output.is_virtual {
            None
        } else {
            match device_name
                .as_deref()
                .and_then(|dev| mirror_overrides.get(dev))
                .or_else(|| mirror_overrides.get(&output.name))
            {
                Some(overridden) => overridden.clone(),
                None => cfg.and_then(|c| c.mirror.clone()),
            }
        };
        let allow_overlay_scanout = if output.is_virtual {
            false
        } else {
            cfg.and_then(|c| c.allow_overlay_scanout).unwrap_or(false)
        };

        pending.push(PendingResolved {
            name: output.name.clone(),
            device_name,
            enabled,
            mode,
            scale,
            transform,
            explicit_position,
            logical_size,
            raw_mirror,
            mirror_of: None,
            allow_overlay_scanout,
        });
    }

    // Map device names (higher precedence) and connector names to connector names so mirror
    // references work with either `output-device` friendly names or connector names.
    let mut device_to_connector: HashMap<String, String> = HashMap::new();
    let mut enabled_names: HashSet<String> = HashSet::new();
    for p in &pending {
        if p.enabled {
            enabled_names.insert(p.name.clone());
            if let Some(ref dev) = p.device_name {
                device_to_connector
                    .entry(dev.clone())
                    .or_insert_with(|| p.name.clone());
            }
        }
    }

    // Resolve valid mirrors: reject self-mirror, cycles, chains, and disconnected/disabled sources.
    let raw_mirror_targets: HashMap<String, String> = pending
        .iter()
        .filter(|p| p.enabled)
        .filter_map(|p| {
            let raw_src = p.raw_mirror.as_deref()?.trim();
            if raw_src.is_empty() {
                return None;
            }
            let resolved_src = device_to_connector
                .get(raw_src)
                .cloned()
                .unwrap_or_else(|| raw_src.to_string());
            Some((p.name.clone(), resolved_src))
        })
        .collect();

    let mut explicit_right_edge: Option<i32> = None;
    for item in &mut pending {
        if !item.enabled {
            continue;
        }
        if let Some(src) = raw_mirror_targets.get(&item.name) {
            let is_self = src == &item.name;
            let source_enabled = enabled_names.contains(src);
            let source_is_also_mirror = raw_mirror_targets.contains_key(src);
            if !is_self && source_enabled && !source_is_also_mirror {
                item.mirror_of = Some(src.clone());
            }
        }
        if item.mirror_of.is_none()
            && let Some((px, _)) = item.explicit_position
        {
            let right = px + item.logical_size.0;
            explicit_right_edge = Some(match explicit_right_edge {
                Some(current) => current.max(right),
                None => right,
            });
        }
    }

    let mut next_x = explicit_right_edge.unwrap_or(0);
    let mut resolved = Vec::with_capacity(pending.len());

    for item in pending {
        let position = if !item.enabled || item.mirror_of.is_some() {
            if item.mirror_of.is_some() {
                (0, 0)
            } else {
                item.explicit_position.unwrap_or((0, 0))
            }
        } else if let Some(pos) = item.explicit_position {
            pos
        } else {
            let pos = (next_x, 0);
            next_x += item.logical_size.0;
            pos
        };

        resolved.push(ResolvedOutput {
            name: item.name,
            device_name: item.device_name,
            enabled: item.enabled,
            mode: item.mode,
            scale: item.scale,
            transform: item.transform,
            position,
            logical_size: item.logical_size,
            mirror_of: item.mirror_of,
            allow_overlay_scanout: item.allow_overlay_scanout,
        });
    }

    resolved
}

/// Diff currently active outputs against newly reconciled target outputs.
///
/// When an `output` block is removed from `Config.outputs`, `reconcile_outputs` automatically
/// reverts that connector to its preferred mode, `scale = 1.0`, `Transform::Normal`, auto-position,
/// `mirror_of = None`, `allow_overlay_scanout = false`, and `enabled = true` (unless overridden),
/// and this function emits the corresponding [`OutputChange::Update`] or [`OutputChange::Enable`].
#[must_use]
pub fn diff_outputs(
    discovered: &[DiscoveredOutput],
    active: &HashMap<String, ActiveOutputSnapshot>,
    config_outputs: &[OutputConfig],
    enabled_overrides: &HashMap<String, bool>,
    wlr_overrides: &HashMap<String, RuntimeOutputOverride>,
    mirror_overrides: &HashMap<String, Option<String>>,
) -> Vec<OutputChange> {
    let target = reconcile_outputs(
        discovered,
        config_outputs,
        enabled_overrides,
        wlr_overrides,
        mirror_overrides,
    );
    let target_names: HashSet<&str> = target.iter().map(|o| o.name.as_str()).collect();
    let mut changes = Vec::new();

    // Emit Disable for any active output that is no longer present among discovered connectors.
    let mut stale_names: Vec<&str> = active
        .keys()
        .map(String::as_str)
        .filter(|name| !target_names.contains(name))
        .collect();
    stale_names.sort_unstable();
    for name in stale_names {
        changes.push(OutputChange::Disable {
            name: name.to_string(),
        });
    }

    for resolved in target {
        match (resolved.enabled, active.get(&resolved.name)) {
            (true, None) => changes.push(OutputChange::Enable(resolved)),
            (false, Some(_)) => changes.push(OutputChange::Disable {
                name: resolved.name,
            }),
            (false, None) => {}
            (true, Some(live)) => {
                let mode_changed = live.mode.width != resolved.mode.width
                    || live.mode.height != resolved.mode.height
                    || live.mode.refresh_mhz != resolved.mode.refresh_mhz;
                let scale_changed = (live.scale - resolved.scale).abs() > 1e-6;
                let transform_changed = live.transform != resolved.transform;
                let position_changed = live.position != resolved.position;
                let mirror_changed = live.mirror_of != resolved.mirror_of;
                let overlay_changed = live.allow_overlay_scanout != resolved.allow_overlay_scanout;

                if mode_changed
                    || scale_changed
                    || transform_changed
                    || position_changed
                    || mirror_changed
                    || overlay_changed
                {
                    changes.push(OutputChange::Update(resolved));
                }
            }
        }
    }

    changes
}

#[cfg(test)]
mod tests {
    use leaf_core::Point;

    use super::*;

    fn mode(width: i32, height: i32, refresh_mhz: i32, preferred: bool) -> ConnectorMode {
        ConnectorMode {
            width,
            height,
            refresh_mhz,
            preferred,
        }
    }

    #[test]
    fn select_mode_matches_exact_closest_highest_and_preferred_fallback() {
        let modes = vec![
            mode(3840, 2160, 144_000, false),
            mode(3840, 2160, 119_880, false),
            mode(3840, 2160, 60_000, true),
            mode(2560, 1440, 144_000, false),
            mode(2560, 1440, 59_950, false),
        ];

        // Exact Hz match
        let exact = select_mode(&modes, Some(OutputMode::parse("3840x2160@144").unwrap()));
        assert_eq!(exact, Some(mode(3840, 2160, 144_000, false)));

        // Closest Hz match (120 Hz -> 119.88 Hz)
        let closest = select_mode(&modes, Some(OutputMode::parse("3840x2160@120").unwrap()));
        assert_eq!(closest, Some(mode(3840, 2160, 119_880, false)));

        // Closest Hz match (60 Hz on 1440p -> 59.95 Hz)
        let closest_1440 = select_mode(&modes, Some(OutputMode::parse("2560x1440@60").unwrap()));
        assert_eq!(closest_1440, Some(mode(2560, 1440, 59_950, false)));

        // WxH without Hz picks highest refresh rate
        let highest = select_mode(&modes, Some(OutputMode::parse("3840x2160").unwrap()));
        assert_eq!(highest, Some(mode(3840, 2160, 144_000, false)));

        // Unmatched resolution falls back to preferred mode
        let fallback = select_mode(&modes, Some(OutputMode::parse("1920x1080@60").unwrap()));
        assert_eq!(fallback, Some(mode(3840, 2160, 60_000, true)));

        // No requested mode falls back to preferred mode
        let default_pref = select_mode(&modes, None);
        assert_eq!(default_pref, Some(mode(3840, 2160, 60_000, true)));

        // Empty modes list returns None
        assert_eq!(select_mode(&[], None), None);
    }

    #[test]
    fn transform_conversion_and_rotated_dimensions() {
        assert_eq!(
            to_smithay_transform(OutputTransform::Normal),
            Transform::Normal
        );
        assert_eq!(to_smithay_transform(OutputTransform::Rot90), Transform::_90);
        assert_eq!(
            to_smithay_transform(OutputTransform::Rot180),
            Transform::_180
        );
        assert_eq!(
            to_smithay_transform(OutputTransform::Rot270),
            Transform::_270
        );
        assert_eq!(
            to_smithay_transform(OutputTransform::Flipped),
            Transform::Flipped
        );
        assert_eq!(
            to_smithay_transform(OutputTransform::Flipped90),
            Transform::Flipped90
        );
        assert_eq!(
            to_smithay_transform(OutputTransform::Flipped180),
            Transform::Flipped180
        );
        assert_eq!(
            to_smithay_transform(OutputTransform::Flipped270),
            Transform::Flipped270
        );

        assert_eq!(
            transformed_physical_size((3840, 2160), Transform::Normal),
            (3840, 2160)
        );
        assert_eq!(
            transformed_physical_size((3840, 2160), Transform::_90),
            (2160, 3840)
        );
        assert_eq!(
            transformed_physical_size((3840, 2160), Transform::_180),
            (3840, 2160)
        );
        assert_eq!(
            transformed_physical_size((3840, 2160), Transform::Flipped270),
            (2160, 3840)
        );
    }

    #[test]
    fn multi_monitor_auto_positioning_laptop_and_4k_desktop() {
        let discovered = vec![
            DiscoveredOutput {
                name: "DP-1".into(),
                make: None,
                model: None,
                serial: None,
                modes: vec![mode(3840, 2160, 60_000, true)],
                is_virtual: false,
            },
            DiscoveredOutput {
                name: "eDP-1".into(),
                make: None,
                model: None,
                serial: None,
                modes: vec![mode(2256, 1504, 60_000, true)],
                is_virtual: false,
            },
            DiscoveredOutput {
                name: "DP-2".into(),
                make: None,
                model: None,
                serial: None,
                modes: vec![mode(3840, 2160, 60_000, true)],
                is_virtual: false,
            },
        ];

        let mut dp1 = OutputConfig::new_port("DP-1".into());
        dp1.scale = Some(2.0);
        dp1.position = Some(Point::new(0, 0));

        let mut edp1 = OutputConfig::new_port("eDP-1".into());
        edp1.scale = Some(1.5);

        let mut dp2 = OutputConfig::new_port("DP-2".into());
        dp2.scale = Some(2.0);
        dp2.transform = OutputTransform::Rot90; // 2160x3840 @ 2.0 -> 1080x1920

        let resolved = reconcile_outputs(
            &discovered,
            &[dp1, edp1, dp2],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(resolved.len(), 3);

        // DP-1 explicit at (0, 0), logical 1920x1080
        assert_eq!(resolved[0].position, (0, 0));
        assert_eq!(resolved[0].logical_size, (1920, 1080));

        // eDP-1 stacked right of DP-1 at x=1920, logical ceil(2256/1.5)=1504 x ceil(1504/1.5)=1003
        assert_eq!(resolved[1].position, (1920, 0));
        assert_eq!(resolved[1].logical_size, (1504, 1003));

        // DP-2 stacked right of eDP-1 at x=1920+1504=3424, rotated 90° -> logical 1080x1920
        assert_eq!(resolved[2].position, (3424, 0));
        assert_eq!(resolved[2].logical_size, (1080, 1920));
    }

    #[test]
    fn runtime_output_enabled_overrides_take_precedence_over_config() {
        let discovered = vec![
            DiscoveredOutput {
                name: "eDP-1".into(),
                make: None,
                model: None,
                serial: None,
                modes: vec![mode(2256, 1504, 60_000, true)],
                is_virtual: false,
            },
            DiscoveredOutput {
                name: "DP-1".into(),
                make: None,
                model: None,
                serial: None,
                modes: vec![mode(3840, 2160, 60_000, true)],
                is_virtual: false,
            },
        ];

        let mut edp1 = OutputConfig::new_port("eDP-1".into());
        edp1.enabled = true;
        edp1.scale = Some(1.5);

        let mut dp1 = OutputConfig::new_port("DP-1".into());
        dp1.enabled = false;
        dp1.scale = Some(2.0);

        // Runtime overrides flip both: eDP-1 disabled (e.g. lid closed), DP-1 enabled.
        let mut overrides = HashMap::new();
        overrides.insert("eDP-1".to_string(), false);
        overrides.insert("DP-1".to_string(), true);

        let resolved = reconcile_outputs(
            &discovered,
            &[edp1, dp1],
            &overrides,
            &HashMap::new(),
            &HashMap::new(),
        );
        assert!(!resolved[0].enabled);
        assert!(resolved[1].enabled);
        // Because eDP-1 is disabled, DP-1 gets auto-positioned at (0, 0).
        assert_eq!(resolved[1].position, (0, 0));
    }

    #[test]
    fn wlr_output_overrides_precedence_and_reload_stability() {
        let discovered = vec![
            DiscoveredOutput {
                name: "DP-1".into(),
                make: None,
                model: None,
                serial: None,
                modes: vec![
                    mode(3840, 2160, 60_000, true),
                    mode(2560, 1440, 144_000, false),
                ],
                is_virtual: false,
            },
            DiscoveredOutput {
                name: "eDP-1".into(),
                make: None,
                model: None,
                serial: None,
                modes: vec![mode(2256, 1504, 60_000, true)],
                is_virtual: false,
            },
        ];

        let mut dp1_cfg = OutputConfig::new_port("DP-1".into());
        dp1_cfg.scale = Some(2.0);
        dp1_cfg.position = Some(Point::new(0, 0));
        dp1_cfg.vrr = VrrMode::OnDemand;

        let mut edp1_cfg = OutputConfig::new_port("eDP-1".into());
        edp1_cfg.scale = Some(1.5);
        edp1_cfg.vrr = VrrMode::OnDemand;

        let mut wlr = HashMap::new();
        wlr.insert(
            "DP-1".to_string(),
            RuntimeOutputOverride {
                enabled: true,
                mode: Some(mode(2560, 1440, 144_000, false)),
                scale: Some(1.25),
                transform: Some(Transform::_90),
                position: Some((100, 200)),
                vrr: Some(VrrMode::On),
            },
        );
        wlr.insert(
            "eDP-1".to_string(),
            RuntimeOutputOverride {
                enabled: true,
                mode: None,
                scale: None,
                transform: None,
                position: None,
                vrr: None,
            },
        );

        let configs = [dp1_cfg, edp1_cfg];
        let resolved = reconcile_outputs(
            &discovered,
            &configs,
            &HashMap::new(),
            &wlr,
            &HashMap::new(),
        );
        // DP-1 uses wlr override over config.kdl
        assert!(resolved[0].enabled);
        assert_eq!(resolved[0].mode, mode(2560, 1440, 144_000, false));
        assert!((resolved[0].scale - 1.25).abs() < 1e-6);
        assert_eq!(resolved[0].transform, Transform::_90);
        assert_eq!(resolved[0].position, (100, 200));
        assert_eq!(
            resolve_output_vrr("DP-1", None, None, None, &configs, &wlr),
            VrrMode::On
        );

        // eDP-1 has vrr: None in wlr override -> preserves config.kdl's VrrMode::OnDemand
        assert!(resolved[1].enabled);
        assert!((resolved[1].scale - 1.5).abs() < 1e-6);
        assert_eq!(
            resolve_output_vrr("eDP-1", None, None, None, &configs, &wlr),
            VrrMode::OnDemand
        );
        // Unconfigured output defaults to VrrMode::Off
        assert_eq!(
            resolve_output_vrr("HDMI-A-1", None, None, None, &configs, &wlr),
            VrrMode::Off
        );
    }

    #[test]
    fn diff_outputs_reverts_removed_output_block_to_preferred_defaults() {
        let discovered = vec![DiscoveredOutput {
            name: "DP-1".into(),
            make: None,
            model: None,
            serial: None,
            modes: vec![
                mode(3840, 2160, 60_000, true),
                mode(2560, 1440, 144_000, false),
            ],
            is_virtual: false,
        }];

        // Initial state had an explicit `output "DP-1"` block with 1440p@144, scale 1.5, Rot90.
        let mut active = HashMap::new();
        active.insert(
            "DP-1".to_string(),
            ActiveOutputSnapshot {
                mode: mode(2560, 1440, 144_000, false),
                scale: 1.5,
                transform: Transform::_90,
                position: (100, 50),
                mirror_of: None,
                allow_overlay_scanout: true,
            },
        );

        // Reload removes the `output "DP-1"` block entirely (`config_outputs = &[]`).
        let changes = diff_outputs(
            &discovered,
            &active,
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(changes.len(), 1);
        match &changes[0] {
            OutputChange::Update(resolved) => {
                assert_eq!(resolved.name, "DP-1");
                assert!(resolved.enabled);
                assert_eq!(resolved.mode, mode(3840, 2160, 60_000, true));
                assert!((resolved.scale - 1.0).abs() < 1e-6);
                assert_eq!(resolved.transform, Transform::Normal);
                assert_eq!(resolved.position, (0, 0));
                assert_eq!(resolved.logical_size, (3840, 2160));
                assert_eq!(resolved.mirror_of, None);
                assert!(!resolved.allow_overlay_scanout);
            }
            other => panic!("expected OutputChange::Update, got {other:?}"),
        }

        // If active already matches the reverted defaults, diff is empty.
        active.insert(
            "DP-1".to_string(),
            ActiveOutputSnapshot {
                mode: mode(3840, 2160, 60_000, true),
                scale: 1.0,
                transform: Transform::Normal,
                position: (0, 0),
                mirror_of: None,
                allow_overlay_scanout: false,
            },
        );
        assert!(
            diff_outputs(
                &discovered,
                &active,
                &[],
                &HashMap::new(),
                &HashMap::new(),
                &HashMap::new(),
            )
            .is_empty()
        );

        // Toggling `allow-overlay-scanout` alone emits OutputChange::Update.
        let mut overlay_cfg = OutputConfig::new_port("DP-1".into());
        overlay_cfg.allow_overlay_scanout = Some(true);
        let overlay_changes = diff_outputs(
            &discovered,
            &active,
            &[overlay_cfg],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(overlay_changes.len(), 1);
        match &overlay_changes[0] {
            OutputChange::Update(resolved) => assert!(resolved.allow_overlay_scanout),
            other => panic!("expected OutputChange::Update for overlay toggle, got {other:?}"),
        }

        // Disabling via runtime override emits OutputChange::Disable.
        let mut overrides = HashMap::new();
        overrides.insert("DP-1".to_string(), false);
        let disable_changes = diff_outputs(
            &discovered,
            &active,
            &[],
            &overrides,
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(
            disable_changes,
            vec![OutputChange::Disable {
                name: "DP-1".to_string()
            }]
        );

        // Physically disconnected active output (absent from `discovered`) emits Disable.
        let unplugged_changes = diff_outputs(
            &[],
            &active,
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(
            unplugged_changes,
            vec![OutputChange::Disable {
                name: "DP-1".to_string()
            }]
        );
    }

    #[test]
    fn mirror_reconciliation_excludes_layout_space_and_handles_disconnect_reconnect() {
        let edp1_disc = DiscoveredOutput {
            name: "eDP-1".into(),
            make: None,
            model: None,
            serial: None,
            modes: vec![mode(2256, 1504, 60_000, true)],
            is_virtual: false,
        };
        let hdmi_disc = DiscoveredOutput {
            name: "HDMI-A-1".into(),
            make: None,
            model: None,
            serial: None,
            modes: vec![mode(1920, 1080, 60_000, true)],
            is_virtual: false,
        };
        let dp2_disc = DiscoveredOutput {
            name: "DP-2".into(),
            make: None,
            model: None,
            serial: None,
            modes: vec![mode(1920, 1080, 60_000, true)],
            is_virtual: false,
        };

        let mut edp1_cfg = OutputConfig::new_port("eDP-1".into());
        edp1_cfg.scale = Some(1.5);
        let mut hdmi_cfg = OutputConfig::new_port("HDMI-A-1".into());
        hdmi_cfg.mirror = Some("eDP-1".into());

        // 1. All three connected: HDMI-A-1 mirrors eDP-1 and consumes NO layout space;
        // DP-2 stacks directly at eDP-1's right edge (x = 1504), not shifted by HDMI-A-1.
        let resolved = reconcile_outputs(
            &[edp1_disc.clone(), hdmi_disc.clone(), dp2_disc.clone()],
            &[edp1_cfg.clone(), hdmi_cfg.clone()],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(resolved[0].name, "eDP-1");
        assert_eq!(resolved[0].mirror_of, None);
        assert_eq!(resolved[0].position, (0, 0));
        assert_eq!(resolved[1].name, "HDMI-A-1");
        assert_eq!(resolved[1].mirror_of.as_deref(), Some("eDP-1"));
        assert_eq!(resolved[1].position, (0, 0));
        assert_eq!(resolved[2].name, "DP-2");
        assert_eq!(resolved[2].mirror_of, None);
        assert_eq!(resolved[2].position, (1504, 0));

        // 2. Source disconnect fallback: eDP-1 disconnects -> HDMI-A-1 falls back to independent.
        let mut active = HashMap::new();
        active.insert(
            "eDP-1".to_string(),
            ActiveOutputSnapshot {
                mode: mode(2256, 1504, 60_000, true),
                scale: 1.5,
                transform: Transform::Normal,
                position: (0, 0),
                mirror_of: None,
                allow_overlay_scanout: false,
            },
        );
        active.insert(
            "HDMI-A-1".to_string(),
            ActiveOutputSnapshot {
                mode: mode(1920, 1080, 60_000, true),
                scale: 1.0,
                transform: Transform::Normal,
                position: (0, 0),
                mirror_of: Some("eDP-1".into()),
                allow_overlay_scanout: false,
            },
        );
        let changes_disconnect = diff_outputs(
            std::slice::from_ref(&hdmi_disc),
            &active,
            &[edp1_cfg.clone(), hdmi_cfg.clone()],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert!(changes_disconnect.contains(&OutputChange::Disable {
            name: "eDP-1".into()
        }));
        let hdmi_update = changes_disconnect
            .iter()
            .find_map(|c| match c {
                OutputChange::Update(r) if r.name == "HDMI-A-1" => Some(r),
                _ => None,
            })
            .expect("HDMI-A-1 should transition to independent on source disconnect");
        assert_eq!(hdmi_update.mirror_of, None);

        // 3. Source reconnect: eDP-1 comes back -> HDMI-A-1 cleanly re-attaches as mirror.
        let mut active_after_fallback = HashMap::new();
        active_after_fallback.insert(
            "HDMI-A-1".to_string(),
            ActiveOutputSnapshot {
                mode: mode(1920, 1080, 60_000, true),
                scale: 1.0,
                transform: Transform::Normal,
                position: (0, 0),
                mirror_of: None,
                allow_overlay_scanout: false,
            },
        );
        let changes_reconnect = diff_outputs(
            &[edp1_disc, hdmi_disc],
            &active_after_fallback,
            &[edp1_cfg, hdmi_cfg],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert!(changes_reconnect.iter().any(
            |c| matches!(c, OutputChange::Enable(r) if r.name == "eDP-1" && r.mirror_of.is_none())
        ));
        assert!(
            changes_reconnect
                .iter()
                .any(|c| matches!(c, OutputChange::Update(r) if r.name == "HDMI-A-1" && r.mirror_of.as_deref() == Some("eDP-1")))
        );
    }

    #[test]
    fn mirror_reconciliation_rejects_self_cycles_chains_and_respects_runtime_override() {
        let discovered = vec![
            DiscoveredOutput {
                name: "A".into(),
                make: None,
                model: None,
                serial: None,
                modes: vec![mode(1920, 1080, 60_000, true)],
                is_virtual: false,
            },
            DiscoveredOutput {
                name: "B".into(),
                make: None,
                model: None,
                serial: None,
                modes: vec![mode(1920, 1080, 60_000, true)],
                is_virtual: false,
            },
            DiscoveredOutput {
                name: "C".into(),
                make: None,
                model: None,
                serial: None,
                modes: vec![mode(1920, 1080, 60_000, true)],
                is_virtual: false,
            },
        ];

        // Self-mirror A -> A falls back to independent.
        let mut a_self = OutputConfig::new_port("A".into());
        a_self.mirror = Some("A".into());
        let resolved_self = reconcile_outputs(
            &discovered[..1],
            &[a_self],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(resolved_self[0].mirror_of, None);

        // Cycle A -> B -> A falls back to independent for both.
        let mut a_cyc = OutputConfig::new_port("A".into());
        a_cyc.mirror = Some("B".into());
        let mut b_cyc = OutputConfig::new_port("B".into());
        b_cyc.mirror = Some("A".into());
        let resolved_cycle = reconcile_outputs(
            &discovered[..2],
            &[a_cyc, b_cyc],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(resolved_cycle[0].mirror_of, None);
        assert_eq!(resolved_cycle[1].mirror_of, None);

        // Chain A -> B -> C: B mirrors C cleanly, while A -> B is rejected as a chain.
        let mut a_chain = OutputConfig::new_port("A".into());
        a_chain.mirror = Some("B".into());
        let mut b_chain = OutputConfig::new_port("B".into());
        b_chain.mirror = Some("C".into());
        let resolved_chain = reconcile_outputs(
            &discovered,
            &[a_chain, b_chain.clone()],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(resolved_chain[0].mirror_of, None);
        assert_eq!(resolved_chain[1].mirror_of.as_deref(), Some("C"));
        assert_eq!(resolved_chain[2].mirror_of, None);

        // Runtime override disables B's config mirror (`mirror_overrides["B"] = None`).
        let mut mirror_overrides = HashMap::new();
        mirror_overrides.insert("B".to_string(), None);
        let resolved_override = reconcile_outputs(
            &discovered[1..],
            &[b_chain],
            &HashMap::new(),
            &HashMap::new(),
            &mirror_overrides,
        );
        assert_eq!(resolved_override[0].mirror_of, None);
    }

    #[test]
    fn output_device_matching_overrides_and_mirror_resolution() {
        use leaf_config::OutputDeviceMatch;

        let discovered = vec![
            DiscoveredOutput {
                name: "DP-3".into(),
                make: Some("GSM".into()),
                model: Some("LG TV SSCR2".into()),
                serial: Some("0x01010101".into()),
                modes: vec![mode(3840, 2160, 120_000, true)],
                is_virtual: false,
            },
            DiscoveredOutput {
                name: "eDP-1".into(),
                make: Some("BOE".into()),
                model: Some("0x095F".into()),
                serial: None,
                modes: vec![mode(2256, 1504, 60_000, true)],
                is_virtual: false,
            },
        ];

        let mut port_fallback = OutputConfig::new_port("DP-3".into());
        port_fallback.scale = Some(2.0);
        port_fallback.vrr = VrrMode::Off;

        let mut oled_device = OutputConfig::new_device(
            "desk-oled".into(),
            OutputDeviceMatch {
                make: Some("GSM".into()),
                model: Some("LG TV SSCR2".into()),
                serial: None,
                port: None,
            },
        );
        oled_device.scale = Some(1.0);
        oled_device.vrr = VrrMode::OnDemand;

        let mut edp_port = OutputConfig::new_port("eDP-1".into());
        edp_port.scale = Some(1.5);
        edp_port.mirror = Some("desk-oled".into());

        let configs = vec![port_fallback, oled_device, edp_port];

        // 1. output-device beats output-port, and `mirror "desk-oled"` resolves to DP-3.
        let resolved = reconcile_outputs(
            &discovered,
            &configs,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(resolved[0].name, "DP-3");
        assert_eq!(resolved[0].device_name.as_deref(), Some("desk-oled"));
        assert_eq!(resolved[0].scale, 1.0);
        assert_eq!(resolved[1].name, "eDP-1");
        assert_eq!(resolved[1].mirror_of.as_deref(), Some("DP-3"));

        // 2. VRR resolves via output-device EDID match.
        assert_eq!(
            resolve_output_vrr(
                "DP-3",
                Some("GSM"),
                Some("LG TV SSCR2"),
                Some("0x01010101"),
                &configs,
                &HashMap::new(),
            ),
            VrrMode::OnDemand
        );

        // 3. `enabled_overrides` by device name disables DP-3 and drops eDP-1's mirror fallback.
        let mut enabled_overrides = HashMap::new();
        enabled_overrides.insert("desk-oled".to_string(), false);
        let resolved_disabled = reconcile_outputs(
            &discovered,
            &configs,
            &enabled_overrides,
            &HashMap::new(),
            &HashMap::new(),
        );
        assert!(!resolved_disabled[0].enabled);
        assert_eq!(resolved_disabled[1].mirror_of, None);
    }

    #[test]
    fn virtual_output_reconciliation_accepts_custom_modes_and_overrides() {
        let discovered = vec![DiscoveredOutput {
            name: "VIRTUAL-1".into(),
            make: Some("leaf".into()),
            model: Some("virtual".into()),
            serial: None,
            modes: vec![mode(1920, 1080, 60_000, true)],
            is_virtual: true,
        }];

        // KDL `output-virtual` custom mode (not in advertised modes) is accepted directly.
        let mut virt_cfg = OutputConfig::new_virtual("VIRTUAL-1".into());
        virt_cfg.mode = Some(OutputMode::parse("2560x1440@120").unwrap());
        virt_cfg.scale = Some(1.5);
        virt_cfg.position = Some(Point::new(3840, 0));

        // An `output-port` with the same name must NOT match a virtual output.
        let mut port_cfg = OutputConfig::new_port("VIRTUAL-1".into());
        port_cfg.scale = Some(3.0);

        let resolved = reconcile_outputs(
            &discovered,
            &[port_cfg, virt_cfg.clone()],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(resolved.len(), 1);
        assert!(resolved[0].enabled);
        assert_eq!(resolved[0].mode.width, 2560);
        assert_eq!(resolved[0].mode.height, 1440);
        assert_eq!(resolved[0].mode.refresh_mhz, 120_000);
        assert!((resolved[0].scale - 1.5).abs() < 1e-6);
        assert_eq!(resolved[0].position, (3840, 0));

        // wlr-randr custom mode with refresh=0 defaults to 60_000 mHz and overrides KDL.
        let mut wlr = HashMap::new();
        wlr.insert(
            "VIRTUAL-1".to_string(),
            RuntimeOutputOverride {
                enabled: true,
                mode: Some(mode(1600, 900, 0, false)),
                scale: Some(2.0),
                transform: None,
                position: Some((-1600, 0)),
                vrr: None,
            },
        );
        let resolved_wlr = reconcile_outputs(
            &discovered,
            &[virt_cfg],
            &HashMap::new(),
            &wlr,
            &HashMap::new(),
        );
        assert_eq!(resolved_wlr[0].mode.width, 1600);
        assert_eq!(resolved_wlr[0].mode.height, 900);
        assert_eq!(
            resolved_wlr[0].mode.refresh_mhz,
            DEFAULT_VIRTUAL_REFRESH_MHZ
        );
        assert!((resolved_wlr[0].scale - 2.0).abs() < 1e-6);
        assert_eq!(resolved_wlr[0].position, (-1600, 0));
    }
}
