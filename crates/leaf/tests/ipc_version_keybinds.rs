//! Headless IPC integration tests for `Query::Version` and `Query::Keybinds`.

mod common;

use common::{ipc_request, unique_temp_path};
use leaf::HeadlessCompositor;
use leaf::ipc;
use leaf_config::{Config, Modifier};
use leaf_ipc::{Query, Request, ResponseData};

#[test]
fn ipc_query_version_returns_compositor_version() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let sock_path = unique_temp_path("ipc-version", "sock");
    ipc::start_server(comp.state_mut(), sock_path.clone()).expect("start IPC server");

    let resp = ipc_request(&mut comp, &sock_path, &Request::Query(Query::Version));
    assert!(resp.is_ok(), "version query should succeed: {resp:?}");

    let Some(ResponseData::Version(ver)) = resp.data else {
        panic!("expected Version response data, got: {resp:?}");
    };
    assert_eq!(ver, leaf_ipc::current_version_snapshot());
    assert_eq!(ver.version, leaf_ipc::VERSION);
    assert_eq!(ver.full, leaf_ipc::VERSION_STRING);

    let _ = std::fs::remove_file(&sock_path);
}

#[test]
fn ipc_query_keybinds_lists_modes_filters_and_applies_nested_mod() {
    let config = leaf_config::parse_and_validate(
        "contrib/config.kdl",
        include_str!("../../../contrib/config.kdl"),
    )
    .expect("parse contrib/config.kdl");
    let mut comp = HeadlessCompositor::new(config);
    let sock_path = unique_temp_path("ipc-keybinds", "sock");
    ipc::start_server(comp.state_mut(), sock_path.clone()).expect("start IPC server");

    // 1. Full keybinds query orders default first, quasi-mode ("layout") second, then alphabetical.
    let resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::Query(Query::Keybinds { mode: None }),
    );
    assert!(resp.is_ok(), "keybinds query should succeed: {resp:?}");
    let Some(ResponseData::Keybinds(snap)) = resp.data else {
        panic!("expected Keybinds response data, got: {resp:?}");
    };
    assert_eq!(snap.active_mode, "default");
    assert_eq!(snap.quasi_modifier.as_deref(), Some("Mod4"));
    assert_eq!(snap.quasi_mode, "layout");
    assert_eq!(snap.nested_mod, None);

    let mode_names: Vec<&str> = snap.modes.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(mode_names, vec!["default", "layout", "resize", "visual"]);
    assert!(snap.modes[0].active);
    assert!(!snap.modes[1].active);

    let print_bind = snap.modes[0]
        .binds
        .iter()
        .find(|b| b.raw_chord == "Mod4+Print")
        .expect("Mod4+Print should be present in default mode");
    assert_eq!(print_bind.chord, "Mod4+Print");
    assert!(print_bind.allow_when_locked);

    // 2. Mode filter restricts output to the requested mode.
    let filtered = ipc_request(
        &mut comp,
        &sock_path,
        &Request::Query(Query::Keybinds {
            mode: Some("layout".to_string()),
        }),
    );
    assert!(filtered.is_ok());
    let Some(ResponseData::Keybinds(layout_snap)) = filtered.data else {
        panic!("expected Keybinds response data");
    };
    assert_eq!(layout_snap.modes.len(), 1);
    assert_eq!(layout_snap.modes[0].name, "layout");
    assert!(
        layout_snap.modes[0]
            .binds
            .iter()
            .any(|b| b.chord == "h" && b.action_label == "focus-direction west")
    );

    // 3. Unknown mode filter returns an IPC error.
    let missing = ipc_request(
        &mut comp,
        &sock_path,
        &Request::Query(Query::Keybinds {
            mode: Some("does-not-exist".to_string()),
        }),
    );
    assert!(!missing.is_ok());
    assert!(
        missing
            .error
            .as_deref()
            .is_some_and(|e| e.contains("does-not-exist"))
    );

    // 4. Enabling `--nested-mod alt` remaps `Mod4` -> `Alt` in effective chord & quasi_modifier.
    comp.state_mut().nested_mod = Some(Modifier::Alt);
    let nested = ipc_request(
        &mut comp,
        &sock_path,
        &Request::Query(Query::Keybinds {
            mode: Some("default".to_string()),
        }),
    );
    assert!(nested.is_ok());
    let Some(ResponseData::Keybinds(nested_snap)) = nested.data else {
        panic!("expected Keybinds response data");
    };
    assert_eq!(nested_snap.quasi_modifier.as_deref(), Some("Alt"));
    assert_eq!(nested_snap.nested_mod.as_deref(), Some("Alt"));
    let remapped_print = nested_snap.modes[0]
        .binds
        .iter()
        .find(|b| b.raw_chord == "Mod4+Print")
        .expect("Mod4+Print bind should still be present");
    assert_eq!(remapped_print.chord, "Alt+Print");

    let _ = std::fs::remove_file(&sock_path);
}
