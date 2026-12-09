//! Headless Wayland integration tests for `wp_drm_lease_v1` global advertisement,
//! `wp_security_context_v1` sandbox filtering, and safe node disablement.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use leaf::backend::headless::HeadlessCompositor;
use leaf::handlers::drm_lease;
use leaf::state::ClientState;
use leaf_config::Config;
use smithay::backend::drm::{DrmNode, NodeType};
use smithay::wayland::security_context::SecurityContext;
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::wp::drm_lease::v1::client::wp_drm_lease_device_v1::WpDrmLeaseDeviceV1;

#[derive(Default)]
struct LeaseTestClientData {
    globals: HashSet<String>,
    lease_device: Option<WpDrmLeaseDeviceV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for LeaseTestClientData {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wp_drm_lease_device_v1" && state.lease_device.is_none() {
                state.lease_device =
                    Some(registry.bind::<WpDrmLeaseDeviceV1, _, _>(name, version.min(1), qh, ()));
            }
            state.globals.insert(interface);
        }
    }
}

impl Dispatch<WpDrmLeaseDeviceV1, ()> for LeaseTestClientData {
    fn event(
        _state: &mut Self,
        _proxy: &WpDrmLeaseDeviceV1,
        _event: <WpDrmLeaseDeviceV1 as wayland_client::Proxy>::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

fn probe_accessible_primary_drm_node() -> Option<DrmNode> {
    let entries = fs::read_dir("/dev/dri").ok()?;
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with("card"))
        })
        .collect();
    paths.sort();

    for path in paths {
        if OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .is_err()
        {
            continue;
        }
        if let Ok(node) = DrmNode::from_path(&path)
            && node.ty() == NodeType::Primary
        {
            return Some(node);
        }
    }
    None
}

fn roundtrip_client(
    comp: &mut HeadlessCompositor,
    conn: &Connection,
    queue: &mut EventQueue<LeaseTestClientData>,
    data: &mut LeaseTestClientData,
) {
    for _ in 0..8 {
        let _ = conn.flush();
        comp.dispatch();
        let _ = queue.dispatch_pending(data);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(data);
    }
}

fn connect_client(
    comp: &mut HeadlessCompositor,
    client_state: Arc<ClientState>,
) -> (
    Connection,
    EventQueue<LeaseTestClientData>,
    LeaseTestClientData,
) {
    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    comp.state_mut()
        .display_handle
        .insert_client(server_sock, client_state)
        .expect("insert Wayland client");

    let conn = Connection::from_socket(client_sock).expect("connect Wayland client");
    let mut queue = conn.new_event_queue::<LeaseTestClientData>();
    let qh = queue.handle();
    let mut data = LeaseTestClientData::default();
    let _registry = conn.display().get_registry(&qh, ());
    roundtrip_client(comp, &conn, &mut queue, &mut data);
    (conn, queue, data)
}

#[test]
fn wp_drm_lease_device_v1_advertised_to_unsandboxed_and_filtered_from_sandboxed() {
    let Some(node) = probe_accessible_primary_drm_node() else {
        eprintln!(
            "skipping wp_drm_lease_v1 headless test: no accessible primary /dev/dri/cardN node"
        );
        return;
    };

    let mut comp = HeadlessCompositor::new(Config::default());
    drm_lease::init_node(comp.state_mut(), node, &HashMap::new());
    if !comp.state().drm_lease_nodes.contains_key(&node) {
        eprintln!(
            "skipping wp_drm_lease_v1 headless test: DrmLeaseState::new_with_filter failed for {node}"
        );
        return;
    }

    // 1. Unsandboxed client sees and binds `wp_drm_lease_device_v1`.
    let (unsandboxed_conn, _unsandboxed_queue, unsandboxed_data) =
        connect_client(&mut comp, Arc::new(ClientState::default()));
    assert!(
        unsandboxed_data.globals.contains("wp_drm_lease_device_v1"),
        "unsandboxed client must see wp_drm_lease_device_v1 global"
    );
    assert!(
        unsandboxed_data.lease_device.is_some(),
        "unsandboxed client must be able to bind wp_drm_lease_device_v1"
    );

    // 2. Sandboxed `wp_security_context_v1` client must NOT see `wp_drm_lease_device_v1`.
    let (creator_server, _creator_client) = UnixStream::pair().expect("creator socket pair");
    let creator = comp
        .state_mut()
        .display_handle
        .insert_client(creator_server, Arc::new(ClientState::default()))
        .expect("insert creator client");
    let (_sandboxed_conn, _sandboxed_queue, sandboxed_data) = connect_client(
        &mut comp,
        Arc::new(ClientState::with_security_context(SecurityContext {
            sandbox_engine: Some("flatpak".into()),
            app_id: Some("org.example.SandboxedApp".into()),
            instance_id: Some("inst-drm-lease".into()),
            creator_client_id: creator.id(),
        })),
    );
    assert!(
        !sandboxed_data.globals.contains("wp_drm_lease_device_v1"),
        "sandboxed client must NOT see privileged wp_drm_lease_device_v1 global"
    );

    // 3. Disabling the node keeps its entry registered (no panic on late client disconnect)
    //    and stops advertising the global to newly connected clients.
    drm_lease::disable_node(comp.state_mut(), node);
    let entry = comp
        .state()
        .drm_lease_nodes
        .get(&node)
        .expect("disabled DrmLeaseNodeEntry must remain registered");
    assert!(entry.disabled);
    assert!(entry.suspended);

    // Late disconnect of the previously bound unsandboxed client must not panic.
    drop(unsandboxed_data);
    drop(unsandboxed_conn);
    comp.dispatch();

    // Newly connected unsandboxed client no longer sees the disabled global.
    let (_late_conn, _late_queue, late_data) =
        connect_client(&mut comp, Arc::new(ClientState::default()));
    assert!(
        !late_data.globals.contains("wp_drm_lease_device_v1"),
        "disabled wp_drm_lease_device_v1 global must not be advertised to new clients"
    );
}
