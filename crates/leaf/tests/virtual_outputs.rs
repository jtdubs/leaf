//! Tier 2 headless Wayland & offscreen `GlesRenderer` integration tests for runtime virtual outputs:
//! - IPC `output create` / `output destroy` validation, auto-naming, collision rejection, and precedence
//! - Tiling a real `wayland-client` window onto a virtual output, offscreen `VirtualOutputManager`
//!   rendering, FBO pixel readback, `zwlr_screencopy_manager_v1` (`Copy` + `CopyWithDamage`), and
//!   `wlr-export-dmabuf-v1` cancellation without a GBM allocator
//! - Idle timer hygiene (no timer armed / no busy-spin when idle; frame-interval pacing when busy;
//!   `pause()` / `resume()` behavior)
//! - `zwlr_output_manager_v1` (`wlr-randr`) custom mode + scale changes and off/on toggling
//! - Live `config.kdl` reload (`output-virtual` block) reconciling virtual outputs
//! - Clean `output destroy` preserving workspace & windows in `leaf-core` (`last_workspace_by_output`)

mod common;

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use common::{
    RgbaImage, assert_rgb_near, create_offscreen_renderer, create_shm_buffer_fn, ipc_request,
    read_shm_bgra_as_rgba, roundtrip_client, unique_temp_path,
};
use leaf::HeadlessCompositor;
use leaf::backend::virtual_output::VirtualOutputManager;
use leaf::config_reload::{ConfigSource, reload_config};
use leaf::render::cursor::CursorThemeCache;
use leaf_config::{Config, OutputConfig, OutputDeviceMatch, OutputMode};
use leaf_core::{CoreAction, MonitorTarget, Point};
use leaf_ipc::{OutputModeSpec, Query, Request, ResponseData};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols_wlr::export_dmabuf::v1::client::zwlr_export_dmabuf_frame_v1::{
    self, CancelReason, ZwlrExportDmabufFrameV1,
};
use wayland_protocols_wlr::export_dmabuf::v1::client::zwlr_export_dmabuf_manager_v1::ZwlrExportDmabufManagerV1;
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1;
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_v1::{
    self, ZwlrOutputConfigurationV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_head_v1::{
    self, ZwlrOutputHeadV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_manager_v1::{
    self, ZwlrOutputManagerV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_mode_v1::{
    self, ZwlrOutputModeV1,
};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::{
    self, ZwlrScreencopyFrameV1,
};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;

#[derive(Debug, Clone, Default)]
struct ConfigureState {
    width: i32,
    height: i32,
    serial: Option<u32>,
}

#[derive(Debug, Clone, Default)]
struct ScreencopyState {
    buffers: Vec<(wl_shm::Format, u32, u32, u32)>,
    buffer_done: bool,
    ready: bool,
    failed: bool,
}

#[derive(Debug, Clone, Default)]
struct ExportDmabufState {
    cancelled: Option<CancelReason>,
    ready: bool,
}

#[derive(Debug, Clone)]
struct TrackedWlrHead {
    resource: ZwlrOutputHeadV1,
    name: String,
    enabled: bool,
    scale: f64,
    position: (i32, i32),
    current_mode_size: Option<(i32, i32, i32)>,
    finished: bool,
}

#[derive(Debug, Clone, Default)]
struct WlrConfigResult {
    succeeded: bool,
    failed: bool,
    cancelled: bool,
}

#[derive(Default)]
struct VirtualTestClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    screencopy_manager: Option<ZwlrScreencopyManagerV1>,
    export_dmabuf_manager: Option<ZwlrExportDmabufManagerV1>,
    output_manager: Option<ZwlrOutputManagerV1>,
    outputs: Vec<(WlOutput, Option<String>)>,
    configures: Vec<ConfigureState>,
    screencopies: Vec<ScreencopyState>,
    export_dmabufs: Vec<ExportDmabufState>,
    wlr_serial: Option<u32>,
    wlr_heads: Vec<TrackedWlrHead>,
    wlr_modes: HashMap<u32, (i32, i32, i32)>,
    wlr_config_results: Vec<WlrConfigResult>,
}

impl Dispatch<WlRegistry, ()> for VirtualTestClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, 1, qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base =
                        Some(registry.bind::<XdgWmBase, _, _>(name, version.min(6), qh, ()));
                }
                "wl_output" => {
                    let idx = state.outputs.len();
                    let output = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, idx);
                    state.outputs.push((output, None));
                }
                "zwlr_screencopy_manager_v1" => {
                    state.screencopy_manager =
                        Some(registry.bind::<ZwlrScreencopyManagerV1, _, _>(
                            name,
                            version.min(3),
                            qh,
                            (),
                        ));
                }
                "zwlr_export_dmabuf_manager_v1" => {
                    state.export_dmabuf_manager =
                        Some(registry.bind::<ZwlrExportDmabufManagerV1, _, _>(name, 1, qh, ()));
                }
                "zwlr_output_manager_v1" => {
                    state.output_manager = Some(registry.bind::<ZwlrOutputManagerV1, _, _>(
                        name,
                        version.min(4),
                        qh,
                        (),
                    ));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlOutput, usize> for VirtualTestClient {
    fn event(
        state: &mut Self,
        _proxy: &WlOutput,
        event: wl_output::Event,
        &idx: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(entry) = state.outputs.get_mut(idx)
        {
            entry.1 = Some(name);
        }
    }
}

impl Dispatch<XdgWmBase, ()> for VirtualTestClient {
    fn event(
        _state: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, usize> for VirtualTestClient {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        &idx: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            if let Some(cfg) = state.configures.get_mut(idx) {
                cfg.serial = Some(serial);
            }
            xdg_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, usize> for VirtualTestClient {
    fn event(
        state: &mut Self,
        _toplevel: &XdgToplevel,
        event: xdg_toplevel::Event,
        &idx: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event
            && let Some(cfg) = state.configures.get_mut(idx)
        {
            cfg.width = width;
            cfg.height = height;
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, usize> for VirtualTestClient {
    fn event(
        state: &mut Self,
        _frame: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        &idx: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let Some(sc) = state.screencopies.get_mut(idx) else {
            return;
        };
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format: WEnum::Value(fmt),
                width,
                height,
                stride,
            } => sc.buffers.push((fmt, width, height, stride)),
            zwlr_screencopy_frame_v1::Event::BufferDone => sc.buffer_done = true,
            zwlr_screencopy_frame_v1::Event::Ready { .. } => sc.ready = true,
            zwlr_screencopy_frame_v1::Event::Failed => sc.failed = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrExportDmabufFrameV1, usize> for VirtualTestClient {
    fn event(
        state: &mut Self,
        _frame: &ZwlrExportDmabufFrameV1,
        event: zwlr_export_dmabuf_frame_v1::Event,
        &idx: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let Some(ed) = state.export_dmabufs.get_mut(idx) else {
            return;
        };
        match event {
            zwlr_export_dmabuf_frame_v1::Event::Cancel {
                reason: WEnum::Value(reason),
            } => ed.cancelled = Some(reason),
            zwlr_export_dmabuf_frame_v1::Event::Ready { .. } => ed.ready = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for VirtualTestClient {
    fn event(
        state: &mut Self,
        _manager: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => {
                state.wlr_heads.push(TrackedWlrHead {
                    resource: head,
                    name: String::new(),
                    enabled: false,
                    scale: 1.0,
                    position: (0, 0),
                    current_mode_size: None,
                    finished: false,
                });
            }
            zwlr_output_manager_v1::Event::Done { serial } => {
                state.wlr_serial = Some(serial);
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(VirtualTestClient, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for VirtualTestClient {
    fn event(
        state: &mut Self,
        head: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let Some(entry) = state.wlr_heads.iter_mut().find(|h| h.resource == *head) else {
            return;
        };
        match event {
            zwlr_output_head_v1::Event::Name { name } => entry.name = name,
            zwlr_output_head_v1::Event::Enabled { enabled } => entry.enabled = enabled != 0,
            zwlr_output_head_v1::Event::Scale { scale } => entry.scale = scale,
            zwlr_output_head_v1::Event::Position { x, y } => entry.position = (x, y),
            zwlr_output_head_v1::Event::CurrentMode { mode } => {
                use wayland_client::Proxy;
                let id = mode.id().protocol_id();
                entry.current_mode_size = state.wlr_modes.get(&id).copied();
            }
            zwlr_output_head_v1::Event::Finished => entry.finished = true,
            _ => {}
        }
    }

    wayland_client::event_created_child!(VirtualTestClient, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for VirtualTestClient {
    fn event(
        state: &mut Self,
        mode: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        use wayland_client::Proxy;
        let id = mode.id().protocol_id();
        let entry = state.wlr_modes.entry(id).or_insert((0, 0, 0));
        match event {
            zwlr_output_mode_v1::Event::Size { width, height } => {
                entry.0 = width;
                entry.1 = height;
            }
            zwlr_output_mode_v1::Event::Refresh { refresh } => {
                entry.2 = refresh;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, usize> for VirtualTestClient {
    fn event(
        state: &mut Self,
        _cfg: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        &idx: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let Some(res) = state.wlr_config_results.get_mut(idx) else {
            return;
        };
        match event {
            zwlr_output_configuration_v1::Event::Succeeded => res.succeeded = true,
            zwlr_output_configuration_v1::Event::Failed => res.failed = true,
            zwlr_output_configuration_v1::Event::Cancelled => res.cancelled = true,
            _ => {}
        }
    }
}

delegate_noop!(VirtualTestClient: ignore WlCompositor);
delegate_noop!(VirtualTestClient: ignore WlSurface);
delegate_noop!(VirtualTestClient: ignore WlShm);
delegate_noop!(VirtualTestClient: ignore WlShmPool);
delegate_noop!(VirtualTestClient: ignore WlBuffer);
delegate_noop!(VirtualTestClient: ignore ZwlrScreencopyManagerV1);
delegate_noop!(VirtualTestClient: ignore ZwlrExportDmabufManagerV1);
delegate_noop!(VirtualTestClient: ignore ZwlrOutputConfigurationHeadV1);

fn connect_virtual_client(
    comp: &mut HeadlessCompositor,
) -> (Connection, EventQueue<VirtualTestClient>, VirtualTestClient) {
    let stream = comp.connect_client().expect("connect wayland client");
    let conn = Connection::from_socket(stream).expect("from_socket");
    let mut queue = conn.new_event_queue::<VirtualTestClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut data = VirtualTestClient::default();
    roundtrip_client(&conn, &mut queue, &mut data, comp, 6);
    (conn, queue, data)
}

#[test]
fn ipc_virtual_output_create_destroy_collisions_and_precedence() {
    let mut cfg = Config::fallback_default();
    let mut dev = OutputConfig::new_device(
        "desk-oled".into(),
        OutputDeviceMatch {
            make: Some("LG".into()),
            model: None,
            serial: None,
            port: None,
        },
    );
    dev.scale = Some(2.0);
    let mut virt_cfg = OutputConfig::new_virtual("stream".into());
    virt_cfg.mode = Some(OutputMode::parse("1280x720@30").unwrap());
    virt_cfg.scale = Some(1.5);
    virt_cfg.position = Some(Point::new(2000, 100));
    cfg.outputs = vec![dev, virt_cfg];

    let mut comp = HeadlessCompositor::new(cfg);
    let sock_path = unique_temp_path("virt-ipc", "sock");
    comp.start_ipc(sock_path.clone()).expect("start IPC");

    // Add a physical output `DP-1` (1920x1080 @ (0, 0)).
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // 1. Auto-named `VIRTUAL-1` falls back to 1920x1080@60, scale 1.0, auto-positioned right of DP-1.
    let resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::OutputCreate {
            name: None,
            mode: None,
            scale: None,
            position: None,
        },
    );
    assert!(resp.ok, "expected ok: {resp:?}");
    let Some(ResponseData::Monitor(v1)) = resp.data else {
        panic!("expected Monitor snapshot, got {resp:?}");
    };
    assert_eq!(v1.output_name, "VIRTUAL-1");
    assert!(v1.is_virtual);
    assert_eq!(v1.geometry.x, 1920);
    assert_eq!(v1.geometry.y, 0);
    assert_eq!(v1.geometry.width, 1920);
    assert_eq!(v1.geometry.height, 1080);

    // 2. Explicit `--name stream` inherits omitted settings from `output-virtual "stream"`,
    //    while explicit `--scale 2.0` overrides KDL's `scale 1.5`.
    let resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::OutputCreate {
            name: Some("stream".into()),
            mode: None,
            scale: Some(2.0),
            position: None,
        },
    );
    assert!(resp.ok, "expected ok: {resp:?}");
    let Some(ResponseData::Monitor(stream)) = resp.data else {
        panic!("expected Monitor snapshot, got {resp:?}");
    };
    assert_eq!(stream.output_name, "stream");
    assert!(stream.is_virtual);
    assert_eq!(stream.geometry.x, 2000);
    assert_eq!(stream.geometry.y, 100);
    // 1280x720 @ scale 2.0 -> 640x360 logical
    assert_eq!(stream.geometry.width, 640);
    assert_eq!(stream.geometry.height, 360);

    // 3. Collision rejections: physical output, existing virtual output, output-device friendly name.
    for colliding in ["DP-1", "VIRTUAL-1", "desk-oled", "", "   "] {
        let err_resp = ipc_request(
            &mut comp,
            &sock_path,
            &Request::OutputCreate {
                name: Some(colliding.into()),
                mode: None,
                scale: None,
                position: None,
            },
        );
        assert!(
            !err_resp.ok,
            "expected collision/empty rejection for '{colliding}'"
        );
    }

    // 4. Reject invalid mode / scale.
    let bad_scale = ipc_request(
        &mut comp,
        &sock_path,
        &Request::OutputCreate {
            name: Some("bad-scale".into()),
            mode: None,
            scale: Some(0.0),
            position: None,
        },
    );
    assert!(!bad_scale.ok);
    let bad_mode = ipc_request(
        &mut comp,
        &sock_path,
        &Request::OutputCreate {
            name: Some("bad-mode".into()),
            mode: Some(OutputModeSpec {
                width: 0,
                height: 720,
                refresh_mhz: Some(60_000),
            }),
            scale: None,
            position: None,
        },
    );
    assert!(!bad_mode.ok);

    // 5. Reject destroying a physical output and an unknown output.
    let destroy_phys = ipc_request(
        &mut comp,
        &sock_path,
        &Request::OutputDestroy {
            name: "DP-1".into(),
        },
    );
    assert!(!destroy_phys.ok);
    assert!(
        destroy_phys
            .error
            .as_deref()
            .is_some_and(|e| e.contains("non-virtual"))
    );

    let destroy_unknown = ipc_request(
        &mut comp,
        &sock_path,
        &Request::OutputDestroy {
            name: "NOPE-9".into(),
        },
    );
    assert!(!destroy_unknown.ok);

    // 6. Query::Monitors reports both physical and virtual outputs accurately.
    let q = ipc_request(&mut comp, &sock_path, &Request::Query(Query::Monitors));
    let Some(ResponseData::Monitors(monitors)) = q.data else {
        panic!("expected Monitors, got {q:?}");
    };
    assert_eq!(monitors.len(), 3);
    assert!(
        !monitors
            .iter()
            .find(|m| m.output_name == "DP-1")
            .unwrap()
            .is_virtual
    );
    assert!(
        monitors
            .iter()
            .find(|m| m.output_name == "VIRTUAL-1")
            .unwrap()
            .is_virtual
    );
    assert!(
        monitors
            .iter()
            .find(|m| m.output_name == "stream")
            .unwrap()
            .is_virtual
    );

    // 7. Destroying VIRTUAL-1 succeeds and allows VIRTUAL-1 to be auto-allocated again.
    let destroy_v1 = ipc_request(
        &mut comp,
        &sock_path,
        &Request::OutputDestroy {
            name: "VIRTUAL-1".into(),
        },
    );
    assert!(destroy_v1.ok, "expected ok destroy: {destroy_v1:?}");

    let recreated = ipc_request(
        &mut comp,
        &sock_path,
        &Request::OutputCreate {
            name: None,
            mode: None,
            scale: None,
            position: None,
        },
    );
    let Some(ResponseData::Monitor(recreated_snap)) = recreated.data else {
        panic!("expected Monitor snapshot");
    };
    assert_eq!(recreated_snap.output_name, "VIRTUAL-1");

    let _ = fs::remove_file(&sock_path);
}

#[test]
fn virtual_output_offscreen_render_capture_idle_pacing_wlr_randr_reload_and_destroy() {
    let mut cfg = Config::fallback_default();
    cfg.general.outer_gap = 0;
    cfg.general.inner_gap = 0;
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);

    let mut renderer = create_offscreen_renderer();
    let mut cursor_cache = CursorThemeCache::from_config(&comp.state().config.cursor);
    let mut virtual_mgr = VirtualOutputManager::new();
    let loop_handle = comp.state().loop_handle.clone();

    // Start with a physical output DP-1 (640x480 @ (0, 0)).
    let phys_mid = comp.add_output("DP-1", (640, 480), 1.0, (0, 0));

    // Create a virtual output `VIRTUAL-1` (320x240 @ 60Hz, scale 1.0, right of DP-1).
    let v_snap = comp
        .state_mut()
        .create_virtual_output(
            None,
            Some(OutputModeSpec {
                width: 320,
                height: 240,
                refresh_mhz: Some(60_000),
            }),
            Some(1.0),
            None,
        )
        .expect("create VIRTUAL-1");
    let virt_mid = v_snap.id;
    assert_eq!(v_snap.output_name, "VIRTUAL-1");
    assert_eq!(v_snap.geometry.x, 640);
    comp.flush();

    // Focus the virtual output so the newly mapped Wayland client tiles directly onto VIRTUAL-1.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Next,
        })
        .expect("focus virtual monitor");
    assert_eq!(comp.state().core.focused_monitor, Some(virt_mid));

    // Connect a Wayland client and map a solid bright-green window on VIRTUAL-1.
    let (conn, mut queue, mut client) = connect_virtual_client(&mut comp);
    let qh = queue.handle();
    let compositor = client.compositor.as_ref().expect("wl_compositor").clone();
    let shm = client.shm.as_ref().expect("wl_shm").clone();
    let wm_base = client.wm_base.as_ref().expect("xdg_wm_base").clone();

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, 0);
    let _toplevel = xdg_surface.get_toplevel(&qh, 0);
    client.configures.push(ConfigureState::default());
    surface.commit();
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 8);

    let cfg_w = client.configures[0].width.max(320);
    let cfg_h = client.configures[0].height.max(240);
    let (_pool, buf) = create_shm_buffer_fn(&shm, &qh, cfg_w, cfg_h, |_, _| [20, 220, 60, 255]);
    surface.attach(Some(&buf), 0, 0);
    surface.damage_buffer(0, 0, cfg_w, cfg_h);
    surface.commit();
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 8);

    // Verify window is mapped on VIRTUAL-1.
    assert_eq!(comp.state().mapped_windows.len(), 1);
    let wid = *comp.state().mapped_windows.keys().next().unwrap();
    assert_eq!(comp.state().core.monitor_for_window(wid), Some(virt_mid));

    // --- 1. Render via VirtualOutputManager & assert FBO pixels ---
    let t0 = Instant::now();
    let tick1 = virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t0,
        Duration::from_millis(16),
    );
    assert_eq!(tick1.rendered, vec![virt_mid]);
    assert_eq!(tick1.damaged, vec![virt_mid]);
    assert_eq!(virtual_mgr.target_size(virt_mid), Some((320, 240).into()));

    let (rw, rh, rgba) = virtual_mgr
        .read_pixels(&mut renderer, virt_mid)
        .expect("read_pixels from virtual FBO");
    assert_eq!((rw, rh), (320, 240));
    let img = RgbaImage {
        width: rw,
        height: rh,
        rgba,
    };
    assert_rgb_near(img.pixel(160, 120), [20, 220, 60], 2, "virtual FBO center");

    // --- 2. Idle virtual output does NOT arm timer or busy-spin ---
    let tick_idle = virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t0 + Duration::from_millis(5),
        Duration::from_millis(21),
    );
    assert!(tick_idle.rendered.is_empty());
    assert!(
        !virtual_mgr.has_armed_timer(),
        "idle virtual output must not arm a pacing timer"
    );

    // --- 3. Damage arriving within frame interval arms pacing timer, then renders once elapsed ---
    comp.state_mut().redraw_requested.insert(virt_mid);
    let tick_throttled = virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t0 + Duration::from_millis(5),
        Duration::from_millis(21),
    );
    assert!(tick_throttled.rendered.is_empty());
    assert!(
        virtual_mgr.has_armed_timer(),
        "throttled virtual output with pending damage must arm pacing timer"
    );

    // Pausing disarms the timer and suppresses rendering even past the deadline.
    virtual_mgr.pause(&loop_handle);
    assert!(!virtual_mgr.has_armed_timer());
    let tick_paused = virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t0 + Duration::from_millis(30),
        Duration::from_millis(46),
    );
    assert!(tick_paused.rendered.is_empty());

    // Resuming renders immediately and disarms the timer once idle again.
    virtual_mgr.resume();
    let tick_resumed = virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t0 + Duration::from_millis(30),
        Duration::from_millis(46),
    );
    assert_eq!(tick_resumed.rendered, vec![virt_mid]);
    assert!(!virtual_mgr.has_armed_timer());

    // --- 4. Capture via zwlr_screencopy_manager_v1 (SHM) & export-dmabuf cancellation ---
    let virt_wl_output = client
        .outputs
        .iter()
        .find(|(_, name)| name.as_deref() == Some("VIRTUAL-1"))
        .map(|(o, _)| o.clone())
        .expect("client should see VIRTUAL-1 wl_output");

    let sc_mgr = client
        .screencopy_manager
        .as_ref()
        .expect("zwlr_screencopy_manager_v1")
        .clone();
    client.screencopies.push(ScreencopyState::default());
    let sc_frame = sc_mgr.capture_output(0, &virt_wl_output, &qh, 0);
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 6);
    assert!(client.screencopies[0].buffer_done);

    let sc_path = unique_temp_path("virt-sc", "bin");
    let sc_size = 320 * 240 * 4;
    let mut sc_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&sc_path)
        .expect("create screencopy shm");
    sc_file.write_all(&vec![0u8; sc_size]).unwrap();
    let sc_pool = shm.create_pool(sc_file.as_fd(), sc_size as i32, &qh, ());
    let sc_buf = sc_pool.create_buffer(0, 320, 240, 320 * 4, wl_shm::Format::Argb8888, &qh, ());
    sc_frame.copy(&sc_buf);

    // Also request export-dmabuf to verify clean CancelReason::Permanent when allocator is None.
    let ed_mgr = client
        .export_dmabuf_manager
        .as_ref()
        .expect("zwlr_export_dmabuf_manager_v1")
        .clone();
    client.export_dmabufs.push(ExportDmabufState::default());
    let _ed_frame = ed_mgr.capture_output(0, &virt_wl_output, &qh, 0);
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 4);

    let t_cap = t0 + Duration::from_millis(60);
    virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t_cap,
        Duration::from_millis(76),
    );
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 6);

    assert!(
        client.screencopies[0].ready,
        "screencopy frame should be ready"
    );
    assert!(!client.screencopies[0].failed);
    let sc_img = read_shm_bgra_as_rgba(&mut sc_file, 320, 240);
    assert_rgb_near(
        sc_img.pixel(160, 120),
        [20, 220, 60],
        2,
        "screencopy center",
    );

    // Also exercise `copy_with_damage`: must stay pending (and not arm a timer) while idle,
    // then complete once the window commits new damage.
    client.screencopies.push(ScreencopyState::default());
    let sc_dmg_frame = sc_mgr.capture_output(0, &virt_wl_output, &qh, 1);
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 6);
    assert!(client.screencopies[1].buffer_done);
    sc_dmg_frame.copy_with_damage(&sc_buf);
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 4);

    let t_cap = t_cap + Duration::from_millis(30);
    let tick_no_dmg = virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t_cap,
        Duration::from_millis(106),
    );
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 4);
    assert!(tick_no_dmg.rendered.is_empty());
    assert!(!virtual_mgr.has_armed_timer());
    assert!(
        !client.screencopies[1].ready,
        "copy_with_damage must wait for actual output damage"
    );

    // Commit a solid blue frame to trigger damage on VIRTUAL-1.
    let (_pool2, buf2) = create_shm_buffer_fn(&shm, &qh, cfg_w, cfg_h, |_, _| [40, 80, 230, 255]);
    surface.attach(Some(&buf2), 0, 0);
    surface.damage_buffer(0, 0, cfg_w, cfg_h);
    surface.commit();
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 6);

    let t_cap = t_cap + Duration::from_millis(30);
    let tick_with_dmg = virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t_cap,
        Duration::from_millis(136),
    );
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 6);
    assert_eq!(tick_with_dmg.damaged, vec![virt_mid]);
    assert!(
        client.screencopies[1].ready,
        "copy_with_damage should complete after output damage"
    );
    assert!(!client.screencopies[1].failed);
    let sc_dmg_img = read_shm_bgra_as_rgba(&mut sc_file, 320, 240);
    assert_rgb_near(
        sc_dmg_img.pixel(160, 120),
        [40, 80, 230],
        2,
        "copy_with_damage center",
    );
    let _ = fs::remove_file(&sc_path);

    assert_eq!(
        client.export_dmabufs[0].cancelled,
        Some(CancelReason::Permanent),
        "export-dmabuf without GBM allocator must cancel with Permanent"
    );

    // --- 5. wlr-randr (`zwlr_output_manager_v1`) custom mode + scale change ---
    let out_mgr = client
        .output_manager
        .as_ref()
        .expect("zwlr_output_manager_v1")
        .clone();
    let serial = client.wlr_serial.expect("wlr serial");
    let dp1_head = client
        .wlr_heads
        .iter()
        .find(|h| h.name == "DP-1" && !h.finished)
        .expect("DP-1 head")
        .resource
        .clone();
    let virt_head = client
        .wlr_heads
        .iter()
        .find(|h| h.name == "VIRTUAL-1" && !h.finished)
        .expect("VIRTUAL-1 head")
        .resource
        .clone();

    client.wlr_config_results.push(WlrConfigResult::default());
    let wlr_cfg = out_mgr.create_configuration(serial, &qh, 0);
    let _dp1_cfg = wlr_cfg.enable_head(&dp1_head, &qh, ());
    let virt_cfg_head = wlr_cfg.enable_head(&virt_head, &qh, ());
    virt_cfg_head.set_custom_mode(400, 300, 0); // refresh 0 -> 60_000 mHz
    virt_cfg_head.set_scale(2.0);
    virt_cfg_head.set_position(640, 0);
    wlr_cfg.apply();
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 8);

    assert!(
        client.wlr_config_results[0].succeeded,
        "wlr-randr custom mode on virtual output should succeed: {:?}",
        client.wlr_config_results[0]
    );
    let mon_after_wlr = comp.state().core.monitors.get(virt_mid).unwrap();
    // 400x300 @ scale 2.0 -> 200x150 logical
    assert_eq!(mon_after_wlr.geometry.width, 200);
    assert_eq!(mon_after_wlr.geometry.height, 150);

    // Next VirtualOutputManager tick reallocates FBO to 400x300.
    virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t_cap + Duration::from_millis(30),
        Duration::from_millis(106),
    );
    assert_eq!(virtual_mgr.target_size(virt_mid), Some((400, 300).into()));

    // --- 6. config.kdl reload (`output-virtual`) updates virtual output ---
    // Clear wlr override so KDL reload takes effect (just like a virtual output not overridden by wlr-randr).
    comp.state_mut().wlr_output_overrides.remove("VIRTUAL-1");
    let cfg_path = unique_temp_path("virt-reload", "kdl");
    fs::write(
        &cfg_path,
        r#"
output-virtual "VIRTUAL-1" {
    mode "480x360@60"
    scale 1.5
    position x=700 y=20
}
"#,
    )
    .expect("write reload config");
    comp.state_mut().config_source = Some(ConfigSource::Explicit(cfg_path.clone()));
    reload_config(comp.state_mut()).expect("reload config");
    assert!(comp.state().output_config_dirty);
    comp.state_mut().output_config_dirty = false;
    comp.state_mut().reconcile_virtual_outputs();

    let mon_after_reload = comp.state().core.monitors.get(virt_mid).unwrap();
    // 480/1.5 = 320, 360/1.5 = 240
    assert_eq!(mon_after_reload.geometry.x, 700);
    assert_eq!(mon_after_reload.geometry.y, 20);
    assert_eq!(mon_after_reload.geometry.width, 320);
    assert_eq!(mon_after_reload.geometry.height, 240);

    virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t_cap + Duration::from_millis(60),
        Duration::from_millis(136),
    );
    assert_eq!(virtual_mgr.target_size(virt_mid), Some((480, 360).into()));

    // Verify `output-virtual` `enabled #false` detaches from leaf-core while keeping the virtual
    // output registered, and `enabled #true` re-attaches it with `is_virtual == true`.
    fs::write(
        &cfg_path,
        r#"
output-virtual "VIRTUAL-1" {
    enabled #false
}
"#,
    )
    .expect("write disable config");
    reload_config(comp.state_mut()).expect("reload disable config");
    comp.state_mut().output_config_dirty = false;
    comp.state_mut().reconcile_virtual_outputs();
    assert!(comp.state().is_virtual_output("VIRTUAL-1"));
    assert!(comp.state().core.monitors.get(virt_mid).is_none());
    assert!(
        comp.state()
            .output_management_state
            .head("VIRTUAL-1")
            .is_some_and(|h| !h.enabled)
    );

    fs::write(
        &cfg_path,
        r#"
output-virtual "VIRTUAL-1" {
    enabled #true
    mode "480x360@60"
    scale 1.5
    position x=700 y=20
}
"#,
    )
    .expect("write re-enable config");
    reload_config(comp.state_mut()).expect("reload re-enable config");
    comp.state_mut().output_config_dirty = false;
    comp.state_mut().reconcile_virtual_outputs();
    let virt_mid = comp
        .state()
        .virtual_outputs
        .get("VIRTUAL-1")
        .and_then(|r| r.monitor_id)
        .expect("VIRTUAL-1 re-enabled");
    assert!(comp.state().core.monitors.get(virt_mid).unwrap().is_virtual);
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 6);
    let _ = fs::remove_file(&cfg_path);

    // --- 7. output destroy detaches virtual output & preserves workspace/windows ---
    let virt_ws_id = comp
        .state()
        .core
        .monitors
        .get(virt_mid)
        .unwrap()
        .active_workspace;
    comp.state_mut()
        .destroy_virtual_output("VIRTUAL-1")
        .expect("destroy VIRTUAL-1");
    roundtrip_client(&conn, &mut queue, &mut client, &mut comp, 6);

    assert!(!comp.state().is_virtual_output("VIRTUAL-1"));
    assert!(comp.state().core.monitors.get(virt_mid).is_none());
    assert!(comp.state().core.monitors.get(phys_mid).is_some());
    // Workspace and window are preserved in `leaf-core` and remembered in `last_workspace_by_output`.
    assert!(comp.state().core.workspaces.get(virt_ws_id).is_some());
    assert!(comp.state().core.windows.get(wid).is_some());
    assert_eq!(
        comp.state().core.last_workspace_by_output.get("VIRTUAL-1"),
        Some(&virt_ws_id)
    );
    // The wlr output head for VIRTUAL-1 received `finished`.
    assert!(
        client
            .wlr_heads
            .iter()
            .any(|h| h.name == "VIRTUAL-1" && h.finished)
    );
    // VirtualOutputManager cleans up the destroyed output's FBO target.
    virtual_mgr.tick(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        &loop_handle,
        t_cap + Duration::from_millis(90),
        Duration::from_millis(166),
    );
    assert_eq!(virtual_mgr.target_size(virt_mid), None);
    assert!(!virtual_mgr.has_armed_timer());
}
