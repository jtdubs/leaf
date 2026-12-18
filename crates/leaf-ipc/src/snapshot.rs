//! Serializable state snapshots constructed from `&leaf_core::State`.

use std::collections::HashMap;

use leaf_core::{
    Direction, FocusTarget, LayoutMode, LeafContent, Mark, MonitorId, NodeId, NodeKind, Rect,
    SplitAxis, State, WindowId, WindowLifecycle, WindowMeta, WindowRule, WorkspaceId,
    WorkspaceLayout, layout, tree,
};
use serde::{Deserialize, Serialize};

use crate::action::ShellAction;

/// Snapshot of a connected monitor viewport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorSnapshot {
    pub id: MonitorId,
    pub output_name: String,
    /// Matched `output-device` friendly name (e.g. `"desk-oled"`), if configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// Whether this monitor is a runtime virtual output (`output-virtual` / `leafctl output create`).
    #[serde(default)]
    pub is_virtual: bool,
    /// EDID manufacturer / PNP ID (populated by the compositor shell when available).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub make: Option<String>,
    /// EDID model name (populated by the compositor shell when available).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// EDID serial number (populated by the compositor shell when available).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    pub geometry: Rect,
    pub workarea: Rect,
    pub active_workspace: WorkspaceId,
    pub active_workspace_name: String,
    pub focused: bool,
    /// Output connector names currently mirroring this monitor (populated by the compositor shell).
    #[serde(default)]
    pub mirrors: Vec<String>,
}

/// Snapshot of a workspace in the global pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub id: WorkspaceId,
    pub name: String,
    pub persistent: bool,
    pub preferred_output: Option<String>,
    pub layout: LayoutMode,
    pub monitor_id: Option<MonitorId>,
    pub monitor_name: Option<String>,
    pub focused: bool,
    pub window_count: usize,
    pub tiled_count: usize,
    pub floating_count: usize,
    pub fullscreen: Option<WindowId>,
    pub urgent: bool,
    pub navigation_depth: Option<usize>,
    pub resize_edge: Option<Direction>,
    pub visual_active: bool,
}

/// Snapshot of a managed window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSnapshot {
    pub id: WindowId,
    pub workspace_id: Option<WorkspaceId>,
    pub workspace_name: Option<String>,
    pub node_id: Option<NodeId>,
    pub lifecycle: WindowLifecycle,
    pub floating: bool,
    pub fullscreen: bool,
    pub focused: bool,
    pub urgent: bool,
    pub in_ring: bool,
    #[serde(default)]
    pub in_hud: bool,
    #[serde(default)]
    pub hud_output: Option<String>,
    pub rect: Option<Rect>,
    pub meta: WindowMeta,
}

/// Snapshot of the monitor-anchored HUD orthogonal window collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HudSnapshot {
    pub visible: bool,
    pub focused_window: Option<WindowId>,
    pub windows: Vec<WindowSnapshot>,
}

/// A weighted child inside an N-ary [`TreeNodeKindSnapshot::Split`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeSplitChildSnapshot {
    pub weight: f32,
    pub node: TreeNodeSnapshot,
}

/// Discriminant for a node in [`TreeNodeSnapshot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum TreeNodeKindSnapshot {
    Split {
        axis: SplitAxis,
        children: Vec<TreeSplitChildSnapshot>,
    },
    Window {
        window_id: WindowId,
        app_id: Option<String>,
        title: Option<String>,
        focused: bool,
    },
    Receptacle {
        focused: bool,
    },
}

/// Recursive snapshot of a tiling tree node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeNodeSnapshot {
    pub id: NodeId,
    pub rect: Option<Rect>,
    #[serde(flatten)]
    pub kind: TreeNodeKindSnapshot,
}

/// Snapshot of a workspace's tiling tree and floating layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeSnapshot {
    pub workspace_id: WorkspaceId,
    pub workspace_name: String,
    pub layout: LayoutMode,
    pub root: Option<TreeNodeSnapshot>,
    pub floating: Vec<WindowSnapshot>,
}

/// Snapshot of current focus state across monitor, workspace, target, and derived window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusedSnapshot {
    pub monitor_id: Option<MonitorId>,
    pub monitor_name: Option<String>,
    pub workspace_id: Option<WorkspaceId>,
    pub workspace_name: Option<String>,
    pub target: Option<FocusTarget>,
    pub window_id: Option<WindowId>,
    #[serde(default)]
    pub hud_focused: bool,
    pub mark: Option<Mark>,
    pub navigation_depth: Option<usize>,
    pub resize_edge: Option<Direction>,
    pub visual_active: bool,
}

/// Snapshot of configured static rules and active ephemeral one-shot rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesSnapshot {
    pub static_rules: Vec<WindowRule>,
    pub one_shot_rules: Vec<WindowRule>,
}

/// Snapshot of active keyboard XKB layout state (shell-populated in `leaf`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyboardInputSnapshot {
    pub active_layout_index: u32,
    pub active_layout_name: String,
    pub layouts: Vec<String>,
}

/// Snapshot of an attached `libinput` input device (keyboard, pointer, touchpad, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDeviceSnapshot {
    pub sysname: String,
    pub name: String,
    /// Primary classified device kind (`"keyboard"`, `"pointer"`, `"touchpad"`, `"trackpoint"`,
    /// `"touch"`, `"tablet"`, `"switch"`, or `"other"`).
    pub kind: String,
    /// All advertised `libinput` capabilities (e.g. `["keyboard", "pointer"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_id: Option<u32>,
}

/// Snapshot of shell-level input state (active keyboard XKB layout and attached input devices).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InputsSnapshot {
    pub keyboard: KeyboardInputSnapshot,
    #[serde(default)]
    pub devices: Vec<InputDeviceSnapshot>,
}

/// Snapshot of compositor or CLI version and optional VCS commit metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionSnapshot {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
    pub full: String,
}

/// Summary latency percentiles (in microseconds) over a rolling window of recent samples.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencyStatsSnapshot {
    pub samples: u32,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

/// Per-output rolling performance and frame-pacing telemetry snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputPerfSnapshot {
    pub output_name: String,
    pub refresh_mhz: u32,
    pub vrr_active: bool,
    pub frames_presented: u64,
    pub empty_damage_frames: u64,
    pub primary_scanout_frames: u64,
    pub overlay_scanout_frames: u64,
    pub cursor_only_flips: u64,
    pub cursor_locked_out_commits: u64,
    pub vblank_throttled: u64,
    pub missed_deadlines: u64,
    pub scene_assembly: LatencyStatsSnapshot,
    pub render_frame: LatencyStatsSnapshot,
    pub queue_frame: LatencyStatsSnapshot,
    pub sync_wait: LatencyStatsSnapshot,
    pub commit_to_render: LatencyStatsSnapshot,
    pub render_to_vblank: LatencyStatsSnapshot,
    pub commit_to_vblank: LatencyStatsSnapshot,
}

/// Compositor-wide rolling performance and frame-pacing telemetry snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerfSnapshot {
    pub window_capacity: u32,
    pub event_to_flush: LatencyStatsSnapshot,
    pub outputs: Vec<OutputPerfSnapshot>,
}

#[inline]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Snapshot of a single configured keybinding entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeybindEntrySnapshot {
    /// Effective human-readable key chord (with `--nested-mod` remapping applied).
    pub chord: String,
    /// Original key chord as written in config before any `--nested-mod` override.
    pub raw_chord: String,
    /// Structured action dispatched by this keybinding.
    pub action: ShellAction,
    /// Concise human-readable summary of `action`.
    pub action_label: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_when_locked: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_when_inhibited: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub repeat: bool,
}

/// Snapshot of a named keybinding mode and its bindings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeybindModeSnapshot {
    pub name: String,
    pub one_shot: bool,
    pub active: bool,
    pub binds: Vec<KeybindEntrySnapshot>,
}

/// Snapshot of the compositor's live keybinding configuration (shell-populated in `leaf`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct KeybindsSnapshot {
    pub active_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quasi_modifier: Option<String>,
    pub quasi_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_mod: Option<String>,
    pub modes: Vec<KeybindModeSnapshot>,
}

/// Build a sorted snapshot of all connected monitors.
#[must_use]
pub fn snapshot_monitors(state: &State) -> Vec<MonitorSnapshot> {
    let mut monitors: Vec<MonitorSnapshot> = state
        .monitors
        .iter()
        .map(|(id, mon)| {
            let active_workspace_name = state
                .workspaces
                .get(mon.active_workspace)
                .map(|ws| ws.name.clone())
                .unwrap_or_default();
            MonitorSnapshot {
                id,
                output_name: mon.output_name.clone(),
                device_name: mon.device_name.clone(),
                is_virtual: mon.is_virtual,
                make: None,
                model: None,
                serial: None,
                geometry: mon.geometry,
                workarea: mon.workarea,
                active_workspace: mon.active_workspace,
                active_workspace_name,
                focused: state.focused_monitor == Some(id),
                mirrors: Vec::new(),
            }
        })
        .collect();
    monitors.sort_by_key(|m| (m.geometry.x, m.geometry.y, m.id.to_ffi()));
    monitors
}

/// Build a snapshot of all workspaces in creation/config order.
#[must_use]
pub fn snapshot_workspaces(state: &State) -> Vec<WorkspaceSnapshot> {
    let focused_ws = state
        .focused_monitor
        .and_then(|mid| state.monitors.get(mid))
        .map(|m| m.active_workspace);

    state
        .workspace_order
        .iter()
        .filter_map(|&ws_id| {
            let ws = state.workspaces.get(ws_id)?;
            let monitor_id = state.monitor_for_workspace(ws_id);
            let monitor_name = monitor_id
                .and_then(|mid| state.monitors.get(mid))
                .map(|m| m.output_name.clone());
            let tiled_count = ws
                .root
                .map_or(0, |root| tree::count_window_leaves(&state.nodes, root));
            let floating_count = ws.floating.len();
            Some(WorkspaceSnapshot {
                id: ws_id,
                name: ws.name.clone(),
                persistent: ws.persistent,
                preferred_output: ws.preferred_output.clone(),
                layout: ws.layout,
                monitor_id,
                monitor_name,
                focused: focused_ws == Some(ws_id),
                window_count: tiled_count + floating_count,
                tiled_count,
                floating_count,
                fullscreen: ws.fullscreen,
                urgent: state.workspace_has_urgent(ws_id),
                navigation_depth: ws.navigation_depth,
                resize_edge: ws.resize_edge,
                visual_active: ws.visual_anchor.is_some(),
            })
        })
        .collect()
}

/// Build a snapshot of managed windows, optionally filtered by workspace name, floating status,
/// Ring membership, and/or HUD membership.
#[must_use]
pub fn snapshot_windows(
    state: &State,
    workspace: Option<&str>,
    floating_only: bool,
    ring_only: bool,
    hud_only: bool,
) -> Vec<WindowSnapshot> {
    if ring_only && hud_only {
        return Vec::new();
    }

    let target_ws_id = match workspace {
        Some(name) => match state.workspace_by_name(name) {
            Some(id) => Some(id),
            None => return Vec::new(),
        },
        None => None,
    };

    if ring_only {
        if target_ws_id.is_some() {
            return Vec::new();
        }
        return state
            .ring
            .iter()
            .filter_map(|&wid| build_ring_window_snapshot(state, wid))
            .collect();
    }

    if hud_only {
        if target_ws_id.is_some() {
            return Vec::new();
        }
        let focused_window = state.derived_focused_window();
        let window_rects = compute_window_rects(state);
        return state
            .hud
            .iter()
            .filter_map(|&wid| build_hud_window_snapshot(state, wid, focused_window, &window_rects))
            .collect();
    }

    let focused_window = state.derived_focused_window();
    let window_rects = match target_ws_id {
        Some(ws_id) => {
            let mut rects = HashMap::new();
            if let Some(mid) = state.monitor_for_workspace(ws_id)
                && let Some(computed) = layout::compute_layout(state, mid)
            {
                insert_layout_window_rects(&computed, &mut rects);
            }
            rects
        }
        None => compute_window_rects(state),
    };

    let mut out = Vec::new();
    for &ws_id in &state.workspace_order {
        if let Some(filter_ws) = target_ws_id
            && ws_id != filter_ws
        {
            continue;
        }
        let Some(ws) = state.workspaces.get(ws_id) else {
            continue;
        };

        if !floating_only && let Some(root) = ws.root {
            for (nid, wid) in tree::collect_window_leaves(&state.nodes, root) {
                if let Some(snap) = build_window_snapshot(
                    state,
                    wid,
                    Some(nid),
                    ws_id,
                    &ws.name,
                    ws.fullscreen,
                    focused_window,
                    &window_rects,
                ) {
                    out.push(snap);
                }
            }
        }

        for &wid in &ws.floating {
            if let Some(snap) = build_window_snapshot(
                state,
                wid,
                None,
                ws_id,
                &ws.name,
                ws.fullscreen,
                focused_window,
                &window_rects,
            ) {
                out.push(snap);
            }
        }
    }

    if target_ws_id.is_none() {
        for &wid in &state.ring {
            if let Some(snap) = build_ring_window_snapshot(state, wid) {
                out.push(snap);
            }
        }
        for &wid in &state.hud {
            if let Some(snap) = build_hud_window_snapshot(state, wid, focused_window, &window_rects)
            {
                out.push(snap);
            }
        }
    }

    out
}

/// Build a snapshot of the HUD visibility, focus, and pinned windows in z-order.
#[must_use]
pub fn snapshot_hud(state: &State) -> HudSnapshot {
    let focused_window = state.derived_focused_window();
    let window_rects = compute_window_rects(state);
    let windows = state
        .hud
        .iter()
        .filter_map(|&wid| build_hud_window_snapshot(state, wid, focused_window, &window_rects))
        .collect();
    HudSnapshot {
        visible: state.hud_visible,
        focused_window: state.hud_focused,
        windows,
    }
}

/// Build a recursive tree snapshot for the named workspace (or the currently active workspace).
/// Returns `None` if an explicit workspace name does not exist.
#[must_use]
pub fn snapshot_tree(state: &State, workspace: Option<&str>) -> Option<TreeSnapshot> {
    let ws_id = match workspace {
        Some(name) => state.workspace_by_name(name)?,
        None => state.active_or_fallback_workspace(),
    };
    let ws = state.workspaces.get(ws_id)?;
    let focused_window = state.derived_focused_window();
    let is_focused_ws = state
        .focused_monitor
        .and_then(|mid| state.monitors.get(mid))
        .is_some_and(|m| m.active_workspace == ws_id);
    let focused_node = if is_focused_ws {
        match ws.focused_target {
            Some(FocusTarget::TiledNode(nid)) => Some(nid),
            _ => None,
        }
    } else {
        None
    };

    let monitor_id = state.monitor_for_workspace(ws_id);
    let workarea = monitor_id
        .and_then(|mid| state.monitors.get(mid))
        .map(|m| m.workarea);

    let computed = monitor_id.and_then(|mid| layout::compute_layout(state, mid));
    let mut leaf_rects = HashMap::new();
    let mut window_rects = HashMap::new();
    if let Some(ref computed) = computed {
        for leaf in &computed.leaves {
            leaf_rects.insert(leaf.node_id, leaf.frame_rect);
        }
        insert_layout_window_rects(computed, &mut window_rects);
    }

    let root = ws.root.and_then(|root_id| {
        build_tree_node(
            state,
            root_id,
            workarea,
            &leaf_rects,
            focused_node,
            focused_window,
        )
    });

    let floating = ws
        .floating
        .iter()
        .filter_map(|&wid| {
            build_window_snapshot(
                state,
                wid,
                None,
                ws_id,
                &ws.name,
                ws.fullscreen,
                focused_window,
                &window_rects,
            )
        })
        .collect();

    Some(TreeSnapshot {
        workspace_id: ws_id,
        workspace_name: ws.name.clone(),
        layout: ws.layout,
        root,
        floating,
    })
}

/// Build a snapshot of the current focus state.
#[must_use]
pub fn snapshot_focused(state: &State) -> FocusedSnapshot {
    let monitor_id = state.focused_monitor;
    let monitor = monitor_id.and_then(|mid| state.monitors.get(mid));
    let monitor_name = monitor.map(|m| m.output_name.clone());
    let workspace_id = monitor.map(|m| m.active_workspace);
    let workspace = workspace_id.and_then(|ws_id| state.workspaces.get(ws_id));
    let workspace_name = workspace.map(|ws| ws.name.clone());
    let target = workspace.and_then(|ws| ws.focused_target);
    let window_id = state.derived_focused_window();
    let hud_focused = window_id.is_some_and(|wid| state.hud_focused == Some(wid));
    let navigation_depth = workspace.and_then(|ws| ws.navigation_depth);
    let resize_edge = workspace.and_then(|ws| ws.resize_edge);
    let visual_active = workspace.is_some_and(|ws| ws.visual_anchor.is_some());

    FocusedSnapshot {
        monitor_id,
        monitor_name,
        workspace_id,
        workspace_name,
        target,
        window_id,
        hud_focused,
        mark: state.mark,
        navigation_depth,
        resize_edge,
        visual_active,
    }
}

/// Build a snapshot of static and ephemeral one-shot window rules.
#[must_use]
pub fn snapshot_rules(state: &State) -> RulesSnapshot {
    RulesSnapshot {
        static_rules: state.static_rules().to_vec(),
        one_shot_rules: state.one_shot_rules().to_vec(),
    }
}

fn insert_layout_window_rects(computed: &WorkspaceLayout, rects: &mut HashMap<WindowId, Rect>) {
    for leaf in &computed.leaves {
        if let LeafContent::Window(wid) = leaf.content {
            rects.insert(wid, leaf.content_rect);
        }
    }
    for fl in &computed.floating {
        rects.insert(fl.window_id, fl.content_rect);
    }
    if let Some(monocle) = computed.monocle_window {
        rects.insert(monocle.window_id, monocle.content_rect);
    }
    if let Some((wid, rect)) = computed.fullscreen {
        rects.insert(wid, rect);
    }
}

fn compute_window_rects(state: &State) -> HashMap<WindowId, Rect> {
    let mut rects = HashMap::new();
    for mid in state.monitors.keys() {
        let Some(computed) = layout::compute_layout(state, mid) else {
            continue;
        };
        insert_layout_window_rects(&computed, &mut rects);
    }
    rects
}

#[allow(clippy::too_many_arguments)]
fn build_window_snapshot(
    state: &State,
    wid: WindowId,
    node_id: Option<NodeId>,
    workspace_id: WorkspaceId,
    workspace_name: &str,
    ws_fullscreen: Option<WindowId>,
    focused_window: Option<WindowId>,
    window_rects: &HashMap<WindowId, Rect>,
) -> Option<WindowSnapshot> {
    let win = state.windows.get(wid)?;
    Some(WindowSnapshot {
        id: wid,
        workspace_id: Some(workspace_id),
        workspace_name: Some(workspace_name.to_string()),
        node_id,
        lifecycle: win.lifecycle,
        floating: win.floating,
        fullscreen: ws_fullscreen == Some(wid),
        focused: focused_window == Some(wid),
        urgent: win.urgent,
        in_ring: false,
        in_hud: false,
        hud_output: None,
        rect: window_rects.get(&wid).copied(),
        meta: win.meta.clone(),
    })
}

fn build_ring_window_snapshot(state: &State, wid: WindowId) -> Option<WindowSnapshot> {
    let win = state.windows.get(wid)?;
    let rect = state
        .ring_monitor
        .filter(|_| state.active_ring_window() == Some(wid))
        .and_then(|mid| layout::compute_layout(state, mid))
        .and_then(|l| {
            l.floating
                .into_iter()
                .find(|f| f.window_id == wid)
                .map(|f| f.frame_rect)
        });
    Some(WindowSnapshot {
        id: wid,
        workspace_id: None,
        workspace_name: None,
        node_id: None,
        lifecycle: win.lifecycle,
        floating: true,
        fullscreen: false,
        focused: state.derived_focused_window() == Some(wid),
        urgent: win.urgent,
        in_ring: true,
        in_hud: false,
        hud_output: None,
        rect,
        meta: win.meta.clone(),
    })
}

fn build_hud_window_snapshot(
    state: &State,
    wid: WindowId,
    focused_window: Option<WindowId>,
    window_rects: &HashMap<WindowId, Rect>,
) -> Option<WindowSnapshot> {
    let win = state.windows.get(wid)?;
    Some(WindowSnapshot {
        id: wid,
        workspace_id: None,
        workspace_name: None,
        node_id: None,
        lifecycle: win.lifecycle,
        floating: true,
        fullscreen: false,
        focused: focused_window == Some(wid),
        urgent: win.urgent,
        in_ring: false,
        in_hud: true,
        hud_output: win.hud_output.clone(),
        rect: window_rects.get(&wid).copied(),
        meta: win.meta.clone(),
    })
}

fn build_tree_node(
    state: &State,
    nid: NodeId,
    workarea: Option<Rect>,
    leaf_rects: &HashMap<NodeId, Rect>,
    focused_node: Option<NodeId>,
    focused_window: Option<WindowId>,
) -> Option<TreeNodeSnapshot> {
    let node = state.nodes.get(nid)?;
    match &node.kind {
        NodeKind::Split { axis, children } => {
            let mut child_snaps = Vec::with_capacity(children.len());
            let mut combined_rect: Option<Rect> = None;
            for ch in children {
                let child_node = build_tree_node(
                    state,
                    ch.node,
                    workarea,
                    leaf_rects,
                    focused_node,
                    focused_window,
                )?;
                if let Some(r) = child_node.rect {
                    combined_rect = Some(match combined_rect {
                        Some(acc) => acc.union(r),
                        None => r,
                    });
                }
                child_snaps.push(TreeSplitChildSnapshot {
                    weight: ch.weight,
                    node: child_node,
                });
            }
            Some(TreeNodeSnapshot {
                id: nid,
                rect: combined_rect.or(workarea),
                kind: TreeNodeKindSnapshot::Split {
                    axis: *axis,
                    children: child_snaps,
                },
            })
        }
        NodeKind::Leaf(LeafContent::Window(wid)) => {
            let wid = *wid;
            let (app_id, title) = state
                .windows
                .get(wid)
                .map(|w| (w.meta.app_id.clone(), w.meta.title.clone()))
                .unwrap_or((None, None));
            Some(TreeNodeSnapshot {
                id: nid,
                rect: leaf_rects.get(&nid).copied(),
                kind: TreeNodeKindSnapshot::Window {
                    window_id: wid,
                    app_id,
                    title,
                    focused: focused_window == Some(wid) || focused_node == Some(nid),
                },
            })
        }
        NodeKind::Leaf(LeafContent::Receptacle) => Some(TreeNodeSnapshot {
            id: nid,
            rect: leaf_rects.get(&nid).copied(),
            kind: TreeNodeKindSnapshot::Receptacle {
                focused: focused_node == Some(nid),
            },
        }),
    }
}
