//! Headless `wayland-client` + IPC integration tests for `LayoutSave` and `LayoutRestore`.

mod common;

use std::collections::HashMap;

use common::{SimpleTestClient as TestClient, ipc_request, unique_temp_path};
use leaf::HeadlessCompositor;
use leaf_config::Config;
use leaf_core::{
    CoreAction, Direction, LeafContent, MonitorId, NodeSelector, Rect, TreeNodeTemplate,
    compute_layout,
};
use leaf_ipc::{Request, ResponseData};

fn window_rects_by_app_id(
    comp: &HeadlessCompositor,
    monitor_id: MonitorId,
) -> HashMap<String, Rect> {
    let layout = compute_layout(&comp.state().core, monitor_id).expect("monitor layout");
    let mut rects = HashMap::new();
    for leaf in &layout.leaves {
        if let LeafContent::Window(wid) = leaf.content
            && let Some(app_id) = comp.state().core.windows[wid].meta.app_id.clone()
        {
            rects.insert(app_id, leaf.content_rect);
        }
    }
    for fl in &layout.floating {
        if let Some(app_id) = comp.state().core.windows[fl.window_id].meta.app_id.clone() {
            rects.insert(app_id, fl.content_rect);
        }
    }
    rects
}

#[test]
fn headless_wayland_layout_save_restore_roundtrip() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let monitor_id = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let sock_path = unique_temp_path("ipc", "sock");
    comp.state_mut()
        .start_ipc(sock_path.clone())
        .expect("start IPC");

    // 1. Connect 3 tiled clients + 1 floating client in a nested N-ary layout:
    //    Horizontal(editor | Vertical(browser [0.35] / terminal [0.65])) + floating mixer.
    let mut c1 = TestClient::connect(&mut comp);
    let w_editor = c1.spawn_mapped_window(&mut comp, "editor", "main.rs");

    let mut c2 = TestClient::connect(&mut comp);
    let w_browser = c2.spawn_mapped_window(&mut comp, "browser", "Docs");

    comp.state_mut()
        .apply_core_action(CoreAction::Preselect {
            direction: Direction::South,
            ratio: Some(0.35),
            target: None,
        })
        .expect("preselect south");

    let mut c3 = TestClient::connect(&mut comp);
    let w_terminal = c3.spawn_mapped_window(&mut comp, "terminal", "zsh");

    let mut c4 = TestClient::connect(&mut comp);
    let w_mixer = c4.spawn_mapped_window(&mut comp, "mixer", "Audio");
    let mixer_wid = comp
        .state()
        .core
        .windows
        .iter()
        .find_map(|(id, w)| (w.meta.app_id.as_deref() == Some("mixer")).then_some(id))
        .expect("mixer window");
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(mixer_wid)),
        })
        .expect("float mixer");
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: mixer_wid,
            rect: Rect::new(200, 150, 500, 360),
        })
        .expect("set mixer rect");

    let original_rects = window_rects_by_app_id(&comp, monitor_id);
    assert_eq!(original_rects.len(), 4);

    // 2. Save layout via IPC with `--with-apps`.
    let save_resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::LayoutSave {
            workspace: None,
            all: false,
            with_apps: true,
        },
    );
    assert!(save_resp.is_ok(), "save failed: {:?}", save_resp.error);
    let Some(ResponseData::Layout(template)) = save_resp.data else {
        panic!("expected ResponseData::Layout");
    };
    assert_eq!(template.workspaces.len(), 1);
    assert_eq!(template.workspaces[0].floating.len(), 1);
    // Verify `/proc/<pid>` enrichment populated spawn & cwd on the test process.
    assert!(template.workspaces[0].floating[0].spawn.is_some());
    assert!(template.workspaces[0].floating[0].cwd.is_some());
    assert!(matches!(
        template.workspaces[0].root,
        Some(TreeNodeTemplate::Split { .. })
    ));

    // 3. Restoring onto a non-empty workspace without `replace: true` must fail.
    let reject_resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::LayoutRestore {
            template: template.clone(),
            workspace: None,
            spawn: false,
            replace: false,
        },
    );
    assert!(!reject_resp.is_ok());

    // 4. Close all 4 original windows.
    w_editor.destroy();
    c1.roundtrip(&mut comp);
    w_browser.destroy();
    c2.roundtrip(&mut comp);
    w_terminal.destroy();
    c3.roundtrip(&mut comp);
    w_mixer.destroy();
    c4.roundtrip(&mut comp);
    assert!(comp.state().core.windows.is_empty());

    // 5. Restore layout via IPC.
    let restore_resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::LayoutRestore {
            template,
            workspace: None,
            spawn: false,
            replace: false,
        },
    );
    assert!(
        restore_resp.is_ok(),
        "restore failed: {:?}",
        restore_resp.error
    );
    assert!(comp.state().core.check_invariants().is_ok());

    // 6. Connect fresh clients in a *different* order than originally spawned!
    let mut f1 = TestClient::connect(&mut comp);
    let _nw_terminal = f1.spawn_mapped_window(&mut comp, "terminal", "new-zsh");

    let mut f2 = TestClient::connect(&mut comp);
    let _nw_mixer = f2.spawn_mapped_window(&mut comp, "mixer", "Audio 2");

    let mut f3 = TestClient::connect(&mut comp);
    let _nw_editor = f3.spawn_mapped_window(&mut comp, "editor", "lib.rs");

    let mut f4 = TestClient::connect(&mut comp);
    let _nw_browser = f4.spawn_mapped_window(&mut comp, "browser", "New Tab");

    assert!(comp.state().core.check_invariants().is_ok());
    assert!(comp.state().core.one_shot_rules().is_empty());

    // 7. Assert every single window landed in its exact restored receptacle / floating rect.
    let restored_rects = window_rects_by_app_id(&comp, monitor_id);
    assert_eq!(restored_rects, original_rects);
}
