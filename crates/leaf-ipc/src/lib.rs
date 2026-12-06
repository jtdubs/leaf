//! `leaf-ipc`: 100% pure NDJSON IPC wire protocol, shell actions, and state snapshots.
//!
//! Depends only on `leaf-core` and pure serialization crates (zero Smithay/Wayland dependencies).

pub mod action;
pub mod protocol;
pub mod snapshot;

pub use action::ShellAction;
pub use leaf_core;
pub use protocol::{
    EventKind, IpcEvent, ProtocolError, Query, Request, Response, ResponseData, decode_line,
    encode_line, execute_query,
};
pub use snapshot::{
    FocusedSnapshot, MonitorSnapshot, PreselectSnapshot, RulesSnapshot, TreeNodeKindSnapshot,
    TreeNodeSnapshot, TreeSnapshot, TreeSplitChildSnapshot, WindowSnapshot, WorkspaceSnapshot,
    snapshot_focused, snapshot_monitors, snapshot_rules, snapshot_tree, snapshot_windows,
    snapshot_workspaces,
};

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
        assert_eq!(decode_line::<Response>(&line).unwrap(), ok_empty);

        let err = Response::err("session is locked");
        let err_line = encode_line(&err).unwrap();
        assert_eq!(err_line, "{\"ok\":false,\"error\":\"session is locked\"}\n");
        assert_eq!(decode_line::<Response>(&err_line).unwrap(), err);
    }

    #[test]
    fn shell_action_ndjson_roundtrip() {
        let actions = vec![
            ShellAction::Core(CoreAction::Preselect {
                direction: Direction::East,
                ratio: Some(0.4),
                target: None,
            }),
            ShellAction::Spawn {
                argv: vec!["alacritty".to_string()],
            },
            ShellAction::ReloadConfig,
            ShellAction::Exit,
            ShellAction::EnterMode {
                name: "preselect".to_string(),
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
            mode: "preselect".to_string(),
        };
        assert_eq!(mode_ev.kind(), EventKind::Mode);
        let mode_line = encode_line(&mode_ev).unwrap();
        assert_eq!(
            mode_line,
            "{\"event\":\"mode_changed\",\"mode\":\"preselect\"}\n"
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
    fn decode_empty_line_errors() {
        let err = decode_line::<Request>("   \n").unwrap_err();
        assert!(matches!(err, ProtocolError::EmptyLine));
    }
}
