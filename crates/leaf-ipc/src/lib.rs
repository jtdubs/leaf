//! `leaf-ipc`: 100% pure NDJSON IPC wire protocol, shell actions, and state snapshots.
//!
//! Depends only on `leaf-core` and pure serialization crates (zero Smithay/Wayland dependencies).

pub mod action;
pub mod protocol;
pub mod snapshot;

pub use action::{ShellAction, XkbLayoutTarget, format_shell_action};
pub use leaf_core;
pub use protocol::{
    EventKind, IpcEvent, OutputModeSpec, ProtocolError, Query, Request, Response, ResponseData,
    decode_line, encode_line, execute_query,
};
pub use snapshot::{
    FocusedSnapshot, HudSnapshot, InputDeviceSnapshot, InputsSnapshot, KeybindEntrySnapshot,
    KeybindModeSnapshot, KeybindsSnapshot, KeyboardInputSnapshot, LatencyStatsSnapshot,
    MonitorSnapshot, OutputPerfSnapshot, PerfSnapshot, RulesSnapshot, TreeNodeKindSnapshot,
    TreeNodeSnapshot, TreeSnapshot, TreeSplitChildSnapshot, VersionSnapshot, WindowSnapshot,
    WorkspaceSnapshot, snapshot_focused, snapshot_hud, snapshot_monitors, snapshot_rules,
    snapshot_tree, snapshot_windows, snapshot_workspaces,
};

/// Cargo package version (SemVer).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Optional short VCS commit SHA captured at build time (via `LEAF_GIT_SHA`, `git`, or `jj`).
pub const GIT_COMMIT: Option<&str> = option_env!("LEAF_BUILD_GIT_SHA");

/// Full human-readable version string (`"<version> (<sha>)"` or `"<version>"`).
pub const VERSION_STRING: &str = env!("LEAF_BUILD_VERSION_STRING");

/// Construct a [`VersionSnapshot`] for the currently executing binary.
#[must_use]
pub fn current_version_snapshot() -> VersionSnapshot {
    VersionSnapshot {
        version: VERSION.to_string(),
        git_commit: GIT_COMMIT.map(str::to_string),
        full: VERSION_STRING.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use leaf_core::{
        CoreAction, CoreConfig, CoreEvent, CoreIpcEvent, Direction, FocusDirection, LayoutMode,
        Rect, RuleAction, RuleMatcher, State, WindowMeta, WindowRule,
    };

    use super::*;

    fn populated_state() -> State {
        let mut state = State::new(CoreConfig::default());
        let (_m1, _) = state.on_monitor_added(
            "DP-1".to_string(),
            Rect::new(0, 0, 1920, 1080),
            Rect::new(0, 32, 1920, 1048),
        );
        let (w1, _) = state.on_window_pending(WindowMeta {
            app_id: Some("alacritty".to_string()),
            title: Some("term-1".to_string()),
            ..Default::default()
        });
        state
            .apply(CoreEvent::WindowActivated { window_id: w1 })
            .unwrap();

        let (w2, _) = state.on_window_pending(WindowMeta {
            app_id: Some("firefox".to_string()),
            title: Some("Browser".to_string()),
            ..Default::default()
        });
        state
            .apply(CoreEvent::WindowActivated { window_id: w2 })
            .unwrap();

        state
            .apply(CoreAction::AddOneShotRule {
                rule: WindowRule {
                    matcher: RuleMatcher {
                        app_id: Some("pavucontrol".to_string()),
                        ..Default::default()
                    },
                    action: RuleAction {
                        floating: Some(true),
                        ..Default::default()
                    },
                    one_shot: true,
                },
            })
            .unwrap();

        state
    }

    #[test]
    fn request_is_mutating_classification() {
        assert!(!Request::Query(Query::Monitors).is_mutating());
        assert!(!Request::Query(Query::Focused).is_mutating());
        assert!(!Request::Subscribe(vec![EventKind::Workspace, EventKind::Focus]).is_mutating());
        assert!(
            !Request::LayoutSave {
                workspace: None,
                all: false,
                with_apps: false,
            }
            .is_mutating()
        );

        assert!(Request::Action(ShellAction::ReloadConfig).is_mutating());
        assert!(Request::Action(ShellAction::Exit).is_mutating());
        assert!(
            Request::Action(ShellAction::Core(CoreAction::Focus {
                direction: FocusDirection::West,
            }))
            .is_mutating()
        );
        let state = populated_state();
        let template = state.export_layout(Some("1")).unwrap();
        let restore_req = Request::LayoutRestore {
            template: template.clone(),
            workspace: Some("2".to_string()),
            spawn: false,
            replace: true,
        };
        assert!(restore_req.is_mutating());
        let line = encode_line(&restore_req).unwrap();
        assert_eq!(decode_line::<Request>(&line).unwrap(), restore_req);

        let layout_resp = Response::ok(ResponseData::Layout(template));
        let resp_line = encode_line(&layout_resp).unwrap();
        assert_eq!(decode_line::<Response>(&resp_line).unwrap(), layout_resp);
    }

    #[test]
    fn subscribe_request_matches_documented_wire_format() {
        let req = Request::Subscribe(vec![
            EventKind::Workspace,
            EventKind::Focus,
            EventKind::Window,
        ]);
        let line = encode_line(&req).unwrap();
        assert_eq!(
            line,
            "{\"subscribe\":[\"workspace\",\"focus\",\"window\"]}\n"
        );
        let decoded: Request = decode_line(&line).unwrap();
        assert_eq!(decoded, req);
    }

    #[test]
    fn response_wire_format_and_roundtrip() {
        let ok_empty = Response::ok_empty();
        let line = encode_line(&ok_empty).unwrap();
        assert_eq!(line, "{\"ok\":true}\n");
        assert!(!line.contains("changed"));
        assert_eq!(decode_line::<Response>(&line).unwrap(), ok_empty);

        let ok_changed = Response::ok_action(true);
        let changed_line = encode_line(&ok_changed).unwrap();
        assert_eq!(changed_line, "{\"ok\":true,\"changed\":true}\n");
        assert_eq!(decode_line::<Response>(&changed_line).unwrap(), ok_changed);

        let ok_noop = Response::ok_action(false);
        let noop_line = encode_line(&ok_noop).unwrap();
        assert_eq!(noop_line, "{\"ok\":true,\"changed\":false}\n");
        assert_eq!(decode_line::<Response>(&noop_line).unwrap(), ok_noop);

        let query_resp = Response::ok(ResponseData::Monitors(Vec::new()));
        let query_line = encode_line(&query_resp).unwrap();
        assert!(!query_line.contains("changed"));
        assert_eq!(decode_line::<Response>(&query_line).unwrap(), query_resp);

        let err = Response::err("session is locked");
        let err_line = encode_line(&err).unwrap();
        assert_eq!(err_line, "{\"ok\":false,\"error\":\"session is locked\"}\n");
        assert!(!err_line.contains("changed"));
        assert_eq!(decode_line::<Response>(&err_line).unwrap(), err);
    }

    #[test]
    fn shell_action_ndjson_roundtrip() {
        let actions = vec![
            ShellAction::Core(CoreAction::OpenReceptacle {
                direction: Direction::East,
            }),
            ShellAction::Spawn {
                argv: vec!["alacritty".to_string()],
            },
            ShellAction::ReloadConfig,
            ShellAction::Exit,
            ShellAction::EnterMode {
                name: "resize".to_string(),
            },
            ShellAction::LatchNormal,
            ShellAction::StepBackMode,
            ShellAction::Core(CoreAction::ToggleMark),
            ShellAction::Core(CoreAction::OpenReceptacle {
                direction: Direction::North,
            }),
            ShellAction::OutputEnable {
                name: "eDP-1".to_string(),
            },
            ShellAction::OutputDisable {
                name: "eDP-1".to_string(),
            },
            ShellAction::OutputToggle {
                name: "DP-1".to_string(),
            },
            ShellAction::SwitchXkbLayout {
                target: XkbLayoutTarget::Next,
            },
            ShellAction::SwitchXkbLayout {
                target: XkbLayoutTarget::Prev,
            },
            ShellAction::SwitchXkbLayout {
                target: XkbLayoutTarget::Index(2),
            },
        ];

        for action in actions {
            let req = Request::Action(action.clone());
            let line = encode_line(&req).unwrap();
            assert!(line.ends_with('\n'));
            assert_eq!(line.matches('\n').count(), 1);
            let decoded: Request = decode_line(&line).unwrap();
            assert_eq!(decoded, req);
        }
    }

    #[test]
    fn ipc_event_wire_format_and_core_conversion() {
        let state = populated_state();
        let mon_id = state.focused_monitor.unwrap();
        let ws_id = state.monitors[mon_id].active_workspace;
        let win_id = state.derived_focused_window().unwrap();

        let core_ev = CoreIpcEvent::FocusChanged {
            monitor_id: Some(mon_id),
            workspace_id: Some(ws_id),
            window_id: Some(win_id),
        };
        let ipc_ev = IpcEvent::from(core_ev);
        assert_eq!(ipc_ev.kind(), EventKind::Focus);

        let line = encode_line(&ipc_ev).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed["event"], "focus_changed");
        // Verify opaque u64 wire IDs.
        assert_eq!(parsed["monitor_id"].as_u64(), Some(mon_id.to_ffi()));
        assert_eq!(parsed["workspace_id"].as_u64(), Some(ws_id.to_ffi()));
        assert_eq!(parsed["window_id"].as_u64(), Some(win_id.to_ffi()));

        let decoded: IpcEvent = decode_line(&line).unwrap();
        assert_eq!(decoded, ipc_ev);

        let mode_ev = IpcEvent::ModeChanged {
            mode: "resize".to_string(),
        };
        assert_eq!(mode_ev.kind(), EventKind::Mode);
        let mode_line = encode_line(&mode_ev).unwrap();
        assert_eq!(
            mode_line,
            "{\"event\":\"mode_changed\",\"mode\":\"resize\"}\n"
        );
    }

    #[test]
    fn snapshots_and_query_execution_from_populated_state() {
        let state = populated_state();

        let mon_resp = execute_query(&state, &Query::Monitors);
        assert!(mon_resp.is_ok());
        let line = encode_line(&mon_resp).unwrap();
        let roundtripped: Response = decode_line(&line).unwrap();
        assert_eq!(roundtripped, mon_resp);
        let Some(ResponseData::Monitors(monitors)) = mon_resp.data else {
            panic!("expected monitors response");
        };
        assert_eq!(monitors.len(), 1);
        assert_eq!(monitors[0].output_name, "DP-1");
        assert!(monitors[0].focused);
        assert_eq!(monitors[0].active_workspace_name, "1");

        let ws_resp = execute_query(&state, &Query::Workspaces);
        let Some(ResponseData::Workspaces(workspaces)) = ws_resp.data else {
            panic!("expected workspaces response");
        };
        assert_eq!(workspaces.len(), 1);
        assert_eq!(workspaces[0].window_count, 2);
        assert_eq!(workspaces[0].tiled_count, 2);
        assert_eq!(workspaces[0].floating_count, 0);
        assert_eq!(workspaces[0].layout, LayoutMode::Tiled);

        let win_resp = execute_query(
            &state,
            &Query::Windows {
                workspace: Some("1".to_string()),
                floating_only: false,
                ring_only: false,
                hud_only: false,
            },
        );
        let Some(ResponseData::Windows(windows)) = win_resp.data else {
            panic!("expected windows response");
        };
        assert_eq!(windows.len(), 2);
        assert!(windows.iter().all(|w| w.rect.is_some()));

        let tree_resp = execute_query(&state, &Query::Tree { workspace: None });
        let Some(ResponseData::Tree(tree_snap)) = tree_resp.data else {
            panic!("expected tree response");
        };
        assert_eq!(tree_snap.workspace_name, "1");
        assert!(matches!(
            tree_snap.root.as_ref().map(|r| &r.kind),
            Some(TreeNodeKindSnapshot::Split { .. })
        ));

        let focused_resp = execute_query(&state, &Query::Focused);
        let Some(ResponseData::Focused(focused)) = focused_resp.data else {
            panic!("expected focused response");
        };
        assert_eq!(focused.monitor_name.as_deref(), Some("DP-1"));
        assert_eq!(focused.workspace_name.as_deref(), Some("1"));
        assert!(focused.window_id.is_some());

        let rules_resp = execute_query(&state, &Query::Rules);
        let Some(ResponseData::Rules(rules)) = rules_resp.data else {
            panic!("expected rules response");
        };
        assert_eq!(rules.one_shot_rules.len(), 1);

        let bad_ws = execute_query(
            &state,
            &Query::Tree {
                workspace: Some("nonexistent".to_string()),
            },
        );
        assert!(!bad_ws.is_ok());
        assert!(bad_ws.error.unwrap().contains("nonexistent"));

        // Verify interaction-model fields populate and roundtrip in FocusedSnapshot & WorkspaceSnapshot.
        let mut interactive = state.clone();
        interactive.apply(CoreAction::ToggleMark).unwrap();
        interactive.apply(CoreAction::VisualStart).unwrap();
        interactive.apply(CoreAction::ResizeAutoEdge).unwrap();
        let focused_resp = execute_query(&interactive, &Query::Focused);
        let line = encode_line(&focused_resp).unwrap();
        assert_eq!(decode_line::<Response>(&line).unwrap(), focused_resp);
        let Some(ResponseData::Focused(focused)) = focused_resp.data else {
            panic!("expected focused response");
        };
        assert!(focused.mark.is_some());
        assert!(focused.visual_active);
        assert!(focused.resize_edge.is_some());
        assert_eq!(focused.navigation_depth, None);

        interactive
            .apply(CoreAction::Focus {
                direction: FocusDirection::Parent,
            })
            .unwrap();
        let ws_resp = execute_query(&interactive, &Query::Workspaces);
        let Some(ResponseData::Workspaces(workspaces)) = ws_resp.data else {
            panic!("expected workspaces response");
        };
        assert_eq!(workspaces[0].navigation_depth, Some(0));
    }

    #[test]
    fn decode_line_error_cases() {
        assert!(matches!(
            decode_line::<Request>(""),
            Err(ProtocolError::EmptyLine)
        ));
        assert!(matches!(
            decode_line::<Request>("   \r\n"),
            Err(ProtocolError::EmptyLine)
        ));
        assert!(matches!(
            decode_line::<Response>("{\"ok\":true} trailing\n"),
            Err(ProtocolError::Json(_))
        ));
        assert!(matches!(
            decode_line::<Response>("{\"ok\":true}\n{\"ok\":true}\n"),
            Err(ProtocolError::Json(_))
        ));
        assert!(matches!(
            decode_line::<Request>("{\"query\":\"does_not_exist\"}\n"),
            Err(ProtocolError::Json(_))
        ));
        assert!(matches!(
            decode_line::<IpcEvent>("{\"event\":\"unknown_event\"}\n"),
            Err(ProtocolError::Json(_))
        ));
    }

    #[test]
    fn query_windows_floating_only_and_unknown_workspace() {
        let mut state = populated_state();
        state
            .apply(CoreAction::ToggleFloating { target: None })
            .unwrap();

        let all = execute_query(
            &state,
            &Query::Windows {
                workspace: None,
                floating_only: false,
                ring_only: false,
                hud_only: false,
            },
        );
        let Some(ResponseData::Windows(all_wins)) = all.data else {
            panic!("expected windows response");
        };
        assert_eq!(all_wins.len(), 2);

        let floating = execute_query(
            &state,
            &Query::Windows {
                workspace: Some("1".to_string()),
                floating_only: true,
                ring_only: false,
                hud_only: false,
            },
        );
        let Some(ResponseData::Windows(float_wins)) = floating.data else {
            panic!("expected floating windows response");
        };
        assert_eq!(float_wins.len(), 1);
        assert!(float_wins[0].floating);

        let unknown = execute_query(
            &state,
            &Query::Windows {
                workspace: Some("ghost-ws".to_string()),
                floating_only: false,
                ring_only: false,
                hud_only: false,
            },
        );
        assert!(!unknown.is_ok());
        assert!(unknown.error.unwrap().contains("ghost-ws"));
        assert!(snapshot_windows(&state, Some("ghost-ws"), false, false, false).is_empty());
    }

    #[test]
    fn snapshot_tree_covers_receptacles_floating_monocle_and_slices() {
        let mut state = populated_state();
        // Add a third window so we can form a multi-child split and select a slice.
        let (w3, _) = state.on_window_pending(WindowMeta {
            app_id: Some("foot".to_string()),
            title: Some("term-3".to_string()),
            ..Default::default()
        });
        state
            .apply(CoreEvent::WindowActivated { window_id: w3 })
            .unwrap();

        // Float one window and open a receptacle.
        state
            .apply(CoreAction::ToggleFloating { target: None })
            .unwrap();
        state
            .apply(CoreAction::OpenReceptacle {
                direction: Direction::East,
            })
            .unwrap();

        let snap = snapshot_tree(&state, Some("1")).expect("workspace 1 tree");
        assert_eq!(snap.floating.len(), 1);
        assert_eq!(snap.layout, LayoutMode::Tiled);

        fn has_receptacle(node: &TreeNodeSnapshot) -> bool {
            match &node.kind {
                TreeNodeKindSnapshot::Receptacle { .. } => true,
                TreeNodeKindSnapshot::Window { .. } => false,
                TreeNodeKindSnapshot::Split { children, .. } => {
                    children.iter().any(|c| has_receptacle(&c.node))
                }
            }
        }
        assert!(has_receptacle(snap.root.as_ref().unwrap()));

        // Switch to monocle mode and verify snapshot reflects it.
        state
            .apply(CoreAction::SetLayout {
                selection: leaf_core::LayoutSelection::Monocle,
            })
            .unwrap();
        let monocle_snap = snapshot_tree(&state, Some("1")).unwrap();
        assert_eq!(monocle_snap.layout, LayoutMode::Monocle);

        // Switch back to tiled and create a contiguous slice focus.
        state
            .apply(CoreAction::SetLayout {
                selection: leaf_core::LayoutSelection::Tiled,
            })
            .unwrap();
        state.apply(CoreAction::VisualStart).unwrap();
        state
            .apply(CoreAction::VisualMove {
                direction: Direction::West,
            })
            .unwrap();
        let slice_snap = snapshot_tree(&state, Some("1")).unwrap();
        assert!(slice_snap.root.is_some());
    }

    #[test]
    fn snapshot_monitors_sorts_by_geometry_coordinates() {
        let mut state = State::new(CoreConfig::default());
        state.on_monitor_added(
            "DP-2".to_string(),
            Rect::new(1920, 0, 1920, 1080),
            Rect::new(1920, 0, 1920, 1080),
        );
        state.on_monitor_added(
            "eDP-1".to_string(),
            Rect::new(0, 1080, 1920, 1080),
            Rect::new(0, 1080, 1920, 1080),
        );
        state.on_monitor_added(
            "DP-1".to_string(),
            Rect::new(0, 0, 1920, 1080),
            Rect::new(0, 0, 1920, 1080),
        );

        let monitors = snapshot_monitors(&state);
        let names: Vec<&str> = monitors.iter().map(|m| m.output_name.as_str()).collect();
        assert_eq!(names, vec!["DP-1", "eDP-1", "DP-2"]);
    }

    #[test]
    fn exhaustive_core_ipc_event_mapping() {
        let state = populated_state();
        let mon_id = state.focused_monitor.unwrap();
        let ws_id = state.monitors[mon_id].active_workspace;
        let win_id = state.derived_focused_window().unwrap();

        let cases = vec![
            (
                CoreIpcEvent::MonitorChanged { monitor_id: mon_id },
                EventKind::Monitor,
                "monitor_changed",
            ),
            (
                CoreIpcEvent::WorkspaceChanged {
                    workspace_id: ws_id,
                },
                EventKind::Workspace,
                "workspace_changed",
            ),
            (
                CoreIpcEvent::FocusChanged {
                    monitor_id: Some(mon_id),
                    workspace_id: Some(ws_id),
                    window_id: Some(win_id),
                },
                EventKind::Focus,
                "focus_changed",
            ),
            (
                CoreIpcEvent::WindowChanged { window_id: win_id },
                EventKind::Window,
                "window_changed",
            ),
        ];

        for (core_ev, expected_kind, expected_tag) in cases {
            let ipc_ev = IpcEvent::from(core_ev);
            assert_eq!(ipc_ev.kind(), expected_kind);
            let line = encode_line(&ipc_ev).unwrap();
            let val: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(val["event"], expected_tag);
            assert_eq!(decode_line::<IpcEvent>(&line).unwrap(), ipc_ev);
        }
    }

    #[test]
    fn ring_and_urgency_snapshots_and_queries() {
        let mut state = populated_state();
        let all_ids: Vec<_> = state.windows.keys().collect();
        let focused = state.derived_focused_window().unwrap();
        let other = all_ids.into_iter().find(|&id| id != focused).unwrap();

        // Mark unfocused window urgent.
        state.apply_event(CoreEvent::WindowUrgencyChanged {
            window_id: other,
            urgent: true,
        });

        let ws_resp = execute_query(&state, &Query::Workspaces);
        let Some(ResponseData::Workspaces(workspaces)) = ws_resp.data else {
            panic!("expected workspaces");
        };
        assert!(workspaces[0].urgent);

        // Move the focused window into the Ring.
        state
            .apply(CoreAction::RingToggleWindow { target: None })
            .unwrap();
        // Now `other` became focused, so its urgency auto-cleared!
        let ws_resp = execute_query(&state, &Query::Workspaces);
        let Some(ResponseData::Workspaces(workspaces)) = ws_resp.data else {
            panic!("expected workspaces");
        };
        assert!(!workspaces[0].urgent);

        // Query only Ring windows.
        let sp_resp = execute_query(
            &state,
            &Query::Windows {
                workspace: None,
                floating_only: false,
                ring_only: true,
                hud_only: false,
            },
        );
        let Some(ResponseData::Windows(sp_wins)) = sp_resp.data else {
            panic!("expected windows");
        };
        assert_eq!(sp_wins.len(), 1);
        assert_eq!(sp_wins[0].id, focused);
        assert!(sp_wins[0].in_ring);
        assert!(!sp_wins[0].in_hud);
        assert_eq!(sp_wins[0].hud_output, None);
        assert_eq!(sp_wins[0].workspace_id, None);
        assert_eq!(sp_wins[0].workspace_name, None);
        assert!(!sp_wins[0].focused);

        // Query all windows includes both workspace and Ring windows.
        let all_resp = execute_query(
            &state,
            &Query::Windows {
                workspace: None,
                floating_only: false,
                ring_only: false,
                hud_only: false,
            },
        );
        let Some(ResponseData::Windows(all_wins)) = all_resp.data else {
            panic!("expected windows");
        };
        assert_eq!(all_wins.len(), 2);
        assert_eq!(all_wins.iter().filter(|w| w.in_ring).count(), 1);
    }

    #[test]
    fn hud_snapshots_and_queries() {
        let mut state = populated_state();
        let focused = state.derived_focused_window().unwrap();

        // Initially HUD is empty and hidden.
        assert!(!Request::Query(Query::Hud).is_mutating());
        let empty_hud = execute_query(&state, &Query::Hud);
        let Some(ResponseData::Hud(snap)) = empty_hud.data else {
            panic!("expected hud response");
        };
        assert!(!snap.visible);
        assert_eq!(snap.focused_window, None);
        assert!(snap.windows.is_empty());

        // Pin the focused window to the HUD (auto-shows and keeps focus).
        state
            .apply(CoreAction::HudToggleWindow { target: None })
            .unwrap();

        let hud_resp = execute_query(&state, &Query::Hud);
        let line = encode_line(&hud_resp).unwrap();
        assert_eq!(decode_line::<Response>(&line).unwrap(), hud_resp);
        let Some(ResponseData::Hud(hud_snap)) = hud_resp.data else {
            panic!("expected hud response");
        };
        assert!(hud_snap.visible);
        assert_eq!(hud_snap.focused_window, Some(focused));
        assert_eq!(hud_snap.windows.len(), 1);
        assert_eq!(hud_snap.windows[0].id, focused);
        assert!(hud_snap.windows[0].in_hud);
        assert!(!hud_snap.windows[0].in_ring);
        assert_eq!(hud_snap.windows[0].hud_output.as_deref(), Some("DP-1"));
        assert_eq!(hud_snap.windows[0].workspace_id, None);
        assert_eq!(hud_snap.windows[0].workspace_name, None);
        assert!(hud_snap.windows[0].focused);
        assert!(hud_snap.windows[0].rect.is_some());

        // Focused snapshot reflects HUD focus.
        let focused_resp = execute_query(&state, &Query::Focused);
        let Some(ResponseData::Focused(focused_snap)) = focused_resp.data else {
            panic!("expected focused response");
        };
        assert_eq!(focused_snap.window_id, Some(focused));
        assert!(focused_snap.hud_focused);

        // Query only HUD windows.
        let hud_only_resp = execute_query(
            &state,
            &Query::Windows {
                workspace: None,
                floating_only: false,
                ring_only: false,
                hud_only: true,
            },
        );
        let Some(ResponseData::Windows(hud_only_wins)) = hud_only_resp.data else {
            panic!("expected windows response");
        };
        assert_eq!(hud_only_wins.len(), 1);
        assert_eq!(hud_only_wins[0].id, focused);
        assert!(hud_only_wins[0].in_hud);

        // Unfiltered Query::Windows includes both workspace and HUD windows.
        let all_resp = execute_query(
            &state,
            &Query::Windows {
                workspace: None,
                floating_only: false,
                ring_only: false,
                hud_only: false,
            },
        );
        let Some(ResponseData::Windows(all_wins)) = all_resp.data else {
            panic!("expected windows response");
        };
        assert_eq!(all_wins.len(), 2);
        assert_eq!(all_wins.iter().filter(|w| w.in_hud).count(), 1);

        // Hide HUD -> rect becomes None and hud_focused becomes false.
        state.apply(CoreAction::HudToggle).unwrap();
        let hidden_resp = execute_query(&state, &Query::Hud);
        let Some(ResponseData::Hud(hidden_snap)) = hidden_resp.data else {
            panic!("expected hud response");
        };
        assert!(!hidden_snap.visible);
        assert_eq!(hidden_snap.focused_window, None);
        assert_eq!(hidden_snap.windows.len(), 1);
        assert_eq!(hidden_snap.windows[0].rect, None);

        let focused_after = execute_query(&state, &Query::Focused);
        let Some(ResponseData::Focused(f_after)) = focused_after.data else {
            panic!("expected focused response");
        };
        assert!(!f_after.hud_focused);
    }

    #[test]
    fn version_and_keybinds_protocol_roundtrip() {
        assert!(!Request::Query(Query::Version).is_mutating());
        assert!(!Request::Query(Query::Keybinds { mode: None }).is_mutating());

        let ver = current_version_snapshot();
        assert_eq!(ver.version, VERSION);
        assert_eq!(ver.full, VERSION_STRING);
        assert_eq!(ver.git_commit.as_deref(), GIT_COMMIT);

        let ver_resp = Response::ok(ResponseData::Version(ver.clone()));
        let ver_line = encode_line(&ver_resp).unwrap();
        assert_eq!(decode_line::<Response>(&ver_line).unwrap(), ver_resp);

        let kb_req = Request::Query(Query::Keybinds {
            mode: Some("layout".to_string()),
        });
        let kb_req_line = encode_line(&kb_req).unwrap();
        assert_eq!(decode_line::<Request>(&kb_req_line).unwrap(), kb_req);

        let action = ShellAction::Core(CoreAction::Focus {
            direction: FocusDirection::West,
        });
        assert_eq!(format_shell_action(&action), "focus-direction west");
        assert_eq!(
            format_shell_action(&ShellAction::Spawn {
                argv: vec!["sh".to_string(), "-c".to_string(), "echo hi".to_string()],
            }),
            "spawn sh -c \"echo hi\""
        );
        assert_eq!(
            format_shell_action(&ShellAction::SwitchXkbLayout {
                target: XkbLayoutTarget::Next,
            }),
            "switch-xkb-layout next"
        );

        let kb_snap = KeybindsSnapshot {
            active_mode: "default".to_string(),
            quasi_modifier: Some("Mod4".to_string()),
            quasi_mode: "layout".to_string(),
            nested_mod: None,
            modes: vec![KeybindModeSnapshot {
                name: "layout".to_string(),
                one_shot: false,
                active: false,
                binds: vec![KeybindEntrySnapshot {
                    chord: "h".to_string(),
                    raw_chord: "h".to_string(),
                    action_label: format_shell_action(&action),
                    action,
                    allow_when_locked: false,
                    allow_when_inhibited: false,
                    repeat: true,
                }],
            }],
        };
        let kb_resp = Response::ok(ResponseData::Keybinds(kb_snap));
        let kb_resp_line = encode_line(&kb_resp).unwrap();
        assert_eq!(decode_line::<Response>(&kb_resp_line).unwrap(), kb_resp);
    }

    #[test]
    fn virtual_output_ipc_roundtrip_and_mutating_classification() {
        let create_full = Request::OutputCreate {
            name: Some("VIRTUAL-1".to_string()),
            mode: Some(OutputModeSpec {
                width: 2560,
                height: 1440,
                refresh_mhz: Some(120_000),
            }),
            scale: Some(1.5),
            position: Some(leaf_core::Point::new(-2560, 0)),
        };
        assert!(create_full.is_mutating());
        let line = encode_line(&create_full).unwrap();
        assert_eq!(decode_line::<Request>(&line).unwrap(), create_full);

        let create_minimal = Request::OutputCreate {
            name: None,
            mode: Some(OutputModeSpec {
                width: 1920,
                height: 1080,
                refresh_mhz: None,
            }),
            scale: None,
            position: None,
        };
        assert!(create_minimal.is_mutating());
        let line_min = encode_line(&create_minimal).unwrap();
        assert!(!line_min.contains("refresh_mhz"));
        assert_eq!(decode_line::<Request>(&line_min).unwrap(), create_minimal);

        let destroy = Request::OutputDestroy {
            name: "VIRTUAL-1".to_string(),
        };
        assert!(destroy.is_mutating());
        let destroy_line = encode_line(&destroy).unwrap();
        assert_eq!(decode_line::<Request>(&destroy_line).unwrap(), destroy);

        // Verify `MonitorSnapshot.is_virtual` is populated from `leaf_core::State` and round-trips
        // inside both `ResponseData::Monitors` and `ResponseData::Monitor`.
        let mut state = State::new(CoreConfig::default());
        state.on_monitor_added(
            "DP-1".to_string(),
            Rect::new(0, 0, 1920, 1080),
            Rect::new(0, 0, 1920, 1080),
        );
        state.on_virtual_monitor_added(
            "VIRTUAL-1".to_string(),
            Rect::new(1920, 0, 1920, 1080),
            Rect::new(1920, 0, 1920, 1080),
        );

        let monitors = snapshot_monitors(&state);
        assert_eq!(monitors.len(), 2);
        assert_eq!(monitors[0].output_name, "DP-1");
        assert!(!monitors[0].is_virtual);
        assert_eq!(monitors[1].output_name, "VIRTUAL-1");
        assert!(monitors[1].is_virtual);

        let single_resp = Response::ok(ResponseData::Monitor(monitors[1].clone()));
        let single_line = encode_line(&single_resp).unwrap();
        assert_eq!(decode_line::<Response>(&single_line).unwrap(), single_resp);

        // Verify `is_virtual` defaults to `false` when deserializing legacy JSON without the field.
        let mut raw_val = serde_json::to_value(&monitors[0]).unwrap();
        raw_val.as_object_mut().unwrap().remove("is_virtual");
        let deserialized: MonitorSnapshot = serde_json::from_value(raw_val).unwrap();
        assert!(!deserialized.is_virtual);
    }
}
