//! Stable `Id` + `CommitCounter` cache for solid-color render elements (window borders,
//! receptacle borders, and monitor overlays) so unchanged idle frames produce zero damage.

use std::collections::HashMap;

use leaf_core::{MonitorId, NodeId, State, WindowId};
use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::{Id, Kind};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::utils::{Physical, Rectangle};

/// Edge index for a 4-strip rectangular border.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BorderEdge {
    Top,
    Bottom,
    Left,
    Right,
}

pub(super) const BORDER_EDGES: [BorderEdge; 4] = [
    BorderEdge::Top,
    BorderEdge::Bottom,
    BorderEdge::Left,
    BorderEdge::Right,
];

/// Overlay category on a monitor for stable solid-element damage caching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverlayKind {
    SessionLock,
    FloatingResizeEdge,
    TiledResizeEdge,
    MarkBorder(BorderEdge),
    DropPreview,
    MarqueePreview,
    Preselect,
    SelectedSplit,
    FocusedReceptacle,
}

/// Stable cache key for a solid-color render element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SolidElementKey {
    WindowBorder(WindowId, BorderEdge),
    ReceptacleBorder(NodeId, BorderEdge),
    Overlay(MonitorId, OverlayKind),
}

#[derive(Debug, Clone)]
struct CachedSolidEntry {
    id: Id,
    commit: CommitCounter,
    rect: Rectangle<i32, Physical>,
    color_bits: [u32; 4],
}

/// Cache of stable [`Id`] + [`CommitCounter`] entries for solid-color render elements
/// (window borders, receptacle borders, and monitor overlays).
///
/// Only increments an entry's [`CommitCounter`] when its physical rect or premultiplied
/// color actually changes so Smithay's `OutputDamageTracker` sees zero damage on unchanged
/// idle frames.
#[derive(Debug, Default)]
pub struct SolidElementCache {
    entries: HashMap<SolidElementKey, CachedSolidEntry>,
    receptacle_entries: usize,
}

impl SolidElementCache {
    /// Fetch or update a cached [`SolidColorRenderElement`] for `key`.
    pub fn element(
        &mut self,
        key: SolidElementKey,
        rect: Rectangle<i32, Physical>,
        color: Color32F,
    ) -> SolidColorRenderElement {
        let color_bits = [
            color.r().to_bits(),
            color.g().to_bits(),
            color.b().to_bits(),
            color.a().to_bits(),
        ];
        let is_receptacle = matches!(key, SolidElementKey::ReceptacleBorder(_, _));
        let entry = self.entries.entry(key).or_insert_with(|| {
            if is_receptacle {
                self.receptacle_entries += 1;
            }
            CachedSolidEntry {
                id: Id::new(),
                commit: CommitCounter::default(),
                rect,
                color_bits,
            }
        });
        if entry.rect != rect || entry.color_bits != color_bits {
            entry.rect = rect;
            entry.color_bits = color_bits;
            entry.commit.increment();
        }
        SolidColorRenderElement::new(
            entry.id.clone(),
            rect,
            entry.commit,
            color,
            Kind::Unspecified,
        )
    }

    /// Remove all cached border entries for an unmapped window.
    pub fn prune_window(&mut self, window_id: WindowId) {
        self.entries.retain(
            |key, _| !matches!(key, SolidElementKey::WindowBorder(wid, _) if *wid == window_id),
        );
    }

    /// Remove all cached overlay entries for a removed monitor.
    pub fn prune_monitor(&mut self, monitor_id: MonitorId) {
        self.entries.retain(
            |key, _| !matches!(key, SolidElementKey::Overlay(mid, _) if *mid == monitor_id),
        );
    }

    /// Prune cached receptacle border entries whose `NodeId` is no longer present in `core`.
    ///
    /// Fast O(1) no-op when no receptacle border entries are cached.
    pub fn prune_stale_receptacles(&mut self, core: &State) {
        if self.receptacle_entries == 0 {
            return;
        }
        let mut remaining = 0usize;
        self.entries.retain(|key, _| match key {
            SolidElementKey::ReceptacleBorder(nid, _) => {
                let keep = core.nodes.contains_key(*nid);
                if keep {
                    remaining += 1;
                }
                keep
            }
            _ => true,
        });
        self.receptacle_entries = remaining;
    }
}
