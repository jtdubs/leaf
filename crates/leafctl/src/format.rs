//! Human-readable and `--json` output formatters for `leafctl`.

use std::fmt::Write as _;

use leaf_core::{
    Direction, FocusTarget, LayoutMode, Rect, SplitAxis, TiledTarget, WindowLifecycle, WindowRule,
    WindowType,
};
use leaf_ipc::{
    FocusedSnapshot, HudSnapshot, InputsSnapshot, IpcEvent, KeybindsSnapshot, LatencyStatsSnapshot,
    MonitorSnapshot, PerfSnapshot, ResponseData, RulesSnapshot, TreeNodeKindSnapshot,
    TreeNodeSnapshot, TreeSnapshot, VersionSnapshot, WindowSnapshot, WorkspaceSnapshot,
};

/// Format a query [`ResponseData`] payload as either pretty JSON or human-readable text.
pub fn format_response_data(data: &ResponseData, json: bool) -> Result<String, serde_json::Error> {
    if json {
        return match data {
            ResponseData::Monitors(v) => serde_json::to_string_pretty(v),
            ResponseData::Monitor(v) => serde_json::to_string_pretty(v),
            ResponseData::Workspaces(v) => serde_json::to_string_pretty(v),
            ResponseData::Windows(v) => serde_json::to_string_pretty(v),
            ResponseData::Hud(v) => serde_json::to_string_pretty(v),
            ResponseData::Tree(v) => serde_json::to_string_pretty(v),
            ResponseData::Focused(v) => serde_json::to_string_pretty(v),
            ResponseData::Rules(v) => serde_json::to_string_pretty(v),
            ResponseData::Inputs(v) => serde_json::to_string_pretty(v),
            ResponseData::Version(v) => serde_json::to_string_pretty(v),
            ResponseData::Keybinds(v) => serde_json::to_string_pretty(v),
            ResponseData::Perf(v) => serde_json::to_string_pretty(v),
            ResponseData::Layout(v) => serde_json::to_string_pretty(v),
        };
    }

    Ok(match data {
        ResponseData::Monitors(monitors) => format_monitors(monitors),
        ResponseData::Monitor(monitor) => format_monitor(monitor),
        ResponseData::Workspaces(workspaces) => format_workspaces(workspaces),
        ResponseData::Windows(windows) => format_windows(windows),
        ResponseData::Hud(hud) => format_hud(hud),
        ResponseData::Tree(tree) => format_tree(tree),
        ResponseData::Focused(focused) => format_focused(focused),
        ResponseData::Rules(rules) => format_rules(rules),
        ResponseData::Inputs(inputs) => format_inputs(inputs),
        ResponseData::Version(version) => format_compositor_version(version),
        ResponseData::Keybinds(keybinds) => format_keybinds(keybinds),
        ResponseData::Perf(perf) => format_perf(perf),
        ResponseData::Layout(layout) => serde_json::to_string_pretty(layout)?,
    })
}

/// Format a single streaming [`IpcEvent`] as either a compact NDJSON line or human-readable line.
pub fn format_event(event: &IpcEvent, json: bool) -> Result<String, serde_json::Error> {
    if json {
        return serde_json::to_string(event);
    }

    Ok(match event {
        IpcEvent::MonitorChanged { monitor_id } => {
            format!("monitor_changed monitor={}", monitor_id.to_ffi())
        }
        IpcEvent::WorkspaceChanged { workspace_id } => {
            format!("workspace_changed workspace={}", workspace_id.to_ffi())
        }
        IpcEvent::FocusChanged {
            monitor_id,
            workspace_id,
            window_id,
        } => {
            let mon = monitor_id.map_or_else(|| "none".to_string(), |id| id.to_ffi().to_string());
            let ws = workspace_id.map_or_else(|| "none".to_string(), |id| id.to_ffi().to_string());
            let win = window_id.map_or_else(|| "none".to_string(), |id| id.to_ffi().to_string());
            format!("focus_changed monitor={mon} workspace={ws} window={win}")
        }
        IpcEvent::WindowChanged { window_id } => {
            format!("window_changed window={}", window_id.to_ffi())
        }
        IpcEvent::ModeChanged { mode } => format!("mode_changed mode={mode}"),
    })
}

fn format_monitor(mon: &MonitorSnapshot) -> String {
    let mut out = String::new();
    let _ = write!(out, "{}", mon.output_name);
    if let Some(ref device_name) = mon.device_name {
        let _ = write!(out, " [{device_name}]");
    }
    if mon.is_virtual {
        out.push_str(" [virtual]");
    }
    let _ = write!(
        out,
        " (id={}) {} workarea={} workspace={}",
        mon.id.to_ffi(),
        format_rect(mon.geometry),
        format_rect(mon.workarea),
        mon.active_workspace_name,
    );
    out
}

fn format_monitors(monitors: &[MonitorSnapshot]) -> String {
    if monitors.is_empty() {
        return "No monitors connected.".to_string();
    }
    let mut out = String::new();
    for (idx, mon) in monitors.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let marker = if mon.focused { '*' } else { ' ' };
        let _ = write!(out, "{marker} {}", mon.output_name);
        if let Some(ref device_name) = mon.device_name {
            let _ = write!(out, " [{device_name}]");
        }
        if mon.is_virtual {
            out.push_str(" [virtual]");
        }
        let _ = write!(
            out,
            " (id={}) {} workarea={} workspace={}",
            mon.id.to_ffi(),
            format_rect(mon.geometry),
            format_rect(mon.workarea),
            mon.active_workspace_name,
        );
        if let Some(ref make) = mon.make {
            let _ = write!(out, " make={make:?}");
        }
        if let Some(ref model) = mon.model {
            let _ = write!(out, " model={model:?}");
        }
        if let Some(ref serial) = mon.serial {
            let _ = write!(out, " serial={serial:?}");
        }
        if !mon.mirrors.is_empty() {
            let _ = write!(out, " mirrors={}", mon.mirrors.join(","));
        }
    }
    out
}

fn format_workspaces(workspaces: &[WorkspaceSnapshot]) -> String {
    if workspaces.is_empty() {
        return "No workspaces.".to_string();
    }
    let mut out = String::new();
    for (idx, ws) in workspaces.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let marker = if ws.focused { '*' } else { ' ' };
        let monitor = ws.monitor_name.as_deref().unwrap_or("hidden");
        let layout = format_layout(ws.layout);
        let _ = write!(
            out,
            "{marker} {} (id={}) layout={layout} monitor={monitor} windows={} (tiled={}, floating={})",
            ws.name,
            ws.id.to_ffi(),
            ws.window_count,
            ws.tiled_count,
            ws.floating_count,
        );
        if ws.persistent {
            out.push_str(" [persistent]");
        }
        if ws.urgent {
            out.push_str(" [urgent]");
        }
        if let Some(pref) = &ws.preferred_output {
            let _ = write!(out, " preferred={pref}");
        }
        if let Some(fs) = ws.fullscreen {
            let _ = write!(out, " fullscreen={}", fs.to_ffi());
        }
    }
    out
}

fn format_windows(windows: &[WindowSnapshot]) -> String {
    if windows.is_empty() {
        return "No windows.".to_string();
    }
    let mut out = String::new();
    for (idx, win) in windows.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let marker = if win.focused { '*' } else { ' ' };
        let layer = if win.floating { "floating" } else { "tiled" };
        let ws_name =
            win.workspace_name
                .as_deref()
                .unwrap_or(if win.in_hud { "hud" } else { "ring" });
        let app_id = win.meta.app_id.as_deref().unwrap_or("-");
        let title = win.meta.title.as_deref().unwrap_or("");
        let _ = write!(
            out,
            "{marker} id={} ws={ws_name} [{layer}]",
            win.id.to_ffi(),
        );
        if win.in_ring {
            out.push_str(" [ring]");
        }
        if win.in_hud {
            out.push_str(" [hud]");
            if let Some(ref output) = win.hud_output {
                let _ = write!(out, " output={output}");
            }
        }
        if win.urgent {
            out.push_str(" [urgent]");
        }
        if win.fullscreen {
            out.push_str(" [fullscreen]");
        }
        if win.lifecycle == WindowLifecycle::Pending {
            out.push_str(" [pending]");
        }
        if let Some(rect) = win.rect {
            let _ = write!(out, " {}", format_rect(rect));
        }
        let _ = write!(out, " {app_id}");
        if let Some(ref tag) = win.meta.tag {
            let _ = write!(out, " tag={tag:?}");
        }
        if !title.is_empty() {
            let _ = write!(out, " \"{title}\"");
        }
    }
    out
}

fn format_hud(hud: &HudSnapshot) -> String {
    let visibility = if hud.visible { "visible" } else { "hidden" };
    let focused = hud
        .focused_window
        .map_or_else(|| "none".to_string(), |id| id.to_ffi().to_string());
    let mut out = format!(
        "HUD: {visibility} (focused={focused}, windows={})",
        hud.windows.len()
    );
    if hud.windows.is_empty() {
        out.push_str("\n  (empty)");
    } else {
        out.push('\n');
        out.push_str(&format_windows(&hud.windows));
    }
    out
}

fn format_tree(tree: &TreeSnapshot) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "Workspace {} (id={}, layout={})",
        tree.workspace_name,
        tree.workspace_id.to_ffi(),
        format_layout(tree.layout),
    );

    match &tree.root {
        Some(root) => {
            out.push('\n');
            write_tree_node(&mut out, root, "", true, None);
        }
        None => {
            out.push_str("\n  (empty)");
        }
    }

    if !tree.floating.is_empty() {
        out.push_str("\nFloating:");
        for win in &tree.floating {
            out.push('\n');
            let marker = if win.focused { '*' } else { ' ' };
            let app_id = win.meta.app_id.as_deref().unwrap_or("-");
            let title = win.meta.title.as_deref().unwrap_or("");
            let _ = write!(out, " {marker} Window {} {app_id}", win.id.to_ffi());
            if !title.is_empty() {
                let _ = write!(out, " \"{title}\"");
            }
            if let Some(rect) = win.rect {
                let _ = write!(out, " {}", format_rect(rect));
            }
        }
    }

    out
}

fn write_tree_node(
    out: &mut String,
    node: &TreeNodeSnapshot,
    prefix: &str,
    is_last: bool,
    share_pct: Option<f32>,
) {
    let branch = if prefix.is_empty() {
        ""
    } else if is_last {
        "└── "
    } else {
        "├── "
    };
    let rect_str = node
        .rect
        .map_or_else(String::new, |r| format!(" {}", format_rect(r)));
    let share_str = share_pct.map_or_else(String::new, |pct| format!(" ({pct:.0}%)"));

    match &node.kind {
        TreeNodeKindSnapshot::Split { axis, children } => {
            let axis_str = match axis {
                SplitAxis::Horizontal => "horizontal",
                SplitAxis::Vertical => "vertical",
            };
            let _ = write!(
                out,
                "{prefix}{branch}Split id={} ({axis_str}, {} children){share_str}{rect_str}",
                node.id.to_ffi(),
                children.len(),
            );
            let child_prefix = if prefix.is_empty() {
                "  ".to_string()
            } else if is_last {
                format!("{prefix}    ")
            } else {
                format!("{prefix}│   ")
            };
            let total_w: f32 = children.iter().map(|ch| ch.weight).sum();
            let last_idx = children.len().saturating_sub(1);
            for (idx, child) in children.iter().enumerate() {
                let pct = if total_w > 0.0 {
                    Some((child.weight / total_w) * 100.0)
                } else {
                    None
                };
                out.push('\n');
                write_tree_node(out, &child.node, &child_prefix, idx == last_idx, pct);
            }
        }
        TreeNodeKindSnapshot::Window {
            window_id,
            app_id,
            title,
            focused,
        } => {
            let focus_tag = if *focused { " *" } else { "" };
            let app = app_id.as_deref().unwrap_or("-");
            let _ = write!(
                out,
                "{prefix}{branch}Window id={} (node={}) {app}",
                window_id.to_ffi(),
                node.id.to_ffi(),
            );
            if let Some(t) = title.as_deref().filter(|s| !s.is_empty()) {
                let _ = write!(out, " \"{t}\"");
            }
            let _ = write!(out, "{share_str}{rect_str}{focus_tag}");
        }
        TreeNodeKindSnapshot::Receptacle { focused } => {
            let focus_tag = if *focused { " *" } else { "" };
            let _ = write!(
                out,
                "{prefix}{branch}Receptacle node={}{share_str}{rect_str}{focus_tag}",
                node.id.to_ffi(),
            );
        }
    }
}

fn format_focused(focused: &FocusedSnapshot) -> String {
    let monitor = match (&focused.monitor_name, focused.monitor_id) {
        (Some(name), Some(id)) => format!("{name} (id={})", id.to_ffi()),
        _ => "none".to_string(),
    };
    let workspace = match (&focused.workspace_name, focused.workspace_id) {
        (Some(name), Some(id)) => format!("{name} (id={})", id.to_ffi()),
        _ => "none".to_string(),
    };
    let target = match focused.target {
        Some(FocusTarget::TiledNode(id)) => format!("tiled-node {}", id.to_ffi()),
        Some(FocusTarget::TiledSlice { parent, start, end }) => {
            format!("tiled-slice {}[{start}..{end}]", parent.to_ffi())
        }
        Some(FocusTarget::Floating(id)) => format!("floating-window {}", id.to_ffi()),
        None => "none".to_string(),
    };
    let window = focused
        .window_id
        .map_or_else(|| "none".to_string(), |id| id.to_ffi().to_string());

    let mut out = format!(
        "monitor:   {monitor}\nworkspace: {workspace}\ntarget:    {target}\nwindow:    {window}"
    );
    if focused.hud_focused {
        out.push_str("\nhud:       focused");
    }
    if let Some(mark) = focused.mark {
        let mark_str = match mark.target {
            TiledTarget::Node(id) => {
                format!("node {} (ws={})", id.to_ffi(), mark.workspace_id.to_ffi())
            }
            TiledTarget::Slice { parent, start, end } => {
                format!(
                    "slice {}[{start}..{end}] (ws={})",
                    parent.to_ffi(),
                    mark.workspace_id.to_ffi()
                )
            }
        };
        let _ = write!(out, "\nmark:      {mark_str}");
    }
    if let Some(depth) = focused.navigation_depth {
        let _ = write!(out, "\ndepth:     {depth}");
    }
    if let Some(edge) = focused.resize_edge {
        let _ = write!(out, "\nresize:    {}", format_direction(edge));
    }
    if focused.visual_active {
        out.push_str("\nvisual:    active");
    }
    out
}

fn format_rules(rules: &RulesSnapshot) -> String {
    let mut out = String::new();
    out.push_str("Static rules:");
    if rules.static_rules.is_empty() {
        out.push_str("\n  (none)");
    } else {
        for (idx, rule) in rules.static_rules.iter().enumerate() {
            let _ = write!(out, "\n  [{}] {}", idx + 1, format_rule(rule));
        }
    }

    out.push_str("\nOne-shot rules:");
    if rules.one_shot_rules.is_empty() {
        out.push_str("\n  (none)");
    } else {
        for (idx, rule) in rules.one_shot_rules.iter().enumerate() {
            let _ = write!(out, "\n  [{}] {}", idx + 1, format_rule(rule));
        }
    }
    out
}

fn format_inputs(inputs: &InputsSnapshot) -> String {
    let kb = &inputs.keyboard;
    let layouts = if kb.layouts.is_empty() {
        "(none)".to_string()
    } else {
        kb.layouts
            .iter()
            .enumerate()
            .map(|(idx, name)| {
                if idx as u32 == kb.active_layout_index {
                    format!("[{idx}] {name} *")
                } else {
                    format!("[{idx}] {name}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = format!(
        "keyboard:\n  active-layout: {} ({})\n  layouts:       {layouts}\ndevices:",
        kb.active_layout_name, kb.active_layout_index
    );
    if inputs.devices.is_empty() {
        out.push_str("\n  (none)");
    } else {
        let sys_w = inputs
            .devices
            .iter()
            .map(|d| d.sysname.len())
            .max()
            .unwrap_or(0);
        let kind_w = inputs
            .devices
            .iter()
            .map(|d| d.kind.len())
            .max()
            .unwrap_or(0);
        for dev in &inputs.devices {
            let _ = write!(
                out,
                "\n  {:<sys_w$}  {:<kind_w$}  {:?}",
                dev.sysname, dev.kind, dev.name
            );
            if let (Some(vid), Some(pid)) = (dev.vendor_id, dev.product_id) {
                let _ = write!(out, "  ({vid:04x}:{pid:04x})");
            }
            if !dev.capabilities.is_empty() {
                let _ = write!(out, "  [{}]", dev.capabilities.join(", "));
            }
        }
    }
    out
}

/// Format `leafctl version` output (client + optional running compositor version).
pub fn format_version_summary(
    leafctl: &VersionSnapshot,
    leaf: Option<&VersionSnapshot>,
    json: bool,
) -> Result<String, serde_json::Error> {
    if json {
        return serde_json::to_string_pretty(&serde_json::json!({
            "leafctl": leafctl,
            "leaf": leaf,
        }));
    }

    let compositor = leaf.map_or("not running", |v| v.full.as_str());
    Ok(format!("leafctl {}\nleaf    {compositor}", leafctl.full))
}

fn format_compositor_version(version: &VersionSnapshot) -> String {
    format!("leaf {}", version.full)
}

fn format_latency_stats(label: &str, stats: &LatencyStatsSnapshot) -> String {
    if stats.samples == 0 {
        format!("  {label:<18} (no samples)")
    } else {
        format!(
            "  {label:<18} p50={:>6}us  p95={:>6}us  p99={:>6}us  max={:>6}us  (n={})",
            stats.p50_us, stats.p95_us, stats.p99_us, stats.max_us, stats.samples
        )
    }
}

fn format_perf(perf: &PerfSnapshot) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Perf telemetry (rolling window={})",
        perf.window_capacity
    );
    let _ = writeln!(
        out,
        "{}",
        format_latency_stats("event->flush", &perf.event_to_flush)
    );

    if perf.outputs.is_empty() {
        out.push_str("(no outputs recorded yet)");
        return out;
    }

    for output in &perf.outputs {
        let hz = f64::from(output.refresh_mhz) / 1000.0;
        let _ = writeln!(
            out,
            "\nOutput {} ({hz:.2} Hz, vrr={})",
            output.output_name,
            if output.vrr_active { "on" } else { "off" }
        );
        let _ = writeln!(
            out,
            "  frames={}  empty={}  primary_scanout={}  overlay_scanout={}",
            output.frames_presented,
            output.empty_damage_frames,
            output.primary_scanout_frames,
            output.overlay_scanout_frames
        );
        let _ = writeln!(
            out,
            "  cursor_only={}  cursor_locked_commits={}  vblank_throttled={}  missed_deadlines={}",
            output.cursor_only_flips,
            output.cursor_locked_out_commits,
            output.vblank_throttled,
            output.missed_deadlines
        );
        let _ = writeln!(
            out,
            "{}",
            format_latency_stats("scene_assembly", &output.scene_assembly)
        );
        let _ = writeln!(
            out,
            "{}",
            format_latency_stats("render_frame", &output.render_frame)
        );
        let _ = writeln!(
            out,
            "{}",
            format_latency_stats("queue_frame", &output.queue_frame)
        );
        let _ = writeln!(
            out,
            "{}",
            format_latency_stats("sync_wait", &output.sync_wait)
        );
        let _ = writeln!(
            out,
            "{}",
            format_latency_stats("commit->render", &output.commit_to_render)
        );
        let _ = writeln!(
            out,
            "{}",
            format_latency_stats("render->vblank", &output.render_to_vblank)
        );
        let _ = writeln!(
            out,
            "{}",
            format_latency_stats("commit->vblank", &output.commit_to_vblank)
        );
    }

    out.trim_end().to_string()
}

fn format_keybinds(keybinds: &KeybindsSnapshot) -> String {
    let mut out = String::new();
    let _ = write!(out, "Active mode: {}", keybinds.active_mode);
    if let Some(ref qm) = keybinds.quasi_modifier {
        let _ = write!(out, " | Quasi-mode: {qm} -> {}", keybinds.quasi_mode);
    }
    if let Some(ref nm) = keybinds.nested_mod {
        let _ = write!(out, " | Nested mod: {nm}");
    }

    if keybinds.modes.is_empty() {
        out.push_str("\n(no keybinding modes configured)");
        return out;
    }

    for mode in &keybinds.modes {
        let mut flags = Vec::new();
        if mode.active {
            flags.push("active");
        }
        if mode.one_shot {
            flags.push("one-shot");
        }
        let suffix = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(", "))
        };
        let _ = write!(out, "\n\nMode \"{}\"{suffix}:", mode.name);

        if mode.binds.is_empty() {
            out.push_str("\n  (no bindings)");
            continue;
        }

        let chord_width = mode
            .binds
            .iter()
            .map(|b| b.chord.len())
            .max()
            .unwrap_or(0)
            .clamp(8, 28);

        for bind in &mode.binds {
            let mut badges = Vec::new();
            if bind.allow_when_locked {
                badges.push("locked");
            }
            if bind.allow_when_inhibited {
                badges.push("inhibited");
            }
            if bind.repeat {
                badges.push("repeat");
            }
            let badge_str = if badges.is_empty() {
                String::new()
            } else {
                format!("  [{}]", badges.join(", "))
            };
            let _ = write!(
                out,
                "\n  {:<chord_width$}  {}{badge_str}",
                bind.chord, bind.action_label,
            );
        }
    }

    out
}

fn format_rule(rule: &WindowRule) -> String {
    let mut match_parts = Vec::new();
    if let Some(v) = &rule.matcher.app_id {
        match_parts.push(format!("app-id={v}"));
    }
    if let Some(v) = &rule.matcher.title {
        match_parts.push(format!("title={v}"));
    }
    if let Some(v) = &rule.matcher.class {
        match_parts.push(format!("class={v}"));
    }
    if let Some(v) = &rule.matcher.instance {
        match_parts.push(format!("instance={v}"));
    }
    if let Some(v) = &rule.matcher.role {
        match_parts.push(format!("role={v}"));
    }
    if let Some(v) = &rule.matcher.tag {
        match_parts.push(format!("tag={v}"));
    }
    if let Some(wt) = rule.matcher.window_type {
        match_parts.push(format!("window-type={}", format_window_type(wt)));
    }
    if let Some(xw) = rule.matcher.is_xwayland {
        match_parts.push(format!("xwayland={xw}"));
    }
    let matcher = if match_parts.is_empty() {
        "*".to_string()
    } else {
        match_parts.join(" ")
    };

    let mut action_parts = Vec::new();
    if let Some(v) = rule.action.floating {
        action_parts.push(format!("floating={v}"));
    }
    if let Some(v) = rule.action.fullscreen {
        action_parts.push(format!("fullscreen={v}"));
    }
    if let Some(v) = rule.action.focus {
        action_parts.push(format!("focus={v}"));
    }
    if let Some(v) = rule.action.ring {
        action_parts.push(format!("ring={v}"));
    }
    if let Some(v) = rule.action.hud {
        action_parts.push(format!("hud={v}"));
    }
    if let Some(ws) = &rule.action.workspace {
        action_parts.push(format!("workspace={ws}"));
    }
    if let Some(size) = rule.action.size {
        action_parts.push(format!("size={}x{}", size.width, size.height));
    }
    if let Some(rect) = rule.action.floating_rect {
        action_parts.push(format!("floating-rect={}", format_rect(rect)));
    }
    if let Some(border) = rule.action.border {
        let s = match border {
            leaf_core::WindowBorder::None => "none".to_string(),
            leaf_core::WindowBorder::Pixel(w) => format!("pixel:{w}"),
        };
        action_parts.push(format!("border={s}"));
    }
    if let Some(inhibit) = rule.action.inhibit_idle {
        let s = match inhibit {
            leaf_core::InhibitIdleRule::None => "none",
            leaf_core::InhibitIdleRule::Visible => "visible",
            leaf_core::InhibitIdleRule::Focus => "focus",
            leaf_core::InhibitIdleRule::Fullscreen => "fullscreen",
            leaf_core::InhibitIdleRule::Open => "open",
        };
        action_parts.push(format!("inhibit-idle={s}"));
    }
    if let Some(nid) = rule.action.target_receptacle {
        action_parts.push(format!("receptacle={}", nid.to_ffi()));
    }
    let action = if action_parts.is_empty() {
        "(no-op)".to_string()
    } else {
        action_parts.join(" ")
    };

    format!("match({matcher}) => {action}")
}

fn format_rect(rect: Rect) -> String {
    format!("{}x{}+{}+{}", rect.width, rect.height, rect.x, rect.y)
}

const fn format_layout(layout: LayoutMode) -> &'static str {
    match layout {
        LayoutMode::Tiled => "tiled",
        LayoutMode::Monocle => "monocle",
    }
}

const fn format_direction(dir: Direction) -> &'static str {
    match dir {
        Direction::North => "north",
        Direction::South => "south",
        Direction::East => "east",
        Direction::West => "west",
    }
}

const fn format_window_type(wt: WindowType) -> &'static str {
    match wt {
        WindowType::Normal => "normal",
        WindowType::Dialog => "dialog",
        WindowType::Utility => "utility",
        WindowType::Popup => "popup",
        WindowType::Splash => "splash",
        WindowType::Toolbar => "toolbar",
    }
}

#[cfg(test)]
mod tests {
    use leaf_core::{CoreConfig, CoreEvent, State, WindowMeta};
    use leaf_ipc::{Query, execute_query};

    use super::*;

    #[test]
    fn format_human_and_json_outputs() {
        let mut state = State::new(CoreConfig::default());
        state.on_monitor_added(
            "DP-1".to_string(),
            Rect::new(0, 0, 1920, 1080),
            Rect::new(0, 0, 1920, 1080),
        );
        let (w1, _) = state.on_window_pending(WindowMeta {
            app_id: Some("alacritty".to_string()),
            title: Some("shell".to_string()),
            ..Default::default()
        });
        state
            .apply(CoreEvent::WindowActivated { window_id: w1 })
            .unwrap();

        for query in [
            Query::Monitors,
            Query::Workspaces,
            Query::Windows {
                workspace: None,
                floating_only: false,
                ring_only: false,
                hud_only: false,
            },
            Query::Hud,
            Query::Tree { workspace: None },
            Query::Focused,
            Query::Rules,
        ] {
            let resp = execute_query(&state, &query);
            let data = resp.data.expect("query returns data");
            let human = format_response_data(&data, false).unwrap();
            assert!(!human.is_empty());

            let json = format_response_data(&data, true).unwrap();
            let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert!(!parsed.is_null());
        }

        let ev = IpcEvent::ModeChanged {
            mode: "leader".to_string(),
        };
        assert_eq!(
            format_event(&ev, false).unwrap(),
            "mode_changed mode=leader"
        );
        assert_eq!(
            format_event(&ev, true).unwrap(),
            "{\"event\":\"mode_changed\",\"mode\":\"leader\"}"
        );

        let perf_data = ResponseData::Perf(PerfSnapshot {
            window_capacity: 512,
            event_to_flush: LatencyStatsSnapshot {
                samples: 4,
                p50_us: 120,
                p95_us: 250,
                p99_us: 300,
                max_us: 310,
            },
            outputs: vec![leaf_ipc::OutputPerfSnapshot {
                output_name: "DP-1".to_string(),
                refresh_mhz: 144_000,
                vrr_active: true,
                frames_presented: 100,
                ..Default::default()
            }],
        });
        let perf_human = format_response_data(&perf_data, false).unwrap();
        assert!(perf_human.contains("Output DP-1 (144.00 Hz, vrr=on)"));
        assert!(perf_human.contains("event->flush"));
        let perf_json = format_response_data(&perf_data, true).unwrap();
        let parsed_perf: PerfSnapshot = serde_json::from_str(&perf_json).unwrap();
        assert_eq!(parsed_perf.outputs[0].output_name, "DP-1");

        let inputs_data = ResponseData::Inputs(InputsSnapshot {
            keyboard: leaf_ipc::KeyboardInputSnapshot {
                active_layout_index: 1,
                active_layout_name: "German".to_string(),
                layouts: vec!["English (US)".to_string(), "German".to_string()],
            },
            devices: vec![leaf_ipc::InputDeviceSnapshot {
                sysname: "event3".to_string(),
                name: "USB Optical Mouse".to_string(),
                kind: "pointer".to_string(),
                capabilities: vec!["pointer".to_string()],
                vendor_id: Some(0x046d),
                product_id: Some(0xc077),
            }],
        });
        let human = format_response_data(&inputs_data, false).unwrap();
        assert!(human.contains("German (1)"));
        assert!(human.contains("[1] German *"));
        assert!(human.contains("USB Optical Mouse"));
        assert!(human.contains("046d:c077"));
        let json = format_response_data(&inputs_data, true).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["keyboard"]["active_layout_index"], 1);
        assert_eq!(parsed["keyboard"]["active_layout_name"], "German");
        assert_eq!(parsed["devices"][0]["name"], "USB Optical Mouse");

        // Verify MonitorSnapshot.mirrors, device_name, and EDID metadata render in both human and JSON output.
        let mut mon_snaps = leaf_ipc::snapshot_monitors(&state);
        mon_snaps[0].device_name = Some("desk-oled".to_string());
        mon_snaps[0].make = Some("GSM".to_string());
        mon_snaps[0].model = Some("LG TV SSCR2".to_string());
        mon_snaps[0].serial = Some("0x01010101".to_string());
        mon_snaps[0].mirrors = vec!["HDMI-A-1".to_string(), "DP-2".to_string()];
        let mon_data = ResponseData::Monitors(mon_snaps);
        let mon_human = format_response_data(&mon_data, false).unwrap();
        assert!(mon_human.contains("[desk-oled]"));
        assert!(mon_human.contains(r#"make="GSM""#));
        assert!(mon_human.contains(r#"model="LG TV SSCR2""#));
        assert!(mon_human.contains(r#"serial="0x01010101""#));
        assert!(mon_human.contains("mirrors=HDMI-A-1,DP-2"));
        let mon_json = format_response_data(&mon_data, true).unwrap();
        let mon_parsed: serde_json::Value = serde_json::from_str(&mon_json).unwrap();
        assert_eq!(mon_parsed[0]["device_name"], "desk-oled");
        assert_eq!(mon_parsed[0]["make"], "GSM");
        assert_eq!(mon_parsed[0]["model"], "LG TV SSCR2");
        assert_eq!(mon_parsed[0]["serial"], "0x01010101");
        assert_eq!(mon_parsed[0]["mirrors"][0], "HDMI-A-1");
        assert_eq!(mon_parsed[0]["mirrors"][1], "DP-2");

        // Verify VersionSnapshot & KeybindsSnapshot human + JSON formatting.
        let ver = VersionSnapshot {
            version: "0.1.0".to_string(),
            git_commit: Some("abc1234".to_string()),
            full: "0.1.0 (abc1234)".to_string(),
        };
        let summary_online = format_version_summary(&ver, Some(&ver), false).unwrap();
        assert_eq!(
            summary_online,
            "leafctl 0.1.0 (abc1234)\nleaf    0.1.0 (abc1234)"
        );
        let summary_offline = format_version_summary(&ver, None, false).unwrap();
        assert_eq!(
            summary_offline,
            "leafctl 0.1.0 (abc1234)\nleaf    not running"
        );
        let summary_json: serde_json::Value =
            serde_json::from_str(&format_version_summary(&ver, None, true).unwrap()).unwrap();
        assert_eq!(summary_json["leafctl"]["version"], "0.1.0");
        assert_eq!(summary_json["leafctl"]["git_commit"], "abc1234");
        assert!(summary_json["leaf"].is_null());

        let ver_query_human = format_response_data(&ResponseData::Version(ver), false).unwrap();
        assert_eq!(ver_query_human, "leaf 0.1.0 (abc1234)");

        use leaf_core::{CoreAction, FocusDirection};
        use leaf_ipc::{KeybindEntrySnapshot, KeybindModeSnapshot, ShellAction};

        let kb_data = ResponseData::Keybinds(KeybindsSnapshot {
            active_mode: "default".to_string(),
            quasi_modifier: Some("Alt".to_string()),
            quasi_mode: "layout".to_string(),
            nested_mod: Some("Alt".to_string()),
            modes: vec![
                KeybindModeSnapshot {
                    name: "default".to_string(),
                    one_shot: false,
                    active: true,
                    binds: vec![KeybindEntrySnapshot {
                        chord: "Alt+Print".to_string(),
                        raw_chord: "Mod4+Print".to_string(),
                        action: ShellAction::Spawn {
                            argv: vec!["grim".to_string()],
                        },
                        action_label: "spawn grim".to_string(),
                        allow_when_locked: true,
                        allow_when_inhibited: false,
                        repeat: false,
                    }],
                },
                KeybindModeSnapshot {
                    name: "layout".to_string(),
                    one_shot: false,
                    active: false,
                    binds: vec![KeybindEntrySnapshot {
                        chord: "h".to_string(),
                        raw_chord: "h".to_string(),
                        action: ShellAction::Core(CoreAction::Focus {
                            direction: FocusDirection::West,
                        }),
                        action_label: "focus-direction west".to_string(),
                        allow_when_locked: false,
                        allow_when_inhibited: false,
                        repeat: true,
                    }],
                },
            ],
        });
        let kb_human = format_response_data(&kb_data, false).unwrap();
        assert!(
            kb_human.contains("Active mode: default | Quasi-mode: Alt -> layout | Nested mod: Alt")
        );
        assert!(kb_human.contains("Mode \"default\" [active]:"));
        assert!(kb_human.contains("Alt+Print"));
        assert!(kb_human.contains("spawn grim  [locked]"));
        assert!(kb_human.contains("Mode \"layout\":"));
        assert!(kb_human.contains("focus-direction west  [repeat]"));
        let kb_json: serde_json::Value =
            serde_json::from_str(&format_response_data(&kb_data, true).unwrap()).unwrap();
        assert_eq!(kb_json["active_mode"], "default");
        assert_eq!(kb_json["modes"][0]["binds"][0]["raw_chord"], "Mod4+Print");
    }

    #[test]
    fn formats_window_and_rule_tags_including_spaces() {
        use leaf_core::{RuleAction, RuleMatcher};

        let mut state = State::new(CoreConfig::default());
        state.on_monitor_added(
            "DP-1".to_string(),
            Rect::new(0, 0, 1920, 1080),
            Rect::new(0, 0, 1920, 1080),
        );
        let (w1, _) = state.on_window_pending(WindowMeta {
            app_id: Some("org.mozilla.Thunderbird".to_string()),
            title: Some("Compose".to_string()),
            tag: Some("e-mail composer".to_string()),
            ..Default::default()
        });
        state.apply_event(CoreEvent::WindowActivated { window_id: w1 });

        let win_snaps = leaf_ipc::snapshot_windows(&state, None, false, false, false);
        let formatted_win = format_windows(&win_snaps);
        assert!(
            formatted_win.contains("tag=\"e-mail composer\""),
            "expected quoted tag with spaces in format_windows, got: {formatted_win}"
        );

        let rules_snap = RulesSnapshot {
            static_rules: vec![WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("^org\\.mozilla\\.Thunderbird$".to_string()),
                    tag: Some("^e-mail composer$".to_string()),
                    ..Default::default()
                },
                action: RuleAction {
                    floating: Some(true),
                    ..Default::default()
                },
                one_shot: false,
            }],
            one_shot_rules: Vec::new(),
        };
        let formatted_rules = format_rules(&rules_snap);
        assert!(
            formatted_rules.contains("tag=^e-mail composer$"),
            "expected tag matcher in format_rules, got: {formatted_rules}"
        );
    }

    #[test]
    fn virtual_monitor_and_single_monitor_formatting() {
        let mut state = State::new(CoreConfig::default());
        state.on_monitor_added(
            "DP-1".to_string(),
            Rect::new(0, 0, 1920, 1080),
            Rect::new(0, 0, 1920, 1080),
        );
        state.on_virtual_monitor_added(
            "VIRTUAL-1".to_string(),
            Rect::new(1920, 0, 2560, 1440),
            Rect::new(1920, 0, 2560, 1440),
        );

        let snaps = leaf_ipc::snapshot_monitors(&state);
        assert_eq!(snaps.len(), 2);

        let list_text = format_response_data(&ResponseData::Monitors(snaps.clone()), false)
            .expect("format monitors text");
        let lines: Vec<&str> = list_text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("DP-1"));
        assert!(!lines[0].contains("[virtual]"));
        assert!(lines[1].contains("VIRTUAL-1 [virtual]"));
        assert!(lines[1].contains("2560x1440+1920+0"));

        let single_text = format_response_data(&ResponseData::Monitor(snaps[1].clone()), false)
            .expect("format single monitor text");
        assert!(single_text.contains("VIRTUAL-1 [virtual]"));
        assert!(single_text.contains("2560x1440+1920+0"));
        assert!(single_text.contains("workspace="));

        let single_json = format_response_data(&ResponseData::Monitor(snaps[1].clone()), true)
            .expect("format single monitor json");
        let parsed: MonitorSnapshot = serde_json::from_str(&single_json).expect("valid JSON");
        assert_eq!(parsed.output_name, "VIRTUAL-1");
        assert!(parsed.is_virtual);
    }
}
