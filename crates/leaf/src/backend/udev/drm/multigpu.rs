//! Pure multi-GPU routing, primary GPU election, cross-GPU dmabuf import ordering,
//! PRIME linear-modifier fallback, and `zwp_linux_dmabuf_v1` feedback tranche helpers.

use std::io;

use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::backend::drm::DrmNode;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder};

/// Abstraction over [`DrmNode`] allowing pure unit testing of multi-GPU routing, primary GPU
/// election, dmabuf import ordering, and feedback tranche generation without `/dev/dri` hardware.
pub trait GpuNodeId: Copy + Eq {
    fn minor(self) -> u32;
    fn dev_id(self) -> libc::dev_t;
}

impl GpuNodeId for DrmNode {
    fn minor(self) -> u32 {
        DrmNode::minor(&self)
    }

    fn dev_id(self) -> libc::dev_t {
        DrmNode::dev_id(&self)
    }
}

/// Explicit multi-GPU rendering and swapchain routing strategy for a DRM device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuRenderRoute<N = DrmNode> {
    /// Same GPU as primary (or single-GPU system): zero-copy `single_renderer(render_node)`
    /// fast path using the device's own GBM allocator and framebuffer exporter.
    PrimarySingle { render_node: N },
    /// Render-capable secondary GPU (`target_render_node != primary_render_node`):
    /// cross-GPU `MultiRenderer` via `GpuManager::renderer(primary_render_node, target_render_node, Fourcc::Abgr8888)`
    /// with the secondary GPU's own GBM allocator and framebuffer exporter.
    SecondaryMultiGpu {
        primary_render_node: N,
        target_render_node: N,
    },
    /// Render-less secondary DRM device (`gpu.render_node == None`, e.g. DisplayLink / USB-C dock):
    /// composite on the primary GPU via `single_renderer(primary_render_node)` using the primary
    /// GPU's `GbmAllocator` and the secondary device's `GbmFramebufferExporter::new(secondary.gbm, Some(primary_render_node))`
    /// for PRIME dmabuf scanout.
    SecondaryRenderlessPrime { primary_render_node: N },
}

/// Select the rendering and swapchain routing strategy for a DRM device given the compositor's
/// `primary_render_node` and the target device's optional `device_render_node`.
#[must_use]
pub fn select_gpu_render_route<N: Copy + Eq>(
    primary_render_node: Option<N>,
    device_render_node: Option<N>,
) -> Option<GpuRenderRoute<N>> {
    match (primary_render_node, device_render_node) {
        (Some(primary_rn), Some(target_rn)) if target_rn == primary_rn => {
            Some(GpuRenderRoute::PrimarySingle {
                render_node: primary_rn,
            })
        }
        (Some(primary_rn), Some(target_rn)) => Some(GpuRenderRoute::SecondaryMultiGpu {
            primary_render_node: primary_rn,
            target_render_node: target_rn,
        }),
        (Some(primary_rn), None) => Some(GpuRenderRoute::SecondaryRenderlessPrime {
            primary_render_node: primary_rn,
        }),
        (None, Some(target_rn)) => Some(GpuRenderRoute::PrimarySingle {
            render_node: target_rn,
        }),
        (None, None) => None,
    }
}

/// Deterministically elect `(primary_gpu, primary_render_node)` from the currently attached
/// DRM devices `(drm_node, render_node)`.
///
/// - Preserves `current_primary_gpu` when it is still attached and either render-capable or no
///   other render-capable device exists.
/// - When `current_primary_gpu` was removed (or is render-less while a render-capable GPU is
///   available), selects the render-capable device with the lowest minor number (breaking ties
///   by `dev_id`), falling back to the lowest-minor render-less device if none are render-capable.
/// - Returns `None` when `devices` is empty.
#[must_use]
pub fn elect_primary_gpu<N: GpuNodeId>(
    current_primary_gpu: N,
    devices: &[(N, Option<N>)],
) -> Option<(N, Option<N>)> {
    if devices.is_empty() {
        return None;
    }

    let best_render_capable = devices
        .iter()
        .copied()
        .filter(|(_, rn)| rn.is_some())
        .min_by_key(|(node, _)| (node.minor(), node.dev_id()));

    if let Some(&(node, rn)) = devices.iter().find(|(n, _)| *n == current_primary_gpu) {
        if rn.is_some() {
            return Some((node, rn));
        }
        // Current primary is attached but render-less; if a render-capable device exists,
        // promote its render node while keeping deterministic primary selection.
        if let Some((best_node, best_rn)) = best_render_capable {
            return Some((best_node, best_rn));
        }
        return Some((node, None));
    }

    best_render_capable.or_else(|| {
        devices
            .iter()
            .copied()
            .min_by_key(|(node, _)| (node.minor(), node.dev_id()))
    })
}

/// Build the deduplicated, deterministic order of render nodes to try when validating an incoming
/// client `Dmabuf`:
/// 1. `hint` (if `Some` and present among the known render nodes)
/// 2. `primary_render_node` (if `Some`)
/// 3. Remaining distinct `device_render_nodes` sorted by `(minor, dev_id)`.
#[must_use]
pub fn dmabuf_import_node_order<N: GpuNodeId>(
    primary_render_node: Option<N>,
    device_render_nodes: &[N],
    hint: Option<N>,
) -> Vec<N> {
    let mut order = Vec::with_capacity(device_render_nodes.len() + 1);
    let mut push_unique = |node: N| {
        if !order.contains(&node) {
            order.push(node);
        }
    };

    if let Some(h) = hint
        && (primary_render_node == Some(h) || device_render_nodes.contains(&h))
    {
        push_unique(h);
    }
    if let Some(primary) = primary_render_node {
        push_unique(primary);
    }

    let mut remaining: Vec<N> = device_render_nodes.to_vec();
    remaining.sort_by_key(|n| (n.minor(), n.dev_id()));
    for rn in remaining {
        push_unique(rn);
    }

    order
}

/// Build linear-modifier fallback formats for PRIME dmabuf scanout on render-less secondary DRM
/// devices (e.g. DisplayLink / `udl` / `evdi` docks that reject tiled primary-GPU modifiers).
#[must_use]
pub fn prime_linear_fallback_formats(
    color_formats: &[Fourcc],
    render_formats: &[Format],
) -> Vec<Format> {
    let mut linear: Vec<Format> = render_formats
        .iter()
        .copied()
        .filter(|fmt| {
            color_formats.contains(&fmt.code)
                && matches!(fmt.modifier, Modifier::Linear | Modifier::Invalid)
        })
        .collect();

    if linear.is_empty() {
        for &code in color_formats {
            linear.push(Format {
                code,
                modifier: Modifier::Linear,
            });
            linear.push(Format {
                code,
                modifier: Modifier::Invalid,
            });
        }
    }

    linear
}

/// Build a Linux kernel `fourcc_mod_code(DRM_FORMAT_MOD_VENDOR_INTEL, val)` raw modifier value.
const fn intel_fourcc_mod_code(val: u64) -> u64 {
    (0x01u64 << 56) | val
}

// Kernel `drm_fourcc.h` Intel CCS (Color Control Surface) modifier codes.
const I915_FORMAT_MOD_Y_TILED_CCS: u64 = intel_fourcc_mod_code(4);
const I915_FORMAT_MOD_YF_TILED_CCS: u64 = intel_fourcc_mod_code(5);
const I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS: u64 = intel_fourcc_mod_code(6);
const I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS: u64 = intel_fourcc_mod_code(7);
const I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC: u64 = intel_fourcc_mod_code(8);
const I915_FORMAT_MOD_4_TILED_DG2_RC_CCS: u64 = intel_fourcc_mod_code(10);
const I915_FORMAT_MOD_4_TILED_DG2_MC_CCS: u64 = intel_fourcc_mod_code(11);
const I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC: u64 = intel_fourcc_mod_code(12);
const I915_FORMAT_MOD_4_TILED_MTL_RC_CCS: u64 = intel_fourcc_mod_code(13);
const I915_FORMAT_MOD_4_TILED_MTL_MC_CCS: u64 = intel_fourcc_mod_code(14);
const I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC: u64 = intel_fourcc_mod_code(15);
const I915_FORMAT_MOD_4_TILED_LNL_CCS: u64 = intel_fourcc_mod_code(16);
const I915_FORMAT_MOD_4_TILED_BMG_CCS: u64 = intel_fourcc_mod_code(17);

/// Returns `true` if `modifier` is an Intel CCS (Color Control Surface) modifier.
///
/// Matches raw `u64::from(modifier)` against kernel `fourcc_mod_code(INTEL, ...)` constants so
/// both named `drm-fourcc` variants and `Modifier::Unrecognized(u64)` codes for newer Intel
/// generations (Gen12/DG2/MTL/LNL/BMG) are filtered consistently.
#[must_use]
pub fn is_intel_ccs_modifier(modifier: Modifier) -> bool {
    matches!(
        u64::from(modifier),
        I915_FORMAT_MOD_Y_TILED_CCS
            | I915_FORMAT_MOD_YF_TILED_CCS
            | I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS
            | I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS
            | I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC
            | I915_FORMAT_MOD_4_TILED_DG2_RC_CCS
            | I915_FORMAT_MOD_4_TILED_DG2_MC_CCS
            | I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC
            | I915_FORMAT_MOD_4_TILED_MTL_RC_CCS
            | I915_FORMAT_MOD_4_TILED_MTL_MC_CCS
            | I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC
            | I915_FORMAT_MOD_4_TILED_LNL_CCS
            | I915_FORMAT_MOD_4_TILED_BMG_CCS
    )
}

/// Filter out Intel CCS modifiers from `render_formats` because CCS increases display memory
/// bandwidth and can cause multi-monitor modesets on Intel GPUs to fail.
#[must_use]
pub fn filter_intel_ccs_modifiers(render_formats: impl IntoIterator<Item = Format>) -> Vec<Format> {
    render_formats
        .into_iter()
        .filter(|fmt| !is_intel_ccs_modifier(fmt.modifier))
        .collect()
}

/// Build universal `Modifier::Invalid` fallback formats for `DrmCompositor::new` retries when
/// explicit modifier negotiation fails.
///
/// Preserves any `Modifier::Invalid` formats already advertised in `render_formats` for
/// `color_formats`, and synthesizes `Format { code, modifier: Modifier::Invalid }` for each
/// `color_formats` entry if none were present.
#[must_use]
pub fn invalid_modifier_fallback_formats(
    color_formats: &[Fourcc],
    render_formats: &[Format],
) -> Vec<Format> {
    let mut invalid: Vec<Format> = render_formats
        .iter()
        .copied()
        .filter(|fmt| color_formats.contains(&fmt.code) && fmt.modifier == Modifier::Invalid)
        .collect();

    if invalid.is_empty() {
        for &code in color_formats {
            invalid.push(Format {
                code,
                modifier: Modifier::Invalid,
            });
        }
    }

    invalid
}

/// Pure, inspectable specification of a single `zwp_linux_dmabuf_feedback_v1` preference tranche.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmabufTrancheSpec {
    /// Target render node `dev_t` (ALWAYS a `render_node.dev_id()`, never a `cardN` dev_id).
    pub target_device: libc::dev_t,
    pub flags: TrancheFlags,
    pub formats: Vec<Format>,
}

/// Pure, inspectable specification of a `zwp_linux_dmabuf_feedback_v1` payload.
///
/// Strictly anchors `main_device` and every preference tranche on `render_node.dev_id()`
/// (never mismatched `cardN` dev IDs) so NVIDIA's `libnvidia-egl-wayland2.so.1` never hits its
/// `wl_array_release` double-free on mismatched `cardN` vs `renderDN` tranches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmabufFeedbackSpec {
    pub main_device: libc::dev_t,
    pub main_formats: Vec<Format>,
    pub tranches: Vec<DmabufTrancheSpec>,
}

impl DmabufFeedbackSpec {
    /// Materialize this specification into a Smithay [`DmabufFeedback`].
    pub fn build(&self) -> io::Result<DmabufFeedback> {
        let mut builder =
            DmabufFeedbackBuilder::new(self.main_device, self.main_formats.iter().copied());
        for tranche in &self.tranches {
            builder = builder.add_preference_tranche(
                tranche.target_device,
                tranche.flags,
                tranche.formats.iter().copied(),
                4u32..=6,
            );
        }
        builder.build()
    }
}

/// Build the [`DmabufFeedbackSpec`] for surfaces displayed on an output belonging to a GPU with
/// `target_render_node`:
///
/// - **Primary GPU** (`target_render_node == Some(primary_render_node)`):
///   `main_device = primary_render_node.dev_id()`, plus a `TrancheFlags::Scanout` tranche on
///   `primary_render_node.dev_id()` if `target_scanout_formats` is non-empty.
/// - **Render-capable secondary GPU** (`target_render_node == Some(sec_rn)` with `sec_rn != primary_render_node`):
///   `main_device = primary_render_node.dev_id()`, plus a `TrancheFlags::Scanout` tranche on
///   `sec_rn.dev_id()` filtered to [`Modifier::Linear`] (preventing cross-GPU tiled scanout
///   corruption; omitted if `target_scanout_formats` has no linear formats) and a render preference
///   tranche on `sec_rn.dev_id()` (`TrancheFlags::empty()`, if `target_render_formats` is non-empty).
/// - **Render-less secondary DRM device** (`target_render_node == None`, e.g. DisplayLink/USB-C):
///   `main_device = primary_render_node.dev_id()` with no secondary `cardN` tranche, so clients
///   continue allocating on `primary_render_node`.
#[must_use]
pub fn build_dmabuf_feedback_spec<N: GpuNodeId>(
    primary_render_node: N,
    primary_render_formats: &FormatSet,
    target_render_node: Option<N>,
    target_render_formats: Option<&FormatSet>,
    target_scanout_formats: Option<&FormatSet>,
) -> DmabufFeedbackSpec {
    let main_device = primary_render_node.dev_id();
    let main_formats: Vec<Format> = primary_render_formats.iter().copied().collect();
    let mut tranches = Vec::new();

    match target_render_node {
        Some(target_rn) if target_rn == primary_render_node => {
            if let Some(scanout) = target_scanout_formats {
                let formats: Vec<Format> = scanout.iter().copied().collect();
                if !formats.is_empty() {
                    tranches.push(DmabufTrancheSpec {
                        target_device: primary_render_node.dev_id(),
                        flags: TrancheFlags::Scanout,
                        formats,
                    });
                }
            }
        }
        Some(sec_rn) => {
            if let Some(scanout) = target_scanout_formats {
                let formats: Vec<Format> = scanout
                    .iter()
                    .copied()
                    .filter(|fmt| fmt.modifier == Modifier::Linear)
                    .collect();
                if !formats.is_empty() {
                    tranches.push(DmabufTrancheSpec {
                        target_device: sec_rn.dev_id(),
                        flags: TrancheFlags::Scanout,
                        formats,
                    });
                }
            }
            if let Some(sec_render) = target_render_formats {
                let formats: Vec<Format> = sec_render.iter().copied().collect();
                if !formats.is_empty() {
                    tranches.push(DmabufTrancheSpec {
                        target_device: sec_rn.dev_id(),
                        flags: TrancheFlags::empty(),
                        formats,
                    });
                }
            }
        }
        None => {
            // Render-less secondary DRM device: clients must allocate on `primary_render_node`.
        }
    }

    DmabufFeedbackSpec {
        main_device,
        main_formats,
        tranches,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct FakeNode {
        minor: u32,
        dev_id: libc::dev_t,
    }

    impl FakeNode {
        const fn primary_card(idx: u32) -> Self {
            Self {
                minor: idx,
                dev_id: (226 << 8) | (idx as libc::dev_t),
            }
        }

        const fn render(idx: u32) -> Self {
            let minor = 128 + idx;
            Self {
                minor,
                dev_id: (226 << 8) | (minor as libc::dev_t),
            }
        }
    }

    impl GpuNodeId for FakeNode {
        fn minor(self) -> u32 {
            self.minor
        }

        fn dev_id(self) -> libc::dev_t {
            self.dev_id
        }
    }

    #[test]
    fn route_selects_primary_single_when_same_render_node() {
        let rn0 = FakeNode::render(0);
        assert_eq!(
            select_gpu_render_route(Some(rn0), Some(rn0)),
            Some(GpuRenderRoute::PrimarySingle { render_node: rn0 })
        );
    }

    #[test]
    fn route_selects_secondary_multigpu_when_distinct_render_node() {
        let rn0 = FakeNode::render(0);
        let rn1 = FakeNode::render(1);
        assert_eq!(
            select_gpu_render_route(Some(rn0), Some(rn1)),
            Some(GpuRenderRoute::SecondaryMultiGpu {
                primary_render_node: rn0,
                target_render_node: rn1,
            })
        );
    }

    #[test]
    fn route_selects_renderless_prime_when_secondary_has_no_render_node() {
        let rn0 = FakeNode::render(0);
        assert_eq!(
            select_gpu_render_route(Some(rn0), None),
            Some(GpuRenderRoute::SecondaryRenderlessPrime {
                primary_render_node: rn0,
            })
        );
    }

    #[test]
    fn route_handles_missing_primary_render_node() {
        let rn1 = FakeNode::render(1);
        assert_eq!(
            select_gpu_render_route(None, Some(rn1)),
            Some(GpuRenderRoute::PrimarySingle { render_node: rn1 })
        );
        assert_eq!(select_gpu_render_route::<FakeNode>(None, None), None);
    }

    #[test]
    fn elect_primary_preserves_healthy_primary_and_ignores_secondary_removal() {
        let card0 = FakeNode::primary_card(0);
        let rn0 = FakeNode::render(0);
        let card1 = FakeNode::primary_card(1);
        let rn1 = FakeNode::render(1);

        // Both attached: keeps card0.
        assert_eq!(
            elect_primary_gpu(card0, &[(card1, Some(rn1)), (card0, Some(rn0))]),
            Some((card0, Some(rn0)))
        );

        // Secondary removed: keeps card0.
        assert_eq!(
            elect_primary_gpu(card0, &[(card0, Some(rn0))]),
            Some((card0, Some(rn0)))
        );
    }

    #[test]
    fn elect_primary_reelects_lowest_minor_render_capable_on_primary_removal() {
        let card0 = FakeNode::primary_card(0);
        let card1 = FakeNode::primary_card(1);
        let rn1 = FakeNode::render(1);
        let card2 = FakeNode::primary_card(2);
        let rn2 = FakeNode::render(2);
        let dock = FakeNode::primary_card(3);

        // Primary card0 removed; survivors are dock (renderless), card2, card1 -> picks card1.
        assert_eq!(
            elect_primary_gpu(
                card0,
                &[(dock, None), (card2, Some(rn2)), (card1, Some(rn1))]
            ),
            Some((card1, Some(rn1)))
        );
    }

    #[test]
    fn elect_primary_falls_back_to_renderless_or_none_when_no_render_gpu_remains() {
        let card0 = FakeNode::primary_card(0);
        let dock1 = FakeNode::primary_card(1);
        let dock2 = FakeNode::primary_card(2);

        assert_eq!(
            elect_primary_gpu(card0, &[(dock2, None), (dock1, None)]),
            Some((dock1, None))
        );
        assert_eq!(elect_primary_gpu(card0, &[]), None);
    }

    #[test]
    fn elect_primary_promotes_render_capable_gpu_when_current_primary_is_renderless() {
        let dock = FakeNode::primary_card(0);
        let dgpu = FakeNode::primary_card(1);
        let dgpu_rn = FakeNode::render(1);

        assert_eq!(
            elect_primary_gpu(dock, &[(dock, None), (dgpu, Some(dgpu_rn))]),
            Some((dgpu, Some(dgpu_rn)))
        );
    }

    #[test]
    fn dmabuf_import_order_prioritizes_hint_then_primary_then_sorted_secondaries() {
        let rn0 = FakeNode::render(0);
        let rn1 = FakeNode::render(1);
        let rn2 = FakeNode::render(2);
        let unknown = FakeNode::render(9);

        assert_eq!(
            dmabuf_import_node_order(Some(rn0), &[rn2, rn0, rn1], None),
            vec![rn0, rn1, rn2]
        );
        assert_eq!(
            dmabuf_import_node_order(Some(rn0), &[rn2, rn0, rn1], Some(rn2)),
            vec![rn2, rn0, rn1]
        );
        // Unknown hint is ignored.
        assert_eq!(
            dmabuf_import_node_order(Some(rn0), &[rn1], Some(unknown)),
            vec![rn0, rn1]
        );
    }

    #[test]
    fn prime_linear_fallback_filters_to_linear_and_invalid_or_synthesizes() {
        let colors = [Fourcc::Xrgb8888, Fourcc::Argb8888];
        let tiled = Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::Unrecognized(0x0100_0000_0000_0001),
        };
        let linear = Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::Linear,
        };
        let other_linear = Format {
            code: Fourcc::Abgr8888,
            modifier: Modifier::Linear,
        };

        assert_eq!(
            prime_linear_fallback_formats(&colors, &[tiled, linear, other_linear]),
            vec![linear]
        );

        // When no linear/invalid formats are present, synthesize Linear + Invalid for each color.
        let synthesized = prime_linear_fallback_formats(&colors, &[tiled]);
        assert_eq!(synthesized.len(), 4);
        assert!(synthesized.contains(&Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::Linear,
        }));
        assert!(synthesized.contains(&Format {
            code: Fourcc::Argb8888,
            modifier: Modifier::Invalid,
        }));
    }

    #[test]
    fn dmabuf_feedback_tranches_always_use_render_node_dev_id_never_card_node() {
        let card0 = FakeNode::primary_card(0);
        let rn0 = FakeNode::render(0);
        let card1 = FakeNode::primary_card(1);
        let rn1 = FakeNode::render(1);

        let fmt_xrgb = Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::Linear,
        };
        let fmt_argb = Format {
            code: Fourcc::Argb8888,
            modifier: Modifier::Linear,
        };
        let fmt_tiled = Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::I915_y_tiled,
        };
        let primary_formats: FormatSet = [fmt_xrgb, fmt_argb, fmt_tiled].into_iter().collect();
        let primary_scanout: FormatSet = [fmt_xrgb, fmt_tiled].into_iter().collect();
        let secondary_formats: FormatSet = [fmt_xrgb, fmt_argb, fmt_tiled].into_iter().collect();
        let secondary_scanout: FormatSet = [fmt_xrgb, fmt_tiled].into_iter().collect();
        let secondary_tiled_only: FormatSet = [fmt_tiled].into_iter().collect();

        // 1. Primary GPU output: main_device & scanout tranche both anchored on rn0.dev_id(),
        //    and same-GPU scanout preserves tiled formats.
        let primary_spec = build_dmabuf_feedback_spec(
            rn0,
            &primary_formats,
            Some(rn0),
            Some(&primary_formats),
            Some(&primary_scanout),
        );
        assert_eq!(primary_spec.main_device, rn0.dev_id());
        assert_ne!(primary_spec.main_device, card0.dev_id());
        assert_eq!(primary_spec.tranches.len(), 1);
        assert_eq!(primary_spec.tranches[0].target_device, rn0.dev_id());
        assert_eq!(primary_spec.tranches[0].flags, TrancheFlags::Scanout);
        assert!(primary_spec.tranches[0].formats.contains(&fmt_xrgb));
        assert!(
            primary_spec.tranches[0].formats.contains(&fmt_tiled),
            "same-GPU scanout tranche must preserve tiled formats"
        );
        assert!(primary_spec.build().is_ok());

        // 2. Render-capable secondary GPU output: main_device = rn0, tranches = rn1 (never card1!),
        //    and cross-GPU scanout tranche strips tiled formats (keeping only Modifier::Linear).
        let secondary_spec = build_dmabuf_feedback_spec(
            rn0,
            &primary_formats,
            Some(rn1),
            Some(&secondary_formats),
            Some(&secondary_scanout),
        );
        assert_eq!(secondary_spec.main_device, rn0.dev_id());
        assert_eq!(secondary_spec.tranches.len(), 2);
        assert_eq!(secondary_spec.tranches[0].target_device, rn1.dev_id());
        assert_ne!(secondary_spec.tranches[0].target_device, card1.dev_id());
        assert_eq!(secondary_spec.tranches[0].flags, TrancheFlags::Scanout);
        assert_eq!(secondary_spec.tranches[0].formats, vec![fmt_xrgb]);
        assert!(
            !secondary_spec.tranches[0].formats.contains(&fmt_tiled),
            "cross-GPU secondary scanout tranche must strip tiled formats"
        );
        assert_eq!(secondary_spec.tranches[1].target_device, rn1.dev_id());
        assert_eq!(secondary_spec.tranches[1].flags, TrancheFlags::empty());
        assert!(secondary_spec.build().is_ok());

        // 2b. Cross-GPU secondary scanout with only tiled formats omits the scanout tranche.
        let secondary_no_linear_spec = build_dmabuf_feedback_spec(
            rn0,
            &primary_formats,
            Some(rn1),
            Some(&secondary_formats),
            Some(&secondary_tiled_only),
        );
        assert_eq!(secondary_no_linear_spec.tranches.len(), 1);
        assert_eq!(
            secondary_no_linear_spec.tranches[0].flags,
            TrancheFlags::empty()
        );

        // 3. Render-less secondary DRM device: main_device = rn0, no bogus cardN tranche.
        let renderless_spec = build_dmabuf_feedback_spec(rn0, &primary_formats, None, None, None);
        assert_eq!(renderless_spec.main_device, rn0.dev_id());
        assert!(renderless_spec.tranches.is_empty());
        assert!(renderless_spec.build().is_ok());
    }

    #[test]
    fn intel_ccs_modifier_filter_excludes_named_and_unrecognized_ccs_and_keeps_non_ccs() {
        // Named drm-fourcc CCS variants must be recognized as CCS.
        for named_ccs in [
            Modifier::I915_y_tiled_ccs,
            Modifier::I915_y_tiled_gen12_rc_ccs,
            Modifier::I915_y_tiled_gen12_mc_ccs,
        ] {
            assert!(
                is_intel_ccs_modifier(named_ccs),
                "expected {named_ccs:?} to be classified as Intel CCS"
            );
        }

        // All 13 kernel fourcc_mod_code(INTEL, ...) CCS modifiers (including newer Gen12/DG2/MTL/
        // LNL/BMG codes that drm-fourcc 2.2.0 deserializes as Modifier::Unrecognized(u64)).
        let all_ccs_raw = [
            I915_FORMAT_MOD_Y_TILED_CCS,
            I915_FORMAT_MOD_YF_TILED_CCS,
            I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS,
            I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS,
            I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC,
            I915_FORMAT_MOD_4_TILED_DG2_RC_CCS,
            I915_FORMAT_MOD_4_TILED_DG2_MC_CCS,
            I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC,
            I915_FORMAT_MOD_4_TILED_MTL_RC_CCS,
            I915_FORMAT_MOD_4_TILED_MTL_MC_CCS,
            I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC,
            I915_FORMAT_MOD_4_TILED_LNL_CCS,
            I915_FORMAT_MOD_4_TILED_BMG_CCS,
        ];
        for raw in all_ccs_raw {
            assert!(
                is_intel_ccs_modifier(Modifier::from(raw)),
                "expected Modifier::from({raw:#x}) to be classified as Intel CCS"
            );
            assert!(
                is_intel_ccs_modifier(Modifier::Unrecognized(raw)),
                "expected Modifier::Unrecognized({raw:#x}) to be classified as Intel CCS"
            );
        }

        // Non-CCS modifiers (Linear, Invalid, X/Y/Yf/4-tiled without CCS, non-Intel vendor) must be kept.
        let non_ccs = [
            Modifier::Linear,
            Modifier::Invalid,
            Modifier::I915_x_tiled,
            Modifier::I915_y_tiled,
            Modifier::from(intel_fourcc_mod_code(3)), // I915_FORMAT_MOD_Yf_TILED (non-CCS)
            Modifier::from(intel_fourcc_mod_code(9)), // I915_FORMAT_MOD_4_TILED (non-CCS)
            Modifier::Unrecognized((0x03u64 << 56) | 4), // NVIDIA vendor with val=4
        ];
        for modifier in non_ccs {
            assert!(
                !is_intel_ccs_modifier(modifier),
                "expected non-CCS modifier {modifier:?} to be preserved"
            );
        }

        let input: Vec<Format> = all_ccs_raw
            .into_iter()
            .map(Modifier::from)
            .chain(non_ccs)
            .map(|modifier| Format {
                code: Fourcc::Xrgb8888,
                modifier,
            })
            .collect();
        let filtered = filter_intel_ccs_modifiers(input);
        let expected: Vec<Format> = non_ccs
            .into_iter()
            .map(|modifier| Format {
                code: Fourcc::Xrgb8888,
                modifier,
            })
            .collect();
        assert_eq!(filtered, expected);
    }

    #[test]
    fn invalid_modifier_fallback_preserves_advertised_invalid_or_synthesizes_for_color_formats() {
        let colors = [Fourcc::Xrgb8888, Fourcc::Argb8888];
        let xrgb_linear = Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::Linear,
        };
        let xrgb_invalid = Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::Invalid,
        };
        let other_invalid = Format {
            code: Fourcc::Abgr8888,
            modifier: Modifier::Invalid,
        };

        // When render_formats already contains matching Modifier::Invalid entries, keep only those.
        assert_eq!(
            invalid_modifier_fallback_formats(&colors, &[xrgb_linear, xrgb_invalid, other_invalid]),
            vec![xrgb_invalid]
        );

        // When no matching Modifier::Invalid entry is present, synthesize one per color format.
        let synthesized = invalid_modifier_fallback_formats(&colors, &[xrgb_linear]);
        assert_eq!(
            synthesized,
            vec![
                Format {
                    code: Fourcc::Xrgb8888,
                    modifier: Modifier::Invalid,
                },
                Format {
                    code: Fourcc::Argb8888,
                    modifier: Modifier::Invalid,
                },
            ]
        );
    }
}
