//! Offscreen `GlesRenderer` FBO pixel-assertion tests for `leaf`.
//!
//! Verifies fractional-scaling edge rounding (zero seams/overlaps at `1.5x`), uniform physical
//! border thickness at `1.5x` and `2.0x`, CSD `window_geometry` offset alignment, oversized
//! client buffer clipping, alpha-blended drop-preview + internal-`Split` overlays, layer ordering,
//! session-lock opacity, and `zwlr_screencopy_manager_v1` pixel readback.

mod common;

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsFd;

use common::{
    RgbaImage, assert_rgb_near, create_offscreen_renderer, create_shm_buffer_fn,
    read_shm_bgra_as_rgba, roundtrip_client, unique_temp_path,
};

use leaf::handlers::screencopy;
use leaf::input::keybinds::handle_key_event;
use leaf::input::pointer;
use leaf::render;
use leaf::render::cursor::CursorThemeCache;
use leaf::render::geometry::{PhysicalWindowFrame, round_rect_edges};
use leaf::{HeadlessCompositor, SessionLockState};
use leaf_config::{Color, Config};
use leaf_core::{
    CoreAction, CoreEvent, Direction, FocusDirection, LayoutSelection, LeafContent, Rect,
    compute_layout,
};
use smithay::backend::allocator::Fourcc;
use smithay::backend::input::{ButtonState, InputTime, KeyState, Keycode};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{GlesRenderbuffer, GlesRenderer};
use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::utils::{Buffer, Physical, Point, Rectangle, Scale, Size, Transform};
use std::time::Duration;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::{
    DndAction as ClientDndAction, WlDataDeviceManager,
};
use wayland_client::protocol::wl_data_offer::WlDataOffer;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
    self, ExtSessionLockSurfaceV1,
};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1;
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_v1::WpAlphaModifierV1;
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::shell::client::xdg_popup::{self, XdgPopup};
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor, Gravity, XdgPositioner};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_manager_v2::ZwpInputMethodManagerV2;
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::ZwpInputMethodV2;
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer as ClientLayer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor as LayerAnchor, ZwlrLayerSurfaceV1,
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
struct ScreencopyFrameEvents {
    buffer: Option<(wl_shm::Format, u32, u32, u32)>,
    buffers: Vec<(wl_shm::Format, u32, u32, u32)>,
    buffer_done: bool,
    flags: Option<zwlr_screencopy_frame_v1::Flags>,
    damage: Vec<(u32, u32, u32, u32)>,
    ready: bool,
    failed: bool,
}

#[derive(Default)]
struct ClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    layer_shell: Option<ZwlrLayerShellV1>,
    session_lock_manager: Option<ExtSessionLockManagerV1>,
    screencopy_manager: Option<ZwlrScreencopyManagerV1>,
    data_device_manager: Option<WlDataDeviceManager>,
    single_pixel_buffer_manager: Option<WpSinglePixelBufferManagerV1>,
    alpha_modifier: Option<WpAlphaModifierV1>,
    viewporter: Option<WpViewporter>,
    text_input_manager: Option<ZwpTextInputManagerV3>,
    input_method_manager: Option<ZwpInputMethodManagerV2>,
    outputs: Vec<WlOutput>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    pointer_enter_serial: Option<u32>,
    pointer_button_serial: Option<u32>,
    last_configure: ConfigureState,
    lock_locked: bool,
    frame_done_count: u32,
    screencopy: ScreencopyFrameEvents,
}

impl Dispatch<WlRegistry, ()> for ClientData {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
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
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => {
                    state
                        .outputs
                        .push(registry.bind(name, version.min(4), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    state.session_lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwlr_screencopy_manager_v1" => {
                    state.screencopy_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wl_data_device_manager" => {
                    state.data_device_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wp_single_pixel_buffer_manager_v1" => {
                    state.single_pixel_buffer_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_alpha_modifier_v1" => {
                    state.alpha_modifier = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_viewporter" => {
                    state.viewporter = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_text_input_manager_v3" => {
                    state.text_input_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_input_method_manager_v2" => {
                    state.input_method_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<XdgWmBase, ()> for ClientData {
    fn event(
        _: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for ClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.last_configure.serial = Some(serial);
            xdg_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            state.last_configure.width = width;
            state.last_configure.height = height;
        }
    }
}

impl Dispatch<XdgPopup, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &XdgPopup,
        _: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlCallback, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.frame_done_count += 1;
        }
    }
}

impl Dispatch<WlSeat, ()> for ClientData {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities } = event
            && let wayland_client::WEnum::Value(caps) = capabilities
            && caps.contains(wl_seat::Capability::Pointer)
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<WlPointer, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { serial, .. } => {
                state.pointer_enter_serial = Some(serial);
            }
            wl_pointer::Event::Button {
                serial,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                state.pointer_button_serial = Some(serial);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for ClientData {
    fn event(
        _: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = event {
            layer_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, ext_session_lock_v1::Event::Locked) {
            state.lock_locked = true;
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for ClientData {
    fn event(
        _: &mut Self,
        lock_surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure { serial, .. } = event {
            lock_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format: WEnum::Value(format),
                width,
                height,
                stride,
            } => {
                state.screencopy.buffer = Some((format, width, height, stride));
                state
                    .screencopy
                    .buffers
                    .push((format, width, height, stride));
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => {
                state.screencopy.buffer_done = true;
            }
            zwlr_screencopy_frame_v1::Event::Flags {
                flags: WEnum::Value(flags),
            } => {
                state.screencopy.flags = Some(flags);
            }
            zwlr_screencopy_frame_v1::Event::Damage {
                x,
                y,
                width,
                height,
            } => {
                state.screencopy.damage.push((x, y, width, height));
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                state.screencopy.ready = true;
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                state.screencopy.failed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &WlDataDevice,
        _: wayland_client::protocol::wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }

    wayland_client::event_created_child!(
        ClientData,
        WlDataDevice,
        [
            wayland_client::protocol::wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())
        ]
    );
}

delegate_noop!(ClientData: ignore WlCompositor);
delegate_noop!(ClientData: ignore WlShm);
delegate_noop!(ClientData: ignore WlShmPool);
delegate_noop!(ClientData: ignore WlBuffer);
delegate_noop!(ClientData: ignore WlSurface);
delegate_noop!(ClientData: ignore WlOutput);
delegate_noop!(ClientData: ignore WlDataDeviceManager);
delegate_noop!(ClientData: ignore WlDataSource);
delegate_noop!(ClientData: ignore WlDataOffer);
delegate_noop!(ClientData: ignore XdgPositioner);
delegate_noop!(ClientData: ignore ZwlrLayerShellV1);
delegate_noop!(ClientData: ignore ExtSessionLockManagerV1);
delegate_noop!(ClientData: ignore ZwlrScreencopyManagerV1);
delegate_noop!(ClientData: ignore WpSinglePixelBufferManagerV1);
delegate_noop!(ClientData: ignore WpAlphaModifierV1);
delegate_noop!(ClientData: ignore WpAlphaModifierSurfaceV1);
delegate_noop!(ClientData: ignore WpViewporter);
delegate_noop!(ClientData: ignore WpViewport);
delegate_noop!(ClientData: ignore ZwpTextInputManagerV3);
delegate_noop!(ClientData: ignore ZwpTextInputV3);
delegate_noop!(ClientData: ignore ZwpInputMethodManagerV2);
delegate_noop!(ClientData: ignore ZwpInputMethodV2);
delegate_noop!(ClientData: ignore ZwpInputPopupSurfaceV2);

struct TestClient {
    conn: Connection,
    queue: EventQueue<ClientData>,
    qh: QueueHandle<ClientData>,
    data: ClientData,
}

impl TestClient {
    fn connect(compositor: &mut HeadlessCompositor) -> Self {
        let stream = compositor
            .connect_client()
            .expect("failed to connect client");
        let conn = Connection::from_socket(stream).expect("failed to wrap client socket");
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            qh,
            data: ClientData::default(),
        };
        client.roundtrip(compositor);
        client
    }

    fn roundtrip(&mut self, compositor: &mut HeadlessCompositor) {
        roundtrip_client(&self.conn, &mut self.queue, &mut self.data, compositor, 8);
    }

    fn create_shm_buffer_fn(
        &self,
        width: i32,
        height: i32,
        pixel_rgba: impl FnMut(i32, i32) -> [u8; 4],
    ) -> (WlShmPool, WlBuffer) {
        let shm = self.data.shm.as_ref().expect("wl_shm not bound");
        create_shm_buffer_fn(shm, &self.qh, width, height, pixel_rgba)
    }

    /// Create an `xdg_toplevel`, complete initial configure, attach a solid-color SHM buffer
    /// matching the configured size, and commit.
    fn map_solid_window(
        &mut self,
        compositor: &mut HeadlessCompositor,
        rgba: [u8; 4],
    ) -> MappedWindow {
        let wl_compositor = self.data.compositor.as_ref().unwrap().clone();
        let wm_base = self.data.wm_base.as_ref().unwrap().clone();
        let surface = wl_compositor.create_surface(&self.qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &self.qh, ());
        let toplevel = xdg_surface.get_toplevel(&self.qh, ());
        surface.commit();
        self.roundtrip(compositor);

        let w = self.data.last_configure.width.max(1);
        let h = self.data.last_configure.height.max(1);
        let (pool, buffer) = self.create_shm_buffer_fn(w, h, |_, _| rgba);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        self.roundtrip(compositor);

        MappedWindow {
            surface,
            xdg_surface,
            _toplevel: toplevel,
            _pool: pool,
            _buffer: buffer,
        }
    }

    fn reattach_solid(
        &mut self,
        compositor: &mut HeadlessCompositor,
        win: &mut MappedWindow,
        w: i32,
        h: i32,
        rgba: [u8; 4],
    ) {
        let (pool, buffer) = self.create_shm_buffer_fn(w, h, |_, _| rgba);
        win.surface.attach(Some(&buffer), 0, 0);
        win.surface.damage_buffer(0, 0, w, h);
        win.surface.commit();
        win._pool = pool;
        win._buffer = buffer;
        self.roundtrip(compositor);
    }
}

struct MappedWindow {
    surface: WlSurface,
    xdg_surface: XdgSurface,
    _toplevel: XdgToplevel,
    _pool: WlShmPool,
    _buffer: WlBuffer,
}

fn render_output_to_rgba(
    renderer: &mut GlesRenderer,
    compositor: &mut HeadlessCompositor,
    monitor_id: leaf_core::MonitorId,
) -> RgbaImage {
    let state = compositor.state_mut();
    let output = state
        .outputs
        .get(&monitor_id)
        .expect("monitor output missing");
    let phys_size = output.current_mode().expect("output mode missing").size;
    let scale = output.current_scale().fractional_scale();

    let buf_size: Size<i32, Buffer> = (phys_size.w, phys_size.h).into();
    let mut renderbuffer: GlesRenderbuffer =
        Offscreen::<GlesRenderbuffer>::create_buffer(renderer, Fourcc::Abgr8888, buf_size)
            .expect("failed to create offscreen GlesRenderbuffer");

    let layout = (!state.is_session_locked())
        .then(|| compute_layout(&state.core, monitor_id))
        .flatten();
    let elements = render::assemble_output_elements(renderer, state, monitor_id, layout.as_ref());
    let clear_color = render::output_clear_color(
        &state.config.general,
        !state.is_session_locked() && layout.as_ref().is_some_and(|l| l.fullscreen.is_some()),
    );
    let mut damage_tracker =
        OutputDamageTracker::new(phys_size, Scale::from(scale), Transform::Normal);

    let mut fb = renderer
        .bind(&mut renderbuffer)
        .expect("failed to bind offscreen renderbuffer");
    damage_tracker
        .render_output(renderer, &mut fb, 0, &elements, clear_color)
        .expect("OutputDamageTracker::render_output failed");

    let mapping = renderer
        .copy_framebuffer(&fb, Rectangle::from_size(buf_size), Fourcc::Abgr8888)
        .expect("copy_framebuffer failed");
    let rgba = renderer
        .map_texture(&mapping)
        .expect("map_texture failed")
        .to_vec();

    RgbaImage {
        width: phys_size.w as u32,
        height: phys_size.h as u32,
        rgba,
    }
}

#[test]
fn fractional_scale_adjacent_tiled_windows_have_zero_seams_or_overlaps() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(255, 0, 255, 255); // unmistakable magenta
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(config);
    // 300x200 physical @ 1.5x -> 200x134 logical (forces fractional half-pixel splits).
    let mid = comp.add_output("eDP-1", (300, 200), 1.5, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut c2 = TestClient::connect(&mut comp);
    let mut c3 = TestClient::connect(&mut comp);

    let red = [255, 0, 0, 255];
    let green = [0, 255, 0, 255];
    let blue = [0, 0, 255, 255];

    let mut w1 = c1.map_solid_window(&mut comp, red);
    let mut w2 = c2.map_solid_window(&mut comp, green);
    let mut w3 = c3.map_solid_window(&mut comp, blue);

    // Re-attach buffers matching each window's final tiled slot size.
    let layout = compute_layout(&comp.state().core, mid).unwrap();
    assert_eq!(layout.leaves.len(), 3);
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    c3.roundtrip(&mut comp);
    let w1_cfg = c1.data.last_configure.clone();
    let w2_cfg = c2.data.last_configure.clone();
    let w3_cfg = c3.data.last_configure.clone();
    c1.reattach_solid(&mut comp, &mut w1, w1_cfg.width, w1_cfg.height, red);
    c2.reattach_solid(&mut comp, &mut w2, w2_cfg.width, w2_cfg.height, green);
    c3.reattach_solid(&mut comp, &mut w3, w3_cfg.width, w3_cfg.height, blue);

    let img = render_output_to_rgba(&mut renderer, &mut comp, mid);

    // 1. Zero magenta background pixels anywhere in the 300x200 output (no 1-px seams!).
    for y in 0..img.height as i32 {
        for x in 0..img.width as i32 {
            let px = img.pixel(x, y);
            assert_ne!(
                [px[0], px[1], px[2]],
                [255, 0, 255],
                "background seam detected at physical pixel ({x}, {y})"
            );
        }
    }

    // 2. Every pixel inside each leaf's edge-rounded physical rect matches its exact window color.
    let window_colors = [red, green, blue];
    for (idx, leaf) in layout.leaves.iter().enumerate() {
        let phys = round_rect_edges(leaf.frame_rect, 1.5);
        let x1 = (phys.loc.x + phys.size.w).min(img.width as i32);
        let y1 = (phys.loc.y + phys.size.h).min(img.height as i32);
        let expected = [
            window_colors[idx][0],
            window_colors[idx][1],
            window_colors[idx][2],
        ];
        for y in phys.loc.y..y1 {
            for x in phys.loc.x..x1 {
                assert_rgb_near(
                    img.pixel(x, y),
                    expected,
                    1,
                    &format!("leaf {idx} at ({x}, {y})"),
                );
            }
        }
    }
}

#[test]
fn uniform_physical_border_thickness_at_1_5x_and_2_0x() {
    let mut renderer = create_offscreen_renderer();

    for (scale, expected_border_phys) in [(1.5, 3), (2.0, 4)] {
        let mut config = Config::default();
        config.general.background = Color::from_rgba(0, 0, 0, 255);
        config.general.inner_gap = 0;
        config.general.outer_gap = 0;
        config.general.smart_gaps = false;
        config.general.smart_borders = false;
        config.theme.border_width = 2;
        config.theme.focused_border = Color::from_rgba(0, 255, 0, 255);
        config.theme.unfocused_border = Color::from_rgba(0, 0, 255, 255);

        let mut comp = HeadlessCompositor::new(config);
        let mid = comp.add_output("DP-1", (360, 240), scale, (0, 0));

        let mut c1 = TestClient::connect(&mut comp);
        let mut c2 = TestClient::connect(&mut comp);

        let mut w1 = c1.map_solid_window(&mut comp, [255, 0, 0, 255]);
        let mut w2 = c2.map_solid_window(&mut comp, [255, 255, 0, 255]);

        c1.roundtrip(&mut comp);
        c2.roundtrip(&mut comp);
        let w1_cfg = c1.data.last_configure.clone();
        let w2_cfg = c2.data.last_configure.clone();
        c1.reattach_solid(
            &mut comp,
            &mut w1,
            w1_cfg.width,
            w1_cfg.height,
            [255, 0, 0, 255],
        );
        c2.reattach_solid(
            &mut comp,
            &mut w2,
            w2_cfg.width,
            w2_cfg.height,
            [255, 255, 0, 255],
        );

        let img = render_output_to_rgba(&mut renderer, &mut comp, mid);
        let layout = compute_layout(&comp.state().core, mid).unwrap();
        let focused_wid = comp.state().core.derived_focused_window();

        for leaf in &layout.leaves {
            let LeafContent::Window(wid) = leaf.content else {
                continue;
            };
            let border_rgb = if Some(wid) == focused_wid {
                [0, 255, 0]
            } else {
                [0, 0, 255]
            };

            let output_phys_bounds =
                Rectangle::from_size(Size::from((img.width as i32, img.height as i32)));
            let frame = PhysicalWindowFrame::from_logical(
                leaf.frame_rect,
                (0, 0),
                output_phys_bounds,
                leaf.border_width,
                scale,
                true,
            );
            let x0 = frame.frame_phys.loc.x;
            let y0 = frame.frame_phys.loc.y;
            let x1 = (x0 + frame.frame_phys.size.w).min(img.width as i32) - 1;
            let y1 = (y0 + frame.frame_phys.size.h).min(img.height as i32) - 1;
            let mid_x = (x0 + x1) / 2;
            let mid_y = (y0 + y1) / 2;

            let mut top_w = 0;
            while y0 + top_w <= y1
                && [
                    img.pixel(mid_x, y0 + top_w)[0],
                    img.pixel(mid_x, y0 + top_w)[1],
                    img.pixel(mid_x, y0 + top_w)[2],
                ] == border_rgb
            {
                top_w += 1;
            }
            let mut bottom_w = 0;
            while y1 - bottom_w >= y0
                && [
                    img.pixel(mid_x, y1 - bottom_w)[0],
                    img.pixel(mid_x, y1 - bottom_w)[1],
                    img.pixel(mid_x, y1 - bottom_w)[2],
                ] == border_rgb
            {
                bottom_w += 1;
            }
            let mut left_w = 0;
            while x0 + left_w <= x1
                && [
                    img.pixel(x0 + left_w, mid_y)[0],
                    img.pixel(x0 + left_w, mid_y)[1],
                    img.pixel(x0 + left_w, mid_y)[2],
                ] == border_rgb
            {
                left_w += 1;
            }
            let mut right_w = 0;
            while x1 - right_w >= x0
                && [
                    img.pixel(x1 - right_w, mid_y)[0],
                    img.pixel(x1 - right_w, mid_y)[1],
                    img.pixel(x1 - right_w, mid_y)[2],
                ] == border_rgb
            {
                right_w += 1;
            }

            assert_eq!(
                (top_w, bottom_w, left_w, right_w),
                (
                    expected_border_phys,
                    expected_border_phys,
                    expected_border_phys,
                    expected_border_phys
                ),
                "non-uniform border thickness at scale {scale}"
            );
        }
    }
}

#[test]
fn csd_window_geometry_offset_aligns_flush_with_server_border() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 3;
    config.theme.focused_border = Color::from_rgba(0, 255, 0, 255);

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 160), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let wl_compositor = client.data.compositor.as_ref().unwrap().clone();
    let wm_base = client.data.wm_base.as_ref().unwrap().clone();
    let surface = wl_compositor.create_surface(&client.qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &client.qh, ());
    let _toplevel = xdg_surface.get_toplevel(&client.qh, ());
    surface.commit();
    client.roundtrip(&mut comp);

    let content_w = client.data.last_configure.width;
    let content_h = client.data.last_configure.height;
    assert_eq!((content_w, content_h), (194, 154));

    // Client buffer has a 10px left/right and 12px top/bottom CSD shadow margin painted yellow,
    // while the actual window_geometry [10..10+content_w, 12..12+content_h) is painted cyan.
    let shadow_x = 10;
    let shadow_y = 12;
    let buf_w = content_w + shadow_x * 2;
    let buf_h = content_h + shadow_y * 2;
    let (_pool, buffer) = client.create_shm_buffer_fn(buf_w, buf_h, |x, y| {
        if x >= shadow_x && x < shadow_x + content_w && y >= shadow_y && y < shadow_y + content_h {
            [0, 255, 255, 255] // cyan content
        } else {
            [255, 255, 0, 255] // yellow CSD shadow margin (must be offset & clipped away)
        }
    });
    xdg_surface.set_window_geometry(shadow_x, shadow_y, content_w, content_h);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, buf_w, buf_h);
    surface.commit();
    client.roundtrip(&mut comp);

    let img = render_output_to_rgba(&mut renderer, &mut comp, mid);

    // Every border pixel is green, every interior pixel is cyan, and zero yellow shadow pixels appear.
    for y in 0..160 {
        for x in 0..200 {
            let px = img.pixel(x, y);
            let is_border = !(3..197).contains(&x) || !(3..157).contains(&y);
            if is_border {
                assert_rgb_near(px, [0, 255, 0], 1, &format!("border at ({x}, {y})"));
            } else {
                assert_rgb_near(px, [0, 255, 255], 1, &format!("CSD content at ({x}, {y})"));
            }
        }
    }
}

#[test]
fn oversized_client_buffer_clipped_to_content_rect() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 2;
    config.theme.focused_border = Color::from_rgba(0, 255, 0, 255);
    config.theme.unfocused_border = Color::from_rgba(0, 0, 255, 255);

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (240, 160), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut c2 = TestClient::connect(&mut comp);

    let mut w1 = c1.map_solid_window(&mut comp, [255, 0, 0, 255]);
    let mut w2 = c2.map_solid_window(&mut comp, [255, 255, 255, 255]);

    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    let w2_cfg = c2.data.last_configure.clone();

    // Window 1 ignores its configure (116x156) and attaches a huge 300x300 red buffer!
    c1.reattach_solid(&mut comp, &mut w1, 300, 300, [255, 0, 0, 255]);
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_cfg.width,
        w2_cfg.height,
        [255, 255, 255, 255],
    );

    let img = render_output_to_rgba(&mut renderer, &mut comp, mid);

    // Left window occupies [0..120), border=2 -> content [2..118, 2..158).
    // Right window occupies [120..240), border=2 -> content [122..238, 2..158).
    assert_rgb_near(img.pixel(50, 80), [255, 0, 0], 1, "left window interior");
    // Left window's right border at x=118..119 must remain unfocused blue (not red!).
    assert_rgb_near(
        img.pixel(118, 80),
        [0, 0, 255],
        1,
        "left window right border",
    );
    assert_rgb_near(
        img.pixel(119, 80),
        [0, 0, 255],
        1,
        "left window right border edge",
    );
    // Right window's left border at x=120..121 must remain focused green.
    assert_rgb_near(
        img.pixel(120, 80),
        [0, 255, 0],
        1,
        "right window left border",
    );
    assert_rgb_near(
        img.pixel(121, 80),
        [0, 255, 0],
        1,
        "right window left border inner",
    );
    // Right window interior must remain pure white (zero red bleed).
    assert_rgb_near(
        img.pixel(122, 80),
        [255, 255, 255],
        1,
        "right window interior start",
    );
    assert_rgb_near(
        img.pixel(180, 80),
        [255, 255, 255],
        1,
        "right window interior center",
    );
}

#[test]
fn selected_split_highlight_alpha_blend() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 0;
    config.theme.focused_border = Color::from_rgba(255, 0, 0, 255);

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut c2 = TestClient::connect(&mut comp);

    let mut w1 = c1.map_solid_window(&mut comp, [255, 255, 255, 255]);
    let mut w2 = c2.map_solid_window(&mut comp, [0, 255, 0, 255]);
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    let w1_cfg = c1.data.last_configure.clone();
    let w2_cfg = c2.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        w1_cfg.width,
        w1_cfg.height,
        [255, 255, 255, 255],
    );
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_cfg.width,
        w2_cfg.height,
        [0, 255, 0, 255],
    );

    // Focus parent internal Split node -> covers full workarea.
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::Parent,
        })
        .expect("focus parent failed");
    let layout_split = compute_layout(&comp.state().core, mid).unwrap();
    assert!(layout_split.selected_split_rect.is_some());

    let img_split = render_output_to_rgba(&mut renderer, &mut comp, mid);
    // Selected split overlay is red (#FF0000) with alpha 0x66 (102/255 = 0.4) over white:
    // R = 255, G = 255 * 0.6 = 153, B = 255 * 0.6 = 153.
    assert_rgb_near(
        img_split.pixel(50, 50),
        [255, 153, 153],
        3,
        "selected split highlight over white window",
    );
    // Over green window: R = 255 * 0.4 = 102, G = 255 * 0.6 = 153, B = 0.
    assert_rgb_near(
        img_split.pixel(150, 50),
        [102, 153, 0],
        3,
        "selected split highlight over green window",
    );
}

#[test]
fn drop_preview_overlay_alpha_blend_and_clear_on_release() {
    const KEY_LEFTMETA: u32 = 125 + 8;

    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 0;
    config.theme.drop_preview_color = Color::from_rgba(0, 0, 255, 0x80); // ~50% translucent blue

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut c2 = TestClient::connect(&mut comp);

    let mut w1 = c1.map_solid_window(&mut comp, [255, 255, 255, 255]); // Left [0..100, 0..100)
    let mut w2 = c2.map_solid_window(&mut comp, [0, 255, 0, 255]); // Right [100..200, 0..100)
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    let w1_cfg = c1.data.last_configure.clone();
    let w2_cfg = c2.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        w1_cfg.width,
        w1_cfg.height,
        [255, 255, 255, 255],
    );
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_cfg.width,
        w2_cfg.height,
        [0, 255, 0, 255],
    );

    let ts = InputTime::from_millis;

    // Start `Mod4 + Left-drag` on left white window and hover the bottom edge band of right green
    // window -> DropPreview covers bottom half [100..200, 50..100).
    pointer::handle_pointer_motion_at(comp.state_mut(), Point::from((50.0, 50.0)), ts(100));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(105),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        ts(110),
    );
    pointer::handle_pointer_motion_at(comp.state_mut(), Point::from((150.0, 90.0)), ts(120));

    let preview = comp.state().pointer.drop_preview_rect_for_monitor(mid);
    assert_eq!(
        preview,
        Some(Rect::new(100, 50, 100, 50)),
        "expected bottom-half drop preview rect over right window"
    );

    let img_drag = render_output_to_rgba(&mut renderer, &mut comp, mid);
    // Top half of right window: unblended pure green.
    assert_rgb_near(
        img_drag.pixel(150, 25),
        [0, 255, 0],
        1,
        "above drop-preview overlay",
    );
    // Bottom half of right window: ~50% blue over green -> [0, ~127, ~128].
    assert_rgb_near(
        img_drag.pixel(150, 75),
        [0, 127, 128],
        3,
        "inside drop-preview overlay",
    );
    // Left window outside drop-preview: pure white.
    assert_rgb_near(
        img_drag.pixel(50, 50),
        [255, 255, 255],
        1,
        "left window outside drop-preview",
    );

    // Release button & Mod4 -> commits vertical split and clears the drop-preview overlay.
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        ts(130),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(135),
    );
    assert_eq!(
        comp.state().pointer.drop_preview_rect_for_monitor(mid),
        None
    );

    // Reattach buffers at the new vertical split sizes and verify the blue overlay is gone.
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    let w1_after = c1.data.last_configure.clone();
    let w2_after = c2.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        w1_after.width,
        w1_after.height,
        [255, 255, 255, 255],
    );
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_after.width,
        w2_after.height,
        [0, 255, 0, 255],
    );

    let img_after = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_after.pixel(100, 25),
        [0, 255, 0],
        1,
        "top window pure green after drop release",
    );
    assert_rgb_near(
        img_after.pixel(100, 75),
        [255, 255, 255],
        1,
        "bottom window pure white with drop-preview cleared after release",
    );
}

#[test]
fn slice_selection_highlight_alpha_blend() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 0;
    config.theme.focused_border = Color::from_rgba(255, 0, 0, 255);

    let mut comp = HeadlessCompositor::new(config);
    // Wide 300x100 output so 3 mapped windows auto-tile horizontally into H([A, B, C]) at 100px each.
    let mid = comp.add_output("DP-1", (300, 100), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut c2 = TestClient::connect(&mut comp);
    let mut c3 = TestClient::connect(&mut comp);

    let mut w1 = c1.map_solid_window(&mut comp, [255, 255, 255, 255]); // white [0..100)
    let mut w2 = c2.map_solid_window(&mut comp, [0, 255, 0, 255]); // green [100..200)
    let mut w3 = c3.map_solid_window(&mut comp, [255, 255, 0, 255]); // yellow [200..300)
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    c3.roundtrip(&mut comp);
    let w1_cfg = c1.data.last_configure.clone();
    let w2_cfg = c2.data.last_configure.clone();
    let w3_cfg = c3.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        w1_cfg.width,
        w1_cfg.height,
        [255, 255, 255, 255],
    );
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_cfg.width,
        w2_cfg.height,
        [0, 255, 0, 255],
    );
    c3.reattach_solid(
        &mut comp,
        &mut w3,
        w3_cfg.width,
        w3_cfg.height,
        [255, 255, 0, 255],
    );

    // Focus A (west twice from C) and select-extend east to form TiledSlice [A, B] ([0..200, 0..100)).
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::SelectExtend {
            direction: Direction::East,
        })
        .unwrap();

    let img_slice = render_output_to_rgba(&mut renderer, &mut comp, mid);
    // Slice highlight (red alpha 0x66 = 0.4) covers A (white) and B (green), NOT C (yellow)!
    assert_rgb_near(
        img_slice.pixel(50, 50),
        [255, 153, 153],
        3,
        "slice highlight over A",
    );
    assert_rgb_near(
        img_slice.pixel(150, 50),
        [102, 153, 0],
        3,
        "slice highlight over B",
    );
    assert_rgb_near(
        img_slice.pixel(250, 50),
        [255, 255, 0],
        1,
        "C outside slice remains pure yellow",
    );
}

#[test]
fn xdg_popup_renders_unclipped_above_sibling_tiled_window() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut c2 = TestClient::connect(&mut comp);

    // Window 1 occupies left [0..100), Window 2 occupies right [100..200).
    let mut w1 = c1.map_solid_window(&mut comp, [255, 0, 0, 255]);
    let mut w2 = c2.map_solid_window(&mut comp, [0, 0, 255, 255]);
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    let w1_cfg = c1.data.last_configure.clone();
    let w2_cfg = c2.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        w1_cfg.width,
        w1_cfg.height,
        [255, 0, 0, 255],
    );
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_cfg.width,
        w2_cfg.height,
        [0, 0, 255, 255],
    );

    // Window 1 opens a 60x40 yellow popup anchored near its right edge (x=80..140, y=20..60),
    // extending 40px past Window 1's slot across sibling Window 2!
    let wl_compositor = c1.data.compositor.as_ref().unwrap().clone();
    let wm_base = c1.data.wm_base.as_ref().unwrap().clone();
    let pos = wm_base.create_positioner(&c1.qh, ());
    pos.set_size(60, 40);
    pos.set_anchor_rect(80, 20, 1, 1);
    pos.set_anchor(Anchor::TopLeft);
    pos.set_gravity(Gravity::BottomRight);

    let popup_surface = wl_compositor.create_surface(&c1.qh, ());
    let popup_xdg = wm_base.get_xdg_surface(&popup_surface, &c1.qh, ());
    let _popup = popup_xdg.get_popup(Some(&w1.xdg_surface), &pos, &c1.qh, ());
    popup_surface.commit();
    c1.roundtrip(&mut comp);

    let (_pool, buf) = c1.create_shm_buffer_fn(60, 40, |_, _| [255, 255, 0, 255]);
    popup_surface.attach(Some(&buf), 0, 0);
    popup_surface.damage_buffer(0, 0, 60, 40);
    popup_surface.commit();
    c1.roundtrip(&mut comp);

    let img = render_output_to_rgba(&mut renderer, &mut comp, mid);
    // Inside Window 1's slot: popup yellow at (90, 40).
    assert_rgb_near(
        img.pixel(90, 40),
        [255, 255, 0],
        1,
        "popup over parent window",
    );
    // Extending over sibling Window 2's slot: popup yellow at (120, 40) (unclipped!).
    assert_rgb_near(
        img.pixel(120, 40),
        [255, 255, 0],
        1,
        "popup unclipped over sibling",
    );
    // Outside popup on Window 2: sibling blue at (170, 40).
    assert_rgb_near(img.pixel(170, 40), [0, 0, 255], 1, "sibling outside popup");
}

#[test]
fn frame_callback_commit_schedules_redraw_and_delivers_done() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let win = client.map_solid_window(&mut comp, [255, 0, 0, 255]);

    // Clear initial redraw flag from mapping.
    comp.state_mut().redraw_requested.clear();
    assert!(!comp.state().redraw_requested.contains(&mid));

    // Client requests a `wl_surface.frame()` callback and commits without attaching a new buffer.
    let _cb = win.surface.frame(&client.qh, ());
    win.surface.commit();
    client.roundtrip(&mut comp);

    assert!(
        comp.state().redraw_requested.contains(&mid),
        "frame-callback-only commit must schedule output redraw"
    );

    // Delivering frame callbacks after a redraw wakes the client.
    let layout = compute_layout(&comp.state().core, mid);
    render::send_output_frame_callbacks(
        comp.state(),
        mid,
        layout.as_ref(),
        Duration::from_millis(16),
    );
    comp.flush();
    client.roundtrip(&mut comp);
    assert_eq!(client.data.frame_done_count, 1);
}

fn render_output_with_cursor_to_rgba(
    renderer: &mut GlesRenderer,
    compositor: &mut HeadlessCompositor,
    monitor_id: leaf_core::MonitorId,
    cursor_cache: &mut CursorThemeCache,
) -> RgbaImage {
    let state = compositor.state_mut();
    let output = state
        .outputs
        .get(&monitor_id)
        .expect("monitor output missing");
    let phys_size = output.current_mode().expect("output mode missing").size;
    let scale = output.current_scale().fractional_scale();

    let buf_size: Size<i32, Buffer> = (phys_size.w, phys_size.h).into();
    let mut renderbuffer: GlesRenderbuffer =
        Offscreen::<GlesRenderbuffer>::create_buffer(renderer, Fourcc::Abgr8888, buf_size)
            .expect("failed to create offscreen GlesRenderbuffer");

    let layout = (!state.is_session_locked())
        .then(|| compute_layout(&state.core, monitor_id))
        .flatten();
    let elements = render::assemble_output_elements_with_cursor(
        renderer,
        state,
        monitor_id,
        layout.as_ref(),
        cursor_cache,
    );
    let clear_color = render::background_clear_color(&state.config.general);
    let mut damage_tracker =
        OutputDamageTracker::new(phys_size, Scale::from(scale), Transform::Normal);

    let mut fb = renderer
        .bind(&mut renderbuffer)
        .expect("failed to bind offscreen renderbuffer");
    damage_tracker
        .render_output(renderer, &mut fb, 0, &elements, clear_color)
        .expect("OutputDamageTracker::render_output failed");

    let mapping = renderer
        .copy_framebuffer(&fb, Rectangle::from_size(buf_size), Fourcc::Abgr8888)
        .expect("copy_framebuffer failed");
    let rgba = renderer
        .map_texture(&mapping)
        .expect("map_texture failed")
        .to_vec();

    RgbaImage {
        width: phys_size.w as u32,
        height: phys_size.h as u32,
        rgba,
    }
}

#[test]
fn software_cursor_named_surface_and_hidden_at_1x() {
    let mut renderer = create_offscreen_renderer();
    let mut cfg = Config::default();
    cfg.general.background = Color::from_rgba(0, 0, 255, 255);
    cfg.general.smart_borders = true;
    cfg.general.smart_gaps = true;

    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    // 1. Named cursor over empty blue background at (40, 30) (fallback bitmap hotspot (0, 0)).
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((40.0, 30.0)),
        InputTime::from_millis(1),
    );
    comp.state_mut().cursor_status = CursorImageStatus::Named(CursorIcon::Default);

    let img_named =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, mid, &mut cursor_cache);
    // Tip pixel (0, 0) in fallback arrow is opaque black outline; (2, 4) is white fill.
    assert_rgb_near(
        img_named.pixel(40, 30),
        [0, 0, 0],
        1,
        "1.0x Named cursor tip outline",
    );
    assert_rgb_near(
        img_named.pixel(42, 34),
        [255, 255, 255],
        1,
        "1.0x Named cursor interior white",
    );
    assert_rgb_near(
        img_named.pixel(39, 30),
        [0, 0, 255],
        1,
        "1.0x background outside Named cursor",
    );

    // 2. Client Surface cursor (10x10 magenta) with hotspot (4, 6) over a green window.
    let mut client = TestClient::connect(&mut comp);
    let _win = client.map_solid_window(&mut comp, [0, 200, 0, 255]);
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((40.0, 30.0)),
        InputTime::from_millis(2),
    );
    comp.flush();
    client.roundtrip(&mut comp);
    let enter_serial = client
        .data
        .pointer_enter_serial
        .expect("client must receive wl_pointer.enter");

    let wl_compositor = client.data.compositor.as_ref().unwrap().clone();
    let cursor_surface = wl_compositor.create_surface(&client.qh, ());
    let (_pool, cursor_buf) = client.create_shm_buffer_fn(10, 10, |_, _| [255, 0, 255, 255]);
    cursor_surface.attach(Some(&cursor_buf), 0, 0);
    cursor_surface.damage_buffer(0, 0, 10, 10);
    cursor_surface.commit();

    client
        .data
        .pointer
        .as_ref()
        .expect("wl_pointer not bound")
        .set_cursor(enter_serial, Some(&cursor_surface), 4, 6);
    client.roundtrip(&mut comp);

    let img_surface =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, mid, &mut cursor_cache);
    // With hotspot (4, 6) at pointer (40, 30), cursor rect spans x=36..46, y=24..34.
    assert_rgb_near(
        img_surface.pixel(36, 24),
        [255, 0, 255],
        1,
        "1.0x Surface cursor top-left shifted by hotspot",
    );
    assert_rgb_near(
        img_surface.pixel(40, 30),
        [255, 0, 255],
        1,
        "1.0x Surface cursor covers pointer hotspot",
    );
    assert_rgb_near(
        img_surface.pixel(45, 33),
        [255, 0, 255],
        1,
        "1.0x Surface cursor bottom-right",
    );
    assert_rgb_near(
        img_surface.pixel(35, 24),
        [0, 200, 0],
        1,
        "1.0x green window just left of Surface cursor",
    );
    assert_rgb_near(
        img_surface.pixel(46, 30),
        [0, 200, 0],
        1,
        "1.0x green window just right of Surface cursor",
    );

    // 3. Hidden cursor via `wl_pointer.set_cursor(serial, None, 0, 0)`.
    client
        .data
        .pointer
        .as_ref()
        .unwrap()
        .set_cursor(enter_serial, None, 0, 0);
    client.roundtrip(&mut comp);
    assert!(matches!(
        comp.state().cursor_status,
        CursorImageStatus::Hidden
    ));

    let img_hidden =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, mid, &mut cursor_cache);
    assert_rgb_near(
        img_hidden.pixel(40, 30),
        [0, 200, 0],
        1,
        "1.0x Hidden cursor renders zero cursor pixels",
    );
}

#[test]
fn software_cursor_fractional_scale_1_5x_and_multi_monitor_no_ghost() {
    let mut renderer = create_offscreen_renderer();
    let mut cfg = Config::default();
    cfg.general.background = Color::from_rgba(0, 0, 200, 255);
    cfg.general.smart_borders = true;
    cfg.general.smart_gaps = true;

    let mut comp = HeadlessCompositor::new(cfg);
    // Output 1: 300x150 physical @ 1.5x -> 200x100 logical at (0, 0).
    let edp1 = comp.add_output("eDP-1", (300, 150), 1.5, (0, 0));
    // Output 2: 200x100 physical @ 1.0x -> 200x100 logical at (200, 0).
    let dp1 = comp.add_output("DP-1", (200, 100), 1.0, (200, 0));
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    // 1. Named cursor at logical (40, 30) on 1.5x output -> physical (60, 45).
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((40.0, 30.0)),
        InputTime::from_millis(1),
    );
    comp.state_mut().cursor_status = CursorImageStatus::Named(CursorIcon::Default);

    let img_named =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, edp1, &mut cursor_cache);
    assert_rgb_near(
        img_named.pixel(60, 45),
        [0, 0, 0],
        2,
        "1.5x Named cursor tip outline at physical (60, 45)",
    );
    assert_rgb_near(
        img_named.pixel(63, 52),
        [255, 255, 255],
        2,
        "1.5x Named cursor interior white",
    );
    assert_rgb_near(
        img_named.pixel(58, 45),
        [0, 0, 200],
        1,
        "1.5x background left of Named cursor",
    );

    // 2. Client Surface cursor (10x10 magenta, hotspot (4, 6)) at 1.5x fractional scale.
    let mut client = TestClient::connect(&mut comp);
    let _win = client.map_solid_window(&mut comp, [0, 180, 0, 255]);
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((40.0, 30.0)),
        InputTime::from_millis(2),
    );
    comp.flush();
    client.roundtrip(&mut comp);
    let enter_serial = client
        .data
        .pointer_enter_serial
        .expect("client must receive wl_pointer.enter");

    let wl_compositor = client.data.compositor.as_ref().unwrap().clone();
    let cursor_surface = wl_compositor.create_surface(&client.qh, ());
    let (_pool, cursor_buf) = client.create_shm_buffer_fn(10, 10, |_, _| [255, 0, 255, 255]);
    cursor_surface.attach(Some(&cursor_buf), 0, 0);
    cursor_surface.damage_buffer(0, 0, 10, 10);
    cursor_surface.commit();

    client
        .data
        .pointer
        .as_ref()
        .unwrap()
        .set_cursor(enter_serial, Some(&cursor_surface), 4, 6);
    client.roundtrip(&mut comp);

    let img_surface =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, edp1, &mut cursor_cache);
    // Logical top-left (36, 24) @ 1.5x -> physical (54, 36), physical size 15x15 -> 54..69, 36..51.
    assert_rgb_near(
        img_surface.pixel(55, 37),
        [255, 0, 255],
        1,
        "1.5x Surface cursor top-left shifted by hotspot",
    );
    assert_rgb_near(
        img_surface.pixel(60, 45),
        [255, 0, 255],
        1,
        "1.5x Surface cursor covers pointer hotspot",
    );
    assert_rgb_near(
        img_surface.pixel(67, 49),
        [255, 0, 255],
        1,
        "1.5x Surface cursor bottom-right",
    );
    assert_rgb_near(
        img_surface.pixel(52, 37),
        [0, 180, 0],
        1,
        "1.5x green window left of Surface cursor",
    );
    assert_rgb_near(
        img_surface.pixel(70, 45),
        [0, 180, 0],
        1,
        "1.5x green window right of Surface cursor",
    );

    // 3. Move pointer onto Output 2 (DP-1 at x=200..400): Output 1 must show ZERO ghost cursor,
    // and Output 2 must render the cursor at local (40, 30).
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((240.0, 30.0)),
        InputTime::from_millis(3),
    );
    comp.state_mut().cursor_status = CursorImageStatus::Named(CursorIcon::Default);

    let img_edp1_after =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, edp1, &mut cursor_cache);
    assert_rgb_near(
        img_edp1_after.pixel(60, 45),
        [0, 180, 0],
        1,
        "no ghost cursor on eDP-1 after moving pointer to DP-1",
    );

    let img_dp1_after =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, dp1, &mut cursor_cache);
    assert_rgb_near(
        img_dp1_after.pixel(40, 30),
        [0, 0, 0],
        1,
        "Named cursor rendered at DP-1 local (40, 30)",
    );
}

#[test]
fn offscreen_layer_shell_z_order_and_fullscreen_occlusion() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 20;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (400, 300), 1.0, (0, 0));

    let mut app_client = TestClient::connect(&mut comp);
    let mut layer_client = TestClient::connect(&mut comp);

    // Distinct solid RGB colors for each z-layer:
    // Background: dark blue [20, 40, 120] (400x300, covers whole output)
    // Bottom:     purple    [140, 30, 180] (380x280, centered: x=10..390, y=10..290)
    // Tiled:      red       [220, 30, 30]  (outer_gap=20 -> x=20..380, y=20..280)
    // Top:        green     [30, 200, 50]  (anchored TOP|LEFT, 200x100 -> x=0..200, y=0..100)
    // Overlay:    yellow    [240, 220, 20] (anchored TOP|LEFT, 100x50  -> x=0..100, y=0..50)
    let mut app_win = app_client.map_solid_window(&mut comp, [220, 30, 30, 255]);

    let map_layer = |client: &mut TestClient,
                     comp: &mut HeadlessCompositor,
                     layer: ClientLayer,
                     anchor: LayerAnchor,
                     w: u32,
                     h: u32,
                     rgba: [u8; 4]| {
        let wl_comp = client.data.compositor.as_ref().unwrap().clone();
        let ls = client.data.layer_shell.as_ref().unwrap().clone();
        let surf = wl_comp.create_surface(&client.qh, ());
        let layer_surf =
            ls.get_layer_surface(&surf, None, layer, "test".to_string(), &client.qh, ());
        layer_surf.set_anchor(anchor);
        layer_surf.set_size(w, h);
        surf.commit();
        client.roundtrip(comp);

        let (pool, buf) = client.create_shm_buffer_fn(w as i32, h as i32, |_, _| rgba);
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, w as i32, h as i32);
        surf.commit();
        client.roundtrip(comp);

        (surf, layer_surf, pool, buf)
    };

    let _bg = map_layer(
        &mut layer_client,
        &mut comp,
        ClientLayer::Background,
        LayerAnchor::Top | LayerAnchor::Bottom | LayerAnchor::Left | LayerAnchor::Right,
        400,
        300,
        [20, 40, 120, 255],
    );
    let _bottom = map_layer(
        &mut layer_client,
        &mut comp,
        ClientLayer::Bottom,
        LayerAnchor::empty(),
        380,
        280,
        [140, 30, 180, 255],
    );
    let _top = map_layer(
        &mut layer_client,
        &mut comp,
        ClientLayer::Top,
        LayerAnchor::Top | LayerAnchor::Left,
        200,
        100,
        [30, 200, 50, 255],
    );
    let _overlay = map_layer(
        &mut layer_client,
        &mut comp,
        ClientLayer::Overlay,
        LayerAnchor::Top | LayerAnchor::Left,
        100,
        50,
        [240, 220, 20, 255],
    );

    let mut renderer = create_offscreen_renderer();

    // 1. Normal composition: Background < Bottom < Tiled < Top < Overlay.
    let img_normal = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img_normal.pixel(395, 295),
        [20, 40, 120],
        1,
        "Background visible outside Bottom (395, 295)",
    );
    assert_rgb_near(
        img_normal.pixel(385, 150),
        [140, 30, 180],
        1,
        "Bottom renders above Background in outer gap (385, 150)",
    );
    assert_rgb_near(
        img_normal.pixel(250, 150),
        [220, 30, 30],
        1,
        "Tiled window renders above Bottom (250, 150)",
    );
    assert_rgb_near(
        img_normal.pixel(150, 50),
        [30, 200, 50],
        1,
        "Top layer (waybar) renders above Tiled window (150, 50)",
    );
    assert_rgb_near(
        img_normal.pixel(25, 25),
        [240, 220, 20],
        1,
        "Overlay layer (tofi) renders above Top layer (25, 25)",
    );

    // 2. Toggle Fullscreen on the tiled window -> Fullscreen covers Top (`waybar`),
    // while Overlay (`tofi`) still renders above Fullscreen.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    app_client.roundtrip(&mut comp);
    app_client.reattach_solid(&mut comp, &mut app_win, 400, 300, [220, 30, 30, 255]);

    let img_fs = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img_fs.pixel(150, 50),
        [220, 30, 30],
        1,
        "Fullscreen window must cover Top layer (waybar) at (150, 50)",
    );
    assert_rgb_near(
        img_fs.pixel(25, 25),
        [240, 220, 20],
        1,
        "Overlay layer (tofi) must still render above Fullscreen window at (25, 25)",
    );
}

#[test]
fn offscreen_session_lock_opacity_translucent_and_crash_safety() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;
    // Deliberately use a non-black desktop background to verify locked outputs never leak it.
    cfg.general.background = Color::from_rgba(0x40, 0x60, 0x80, 0xff);

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (400, 300), 1.0, (0, 0));

    // Map a bright red tiled window and a bright yellow `Overlay` layer surface.
    let mut app_client = TestClient::connect(&mut comp);
    let _app_win = app_client.map_solid_window(&mut comp, [220, 30, 30, 255]);

    let mut layer_client = TestClient::connect(&mut comp);
    let ov_wl = layer_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&layer_client.qh, ());
    let ov_layer = layer_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &ov_wl,
            None,
            ClientLayer::Overlay,
            "tofi".to_string(),
            &layer_client.qh,
            (),
        );
    ov_layer.set_anchor(LayerAnchor::Top | LayerAnchor::Left);
    ov_layer.set_size(120, 80);
    ov_wl.commit();
    layer_client.roundtrip(&mut comp);
    let (_ov_pool, ov_buf) = layer_client.create_shm_buffer_fn(120, 80, |_, _| [240, 220, 20, 255]);
    ov_wl.attach(Some(&ov_buf), 0, 0);
    ov_wl.damage_buffer(0, 0, 120, 80);
    ov_wl.commit();
    layer_client.roundtrip(&mut comp);

    let mut renderer = create_offscreen_renderer();

    // Sanity check unlocked desktop shows red tiled window + yellow overlay.
    let img_unlocked = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img_unlocked.pixel(250, 150),
        [220, 30, 30],
        1,
        "unlocked desktop shows red tiled window",
    );
    assert_rgb_near(
        img_unlocked.pixel(40, 40),
        [240, 220, 20],
        1,
        "unlocked desktop shows yellow overlay layer",
    );

    // 1. Lock session (before attaching any lock surface) -> 100% opaque black.
    let mut lock_client = TestClient::connect(&mut comp);
    let lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&lock_client.qh, ());
    lock_client.roundtrip(&mut comp);
    assert!(lock_client.data.lock_locked);

    let img_locked_empty = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    for (x, y) in [(40, 40), (250, 150), (0, 0), (399, 299)] {
        assert_eq!(
            img_locked_empty.pixel(x, y),
            [0, 0, 0, 255],
            "locked output without lock_surface must be 100% opaque black at ({x}, {y})"
        );
    }

    // 2. Attach a TRANSLUCENT green lock surface (straight RGBA [0, 200, 0, 128]).
    // Desktop red window and yellow overlay must NOT bleed through underneath!
    let lock_wl = lock_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&lock_client.qh, ());
    let wl_out = lock_client.data.outputs[0].clone();
    let _lock_surface = lock.get_lock_surface(&lock_wl, &wl_out, &lock_client.qh, ());
    lock_client.roundtrip(&mut comp);
    let (_lock_pool, lock_buf) =
        lock_client.create_shm_buffer_fn(400, 300, |_, _| [0, 200, 0, 128]);
    lock_wl.attach(Some(&lock_buf), 0, 0);
    lock_wl.damage_buffer(0, 0, 400, 300);
    lock_wl.commit();
    lock_client.roundtrip(&mut comp);

    let img_translucent = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    for (x, y) in [(40, 40), (250, 150)] {
        let px = img_translucent.pixel(x, y);
        assert_eq!(
            px[0], 0,
            "red channel must be 0 under translucent lock surface at ({x}, {y}); got {px:?}"
        );
        assert!(
            px[1] >= 90 && px[1] <= 110,
            "green channel should reflect translucent lock surface over black at ({x}, {y}); got {px:?}"
        );
        assert_eq!(
            px[2], 0,
            "blue channel must be 0 under translucent lock surface at ({x}, {y}); got {px:?}"
        );
    }

    // 3. Hotplug a new output while locked -> must render 100% opaque black.
    let hdmi = comp.add_output("HDMI-A-1", (200, 200), 1.0, (400, 0));
    let img_hotplug = render_output_to_rgba(&mut renderer, &mut comp, hdmi);
    for y in 0..200 {
        for x in 0..200 {
            assert_eq!(
                img_hotplug.pixel(x, y),
                [0, 0, 0, 255],
                "hotplugged output while locked must be 100% opaque black at ({x}, {y})"
            );
        }
    }

    // 4. Abruptly crash/drop the lock client WITHOUT calling `unlock_and_destroy`.
    // Every single pixel of DP-1's 400x300 framebuffer MUST be 100% opaque black!
    drop(lock);
    drop(lock_client);
    comp.dispatch();
    comp.dispatch();
    assert!(matches!(
        comp.state().session_lock,
        SessionLockState::LockedClientDied
    ));

    let img_crashed = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    for y in 0..300 {
        for x in 0..400 {
            assert_eq!(
                img_crashed.pixel(x, y),
                [0, 0, 0, 255],
                "LockedClientDied must render 100% opaque black at ({x}, {y}) with zero desktop leak"
            );
        }
    }
}

#[test]
fn offscreen_session_lock_unlock_restores_desktop() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (200, 200), 1.0, (0, 0));

    let mut app_client = TestClient::connect(&mut comp);
    let _app_win = app_client.map_solid_window(&mut comp, [220, 30, 30, 255]);

    let mut lock_client = TestClient::connect(&mut comp);
    let lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&lock_client.qh, ());
    lock_client.roundtrip(&mut comp);

    let lock_wl = lock_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&lock_client.qh, ());
    let wl_out = lock_client.data.outputs[0].clone();
    let _lock_surface = lock.get_lock_surface(&lock_wl, &wl_out, &lock_client.qh, ());
    lock_client.roundtrip(&mut comp);
    let (_lock_pool, lock_buf) =
        lock_client.create_shm_buffer_fn(200, 200, |_, _| [20, 60, 220, 255]);
    lock_wl.attach(Some(&lock_buf), 0, 0);
    lock_wl.damage_buffer(0, 0, 200, 200);
    lock_wl.commit();
    lock_client.roundtrip(&mut comp);

    let mut renderer = create_offscreen_renderer();
    let img_locked = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img_locked.pixel(100, 100),
        [20, 60, 220],
        1,
        "locked output renders opaque blue lock surface",
    );

    // Clean unlock restores desktop rendering.
    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
    assert!(!comp.state().is_session_locked());

    let img_restored = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img_restored.pixel(100, 100),
        [220, 30, 30],
        1,
        "unlock_and_destroy restores red tiled window",
    );
}

fn create_readable_shm_buffer(
    client: &TestClient,
    width: u32,
    height: u32,
    format: wl_shm::Format,
) -> (File, WlShmPool, WlBuffer) {
    let stride = (width * 4) as i32;
    let size = (stride as usize) * (height as usize);
    let path = unique_temp_path("screencopy", "shm");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("failed to create screencopy shm file");
    let _ = fs::remove_file(&path);
    file.set_len(size as u64)
        .expect("failed to size screencopy shm file");

    let shm = client.data.shm.as_ref().expect("wl_shm not bound");
    let pool = shm.create_pool(file.as_fd(), size as i32, &client.qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        stride,
        format,
        &client.qh,
        (),
    );
    (file, pool, buffer)
}

#[test]
fn offscreen_screencopy_full_output_subregion_and_lock_security() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    // Map two tiled windows: red on left half (0..100), green on right half (100..200).
    let mut app_left = TestClient::connect(&mut comp);
    let _left = app_left.map_solid_window(&mut comp, [220, 20, 20, 255]);
    let mut app_right = TestClient::connect(&mut comp);
    let _right = app_right.map_solid_window(&mut comp, [20, 220, 20, 255]);

    let mut renderer = create_offscreen_renderer();
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    let mut capture_client = TestClient::connect(&mut comp);
    let sc_mgr = capture_client
        .data
        .screencopy_manager
        .clone()
        .expect("zwlr_screencopy_manager_v1 must be bound");
    let wl_out = capture_client.data.outputs[0].clone();

    // 1. Full-output capture without cursor overlay.
    capture_client.data.screencopy = ScreencopyFrameEvents::default();
    let frame1 = sc_mgr.capture_output(0, &wl_out, &capture_client.qh, ());
    capture_client.roundtrip(&mut comp);

    assert_eq!(
        capture_client.data.screencopy.buffer,
        Some((wl_shm::Format::Argb8888, 200, 100, 800))
    );
    assert!(capture_client.data.screencopy.buffer_done);

    let (mut file1, _pool1, buf1) =
        create_readable_shm_buffer(&capture_client, 200, 100, wl_shm::Format::Argb8888);
    frame1.copy(&buf1);
    capture_client.roundtrip(&mut comp);

    screencopy::process_pending_screencopies(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        dp1,
        Duration::from_millis(100),
        false,
    );
    capture_client.roundtrip(&mut comp);
    assert!(capture_client.data.screencopy.ready);
    assert!(!capture_client.data.screencopy.failed);

    let img1 = read_shm_bgra_as_rgba(&mut file1, 200, 100);
    assert_rgb_near(
        img1.pixel(50, 50),
        [220, 20, 20],
        2,
        "full screencopy left half must be red",
    );
    assert_rgb_near(
        img1.pixel(150, 50),
        [20, 220, 20],
        2,
        "full screencopy right half must be green",
    );
    frame1.destroy();

    // 2. Sub-region capture with `copy_with_damage` covering only the green right half.
    comp.state_mut().redraw_requested.clear();
    capture_client.data.screencopy = ScreencopyFrameEvents::default();
    let frame2 = sc_mgr.capture_output_region(0, &wl_out, 110, 20, 80, 60, &capture_client.qh, ());
    capture_client.roundtrip(&mut comp);
    assert_eq!(
        capture_client.data.screencopy.buffer,
        Some((wl_shm::Format::Argb8888, 80, 60, 320))
    );

    let (mut file2, _pool2, buf2) =
        create_readable_shm_buffer(&capture_client, 80, 60, wl_shm::Format::Argb8888);
    frame2.copy_with_damage(&buf2);
    capture_client.roundtrip(&mut comp);

    // `copy_with_damage` MUST NOT immediately schedule a redraw or fulfill on an undamaged frame.
    assert!(
        !comp.state().redraw_requested.contains(&dp1),
        "copy_with_damage must not force a redraw on an idle output"
    );
    screencopy::process_pending_screencopies(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        dp1,
        Duration::from_millis(115),
        false,
    );
    capture_client.roundtrip(&mut comp);
    assert!(
        !capture_client.data.screencopy.ready,
        "copy_with_damage must remain pending until output damage occurs"
    );

    // Once output damage occurs (`damaged = true`), the queued frame fulfills.
    screencopy::process_pending_screencopies(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        dp1,
        Duration::from_millis(120),
        true,
    );
    capture_client.roundtrip(&mut comp);
    assert!(capture_client.data.screencopy.ready);
    assert_eq!(capture_client.data.screencopy.damage, vec![(0, 0, 80, 60)]);

    let img2 = read_shm_bgra_as_rgba(&mut file2, 80, 60);
    assert_rgb_near(
        img2.pixel(40, 30),
        [20, 220, 20],
        2,
        "sub-region screencopy must capture green right window",
    );
    frame2.destroy();

    // 3. `overlay_cursor = 1` composites the software cursor onto the captured frame.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((50.0, 50.0)),
        InputTime::from_millis(130),
    );
    comp.state_mut().cursor_status = CursorImageStatus::Named(CursorIcon::Default);

    capture_client.data.screencopy = ScreencopyFrameEvents::default();
    let frame3 = sc_mgr.capture_output(1, &wl_out, &capture_client.qh, ());
    capture_client.roundtrip(&mut comp);
    let (mut file3, _pool3, buf3) =
        create_readable_shm_buffer(&capture_client, 200, 100, wl_shm::Format::Argb8888);
    frame3.copy(&buf3);
    capture_client.roundtrip(&mut comp);

    screencopy::process_pending_screencopies(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        dp1,
        Duration::from_millis(140),
        false,
    );
    capture_client.roundtrip(&mut comp);
    assert!(capture_client.data.screencopy.ready);

    let img3 = read_shm_bgra_as_rgba(&mut file3, 200, 100);
    assert_rgb_near(
        img3.pixel(50, 50),
        [0, 0, 0],
        2,
        "overlay_cursor=1 must composite cursor tip onto red window",
    );
    frame3.destroy();

    // 4. Security & privacy invariant: while session-locked (both with a live lock surface AND
    //    after abrupt lock-client crash -> `LockedClientDied`), screencopy MUST capture 100%
    //    opaque black — zero desktop pixels, zero lock-surface pixels, and zero cursor pixels!
    let mut lock_client = TestClient::connect(&mut comp);
    let lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&lock_client.qh, ());
    lock_client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());

    // Attach a bright cyan lock surface to the output and verify screencopy still captures
    // 100% opaque black (even when overlay_cursor=1).
    let lock_wl_surface = lock_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&lock_client.qh, ());
    let lock_wl_out = lock_client.data.outputs[0].clone();
    let lock_surface = lock.get_lock_surface(&lock_wl_surface, &lock_wl_out, &lock_client.qh, ());
    lock_client.roundtrip(&mut comp);
    let (_lock_pool, lock_buf) =
        lock_client.create_shm_buffer_fn(200, 100, |_, _| [0, 200, 255, 255]);
    lock_wl_surface.attach(Some(&lock_buf), 0, 0);
    lock_wl_surface.damage_buffer(0, 0, 200, 100);
    lock_wl_surface.commit();
    lock_client.roundtrip(&mut comp);

    capture_client.data.screencopy = ScreencopyFrameEvents::default();
    let frame_locked = sc_mgr.capture_output(1, &wl_out, &capture_client.qh, ());
    capture_client.roundtrip(&mut comp);
    let (mut file_locked, _pool_locked, buf_locked) =
        create_readable_shm_buffer(&capture_client, 200, 100, wl_shm::Format::Argb8888);
    frame_locked.copy(&buf_locked);
    capture_client.roundtrip(&mut comp);

    screencopy::process_pending_screencopies(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        dp1,
        Duration::from_millis(150),
        false,
    );
    capture_client.roundtrip(&mut comp);
    assert!(capture_client.data.screencopy.ready);

    let img_locked = read_shm_bgra_as_rgba(&mut file_locked, 200, 100);
    for (x, y) in [(10, 10), (50, 50), (150, 50), (190, 90)] {
        assert_eq!(
            img_locked.pixel(x, y),
            [0, 0, 0, 255],
            "screencopy during active session lock must hide lock surface & cursor at ({x}, {y})"
        );
    }
    frame_locked.destroy();

    // Crash the lock client abruptly without calling `unlock_and_destroy`.
    drop(lock_surface);
    drop(lock);
    drop(lock_client);
    comp.dispatch();
    comp.dispatch();
    assert!(matches!(
        comp.state().session_lock,
        SessionLockState::LockedClientDied
    ));

    capture_client.data.screencopy = ScreencopyFrameEvents::default();
    let frame4 = sc_mgr.capture_output(0, &wl_out, &capture_client.qh, ());
    capture_client.roundtrip(&mut comp);
    let (mut file4, _pool4, buf4) =
        create_readable_shm_buffer(&capture_client, 200, 100, wl_shm::Format::Argb8888);
    frame4.copy(&buf4);
    capture_client.roundtrip(&mut comp);

    screencopy::process_pending_screencopies(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        dp1,
        Duration::from_millis(160),
        false,
    );
    capture_client.roundtrip(&mut comp);
    assert!(capture_client.data.screencopy.ready);

    let img4 = read_shm_bgra_as_rgba(&mut file4, 200, 100);
    for (x, y) in [(10, 10), (50, 50), (150, 50), (190, 90)] {
        assert_eq!(
            img4.pixel(x, y),
            [0, 0, 0, 255],
            "screencopy during LockedClientDied must be 100% opaque black at ({x}, {y})"
        );
    }
    frame4.destroy();
}

#[test]
fn interaction_overlays_mark_border_mode_accent_and_resize_edge_highlight() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 4;
    config.theme.focused_border = Color::from_rgba(40, 40, 40, 255);
    config.theme.unfocused_border = Color::from_rgba(10, 10, 10, 255);
    config.theme.mode_layout_border = Color::from_rgba(0, 0, 255, 255);
    config.theme.mode_unfocused_border = Color::from_rgba(180, 0, 180, 255);
    config.theme.mark_border = Color::from_rgba(255, 255, 0, 255);
    config.theme.resize_edge_color = Color::from_rgba(0, 255, 255, 255);

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut c2 = TestClient::connect(&mut comp);
    // Window A occupies [0..100), Window B occupies [100..200).
    let mut w1 = c1.map_solid_window(&mut comp, [120, 120, 120, 255]);
    let mut w2 = c2.map_solid_window(&mut comp, [120, 120, 120, 255]);
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    let w1_cfg = c1.data.last_configure.clone();
    let w2_cfg = c2.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        w1_cfg.width,
        w1_cfg.height,
        [120, 120, 120, 255],
    );
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_cfg.width,
        w2_cfg.height,
        [120, 120, 120, 255],
    );

    // Focus A (west of B).
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();

    // 1. Mode accent & unfocused borders: entering "layout" switches focused border on A to pure
    //    blue (mode_layout_border) and unfocused border on B to magenta (mode_unfocused_border).
    comp.state_mut().set_keybind_mode("layout".to_string());
    let img_layout = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_layout.pixel(1, 50),
        [0, 0, 255],
        2,
        "focused border in layout mode must use mode_layout_border (blue)",
    );
    assert_rgb_near(
        img_layout.pixel(198, 50),
        [180, 0, 180],
        2,
        "unfocused border in layout mode must use mode_unfocused_border (magenta)",
    );

    // 2. Persistent Mark border: mark A, move focus to B, return to "default" (Passthrough).
    //    A's border must render bright yellow (mark_border) even in Passthrough!
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleMark)
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    comp.state_mut().set_keybind_mode("default".to_string());
    let img_mark = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_mark.pixel(1, 50),
        [255, 255, 0],
        2,
        "marked window A must render persistent yellow mark_border in Passthrough",
    );

    // 3. Active Resize edge highlight bar: clear mark, focus A, auto-select East edge (x=92..100).
    //    East edge of A must render bright cyan (resize_edge_color)!
    comp.state_mut()
        .apply_core_action(CoreAction::ClearMark)
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    comp.state_mut().set_keybind_mode("resize".to_string());
    comp.state_mut()
        .apply_core_action(CoreAction::ResizeAutoEdge)
        .unwrap();
    let img_resize = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_resize.pixel(98, 50),
        [0, 255, 255],
        2,
        "active Resize East edge must render bright cyan resize_edge_color",
    );

    // 4. Monocle occlusion: mark A, focus B, enter Monocle -> occluded tiled mark/resize on A
    //    must NOT draw a yellow sub-rect over monocle window B at x=98!
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleMark)
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::SetLayout {
            selection: LayoutSelection::Monocle,
        })
        .unwrap();
    c2.roundtrip(&mut comp);
    let w2_mono_cfg = c2.data.last_configure.clone();
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_mono_cfg.width,
        w2_mono_cfg.height,
        [120, 120, 120, 255],
    );
    let img_monocle = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_monocle.pixel(98, 50),
        [120, 120, 120],
        2,
        "occluded tiled mark/resize must not bleed through monocle window B",
    );

    // 5. Floating window Resize edge bar renders ABOVE floating window surface.
    comp.state_mut()
        .apply_core_action(CoreAction::SetLayout {
            selection: LayoutSelection::Tiled,
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating { target: None })
        .unwrap();
    let fl_wid = comp.state().core.derived_focused_window().unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: fl_wid,
            rect: Rect::new(40, 20, 100, 60),
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::ResizeAutoEdge)
        .unwrap();
    let img_float_resize = render_output_to_rgba(&mut renderer, &mut comp, mid);
    // East edge of floating rect [40..140, 20..80) -> x=138, y=50 must be bright cyan!
    assert_rgb_near(
        img_float_resize.pixel(138, 50),
        [0, 255, 255],
        2,
        "floating window Resize East edge bar must render above the floating window",
    );

    // 6. Always-visible border overlay in interaction modes even when `smart_borders` sets
    //    `border_width == 0` on a single tiled window (restored to borderless in Passthrough).
    comp.state_mut().core.config.smart_borders = true;
    comp.state_mut()
        .apply_core_action(CoreAction::ClearMark)
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::ToggleLayer,
        })
        .unwrap();
    // Reattach A to full workarea (200x100) since it is now the sole tiled window with border=0.
    c1.roundtrip(&mut comp);
    let w1_single_cfg = c1.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        w1_single_cfg.width,
        w1_single_cfg.height,
        [120, 120, 120, 255],
    );
    comp.state_mut().set_keybind_mode("layout".to_string());
    let img_smart_layout = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_smart_layout.pixel(1, 50),
        [0, 0, 255],
        2,
        "layout mode must draw mode_layout_border overlay even when smart_borders sets border=0",
    );
    comp.state_mut().set_keybind_mode("default".to_string());
    let img_smart_default = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_smart_default.pixel(1, 50),
        [120, 120, 120],
        2,
        "Passthrough must restore borderless smart_borders appearance",
    );
}

#[test]
fn interaction_mode_overlay_border_respects_nonzero_border_width_and_falls_back_for_zero() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = true;
    config.theme.border_width = 1;
    config.theme.mode_layout_border = Color::from_rgba(0, 0, 255, 255);

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut w1 = c1.map_solid_window(&mut comp, [120, 120, 120, 255]);
    c1.roundtrip(&mut comp);
    let cfg = c1.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        cfg.width,
        cfg.height,
        [120, 120, 120, 255],
    );

    // 1. Default mode with smart_borders=true: borderless (0px).
    let img_default = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_default.pixel(0, 50),
        [120, 120, 120],
        2,
        "default mode with smart_borders must not draw a border at x=0",
    );

    // 2. Layout mode with border_width=1 and smart_borders=true: overlay must be strictly 1px.
    comp.state_mut().set_keybind_mode("layout".to_string());
    let img_layout_1px = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_layout_1px.pixel(0, 50),
        [0, 0, 255],
        2,
        "layout mode with border_width=1 must draw mode_layout_border at x=0",
    );
    assert_rgb_near(
        img_layout_1px.pixel(1, 50),
        [120, 120, 120],
        2,
        "layout mode with border_width=1 must NOT inflate overlay border to 2px at x=1",
    );

    // 3. Layout mode with border_width=0: falls back to 2px so mode state stays visible.
    comp.state_mut().config.theme.border_width = 0;
    let img_layout_0px_fallback = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_layout_0px_fallback.pixel(0, 50),
        [0, 0, 255],
        2,
        "layout mode with border_width=0 must draw 2px fallback border at x=0",
    );
    assert_rgb_near(
        img_layout_0px_fallback.pixel(1, 50),
        [0, 0, 255],
        2,
        "layout mode with border_width=0 must draw 2px fallback border at x=1",
    );
    assert_rgb_near(
        img_layout_0px_fallback.pixel(2, 50),
        [120, 120, 120],
        2,
        "layout mode with border_width=0 fallback border must end before x=2",
    );
}

#[test]
fn idle_frame_zero_damage_with_borders_and_overlays() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 2;
    cfg.theme.focused_border = Color::from_rgba(0, 255, 0, 255);
    cfg.theme.unfocused_border = Color::from_rgba(0, 0, 255, 255);
    cfg.theme.mark_border = Color::from_rgba(255, 0, 0, 255);

    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut w1 = c1.map_solid_window(&mut comp, [120, 120, 120, 255]);
    let mut c2 = TestClient::connect(&mut comp);
    let mut w2 = c2.map_solid_window(&mut comp, [80, 80, 80, 255]);

    // Sync both windows to their tiled split sizes.
    c1.roundtrip(&mut comp);
    let w1_cfg = c1.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        w1_cfg.width,
        w1_cfg.height,
        [120, 120, 120, 255],
    );
    c2.roundtrip(&mut comp);
    let w2_cfg = c2.data.last_configure.clone();
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_cfg.width,
        w2_cfg.height,
        [80, 80, 80, 255],
    );

    // Also activate a persistent Mark border overlay so both window borders and monitor overlays
    // are exercised simultaneously.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleMark)
        .unwrap();

    let mut renderer = create_offscreen_renderer();
    let phys_size = Size::from((200, 100));
    let buf_size: Size<i32, Buffer> = (200, 100).into();
    let mut renderbuffer: GlesRenderbuffer =
        Offscreen::<GlesRenderbuffer>::create_buffer(&mut renderer, Fourcc::Abgr8888, buf_size)
            .expect("failed to create offscreen GlesRenderbuffer");
    let mut damage_tracker =
        OutputDamageTracker::new(phys_size, Scale::from(1.0), Transform::Normal);

    let render_frame = |renderer: &mut GlesRenderer,
                        comp: &mut HeadlessCompositor,
                        renderbuffer: &mut GlesRenderbuffer,
                        tracker: &mut OutputDamageTracker,
                        age: usize|
     -> bool {
        let state = comp.state_mut();
        let layout = (!state.is_session_locked())
            .then(|| compute_layout(&state.core, mid))
            .flatten();
        let elements = render::assemble_output_elements(renderer, state, mid, layout.as_ref());
        let clear_color = render::background_clear_color(&state.config.general);
        let mut fb = renderer
            .bind(renderbuffer)
            .expect("failed to bind offscreen renderbuffer");
        let res = tracker
            .render_output(renderer, &mut fb, age, &elements, clear_color)
            .expect("OutputDamageTracker::render_output failed");
        res.damage.is_some_and(|d| !d.is_empty())
    };

    // Frame 1 (initial full frame, age=0): must report damage.
    assert!(
        render_frame(
            &mut renderer,
            &mut comp,
            &mut renderbuffer,
            &mut damage_tracker,
            0
        ),
        "initial frame must produce damage"
    );

    // Frame 2 (unchanged idle frame, age=1): cached borders + static mark overlay -> ZERO damage!
    assert!(
        !render_frame(
            &mut renderer,
            &mut comp,
            &mut renderbuffer,
            &mut damage_tracker,
            1
        ),
        "unchanged idle frame with bordered windows and static mark overlay must produce zero damage"
    );

    // Changing focus flips border colors on both windows -> must immediately produce damage.
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    assert!(
        render_frame(
            &mut renderer,
            &mut comp,
            &mut renderbuffer,
            &mut damage_tracker,
            1
        ),
        "focus change updating border colors must produce damage"
    );

    // Next idle frame after focus change -> ZERO damage again.
    assert!(
        !render_frame(
            &mut renderer,
            &mut comp,
            &mut renderbuffer,
            &mut damage_tracker,
            1
        ),
        "idle frame after focus change must return to zero damage"
    );

    // Moving the mark overlay rect to the newly focused window -> must immediately produce damage.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleMark)
        .unwrap();
    assert!(
        render_frame(
            &mut renderer,
            &mut comp,
            &mut renderbuffer,
            &mut damage_tracker,
            1
        ),
        "moving mark overlay rect must produce damage"
    );

    // Next idle frame -> ZERO damage again.
    assert!(
        !render_frame(
            &mut renderer,
            &mut comp,
            &mut renderbuffer,
            &mut damage_tracker,
            1
        ),
        "idle frame after overlay update must return to zero damage"
    );
}

#[test]
fn hidpi_2256x1504_at_1_5x_preserves_uniform_3px_borders_on_all_four_edges() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 2; // 2 logical px @ 1.5x -> 3 physical px on all 4 edges
    config.theme.focused_border = Color::from_rgba(0, 255, 0, 255);

    let mut comp = HeadlessCompositor::new(config);
    // 2256x1504 @ 1.5x -> logical 1504x1003; un-clamped bottom rounds to 1505 (+1px overshoot).
    let mid = comp.add_output("eDP-1", (2256, 1504), 1.5, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let mut win = client.map_solid_window(&mut comp, [255, 0, 0, 255]);
    client.roundtrip(&mut comp);
    let cfg = client.data.last_configure.clone();
    client.reattach_solid(&mut comp, &mut win, cfg.width, cfg.height, [255, 0, 0, 255]);

    let img = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_eq!((img.width, img.height), (2256, 1504));

    let border_rgb = [0, 255, 0];
    let mid_x = 2256 / 2;
    let mid_y = 1504 / 2;

    let mut top_w = 0;
    while top_w < 10 && img.pixel(mid_x, top_w)[..3] == border_rgb {
        top_w += 1;
    }
    let mut bottom_w = 0;
    while bottom_w < 10 && img.pixel(mid_x, 1503 - bottom_w)[..3] == border_rgb {
        bottom_w += 1;
    }
    let mut left_w = 0;
    while left_w < 10 && img.pixel(left_w, mid_y)[..3] == border_rgb {
        left_w += 1;
    }
    let mut right_w = 0;
    while right_w < 10 && img.pixel(2255 - right_w, mid_y)[..3] == border_rgb {
        right_w += 1;
    }

    assert_eq!(
        (top_w, bottom_w, left_w, right_w),
        (3, 3, 3, 3),
        "2256x1504 @ 1.5x must preserve uniform 3px physical borders on all four edges (no bottom-edge clipping)"
    );
}

#[test]
fn offscreen_screencopy_overlay_cursor_and_mismatched_buffer_rejection() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut app = TestClient::connect(&mut comp);
    let _win = app.map_solid_window(&mut comp, [10, 20, 200, 255]);

    // Position the pointer in the middle of the output so `overlay_cursor = 1` composites it.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((100.0, 50.0)),
        InputTime::from_millis(5),
    );

    let mut renderer = create_offscreen_renderer();
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    let mut capture_client = TestClient::connect(&mut comp);
    let sc_mgr = capture_client
        .data
        .screencopy_manager
        .clone()
        .expect("zwlr_screencopy_manager_v1 must be bound");
    let wl_out = capture_client.data.outputs[0].clone();

    // 1. Capture with `overlay_cursor = 1` succeeds and renders cursor pixels over the blue window.
    capture_client.data.screencopy = ScreencopyFrameEvents::default();
    let frame_cur = sc_mgr.capture_output(1, &wl_out, &capture_client.qh, ());
    capture_client.roundtrip(&mut comp);
    let (mut file_cur, _pool_cur, buf_cur) =
        create_readable_shm_buffer(&capture_client, 200, 100, wl_shm::Format::Argb8888);
    frame_cur.copy(&buf_cur);
    capture_client.roundtrip(&mut comp);

    screencopy::process_pending_screencopies(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        dp1,
        Duration::from_millis(100),
        false,
    );
    capture_client.roundtrip(&mut comp);
    assert!(capture_client.data.screencopy.ready);
    assert!(!capture_client.data.screencopy.failed);

    let img_cur = read_shm_bgra_as_rgba(&mut file_cur, 200, 100);
    // Background far from cursor is solid blue [10, 20, 200].
    assert_rgb_near(img_cur.pixel(10, 10), [10, 20, 200], 2, "far from cursor");
    // Inside a 16x16 region around (100, 50), at least one pixel must differ due to the cursor.
    let mut cursor_pixels_found = false;
    for y in 42..68 {
        for x in 92..118 {
            let px = img_cur.pixel(x, y);
            if (i32::from(px[0]) - 10).abs() > 10
                || (i32::from(px[1]) - 20).abs() > 10
                || (i32::from(px[2]) - 200).abs() > 10
            {
                cursor_pixels_found = true;
            }
        }
    }
    assert!(
        cursor_pixels_found,
        "overlay_cursor=1 capture must composite visible cursor pixels"
    );

    // 2. Mismatched dimensions (100x50 instead of 200x100) -> protocol error InvalidBuffer (1).
    let mut bad_dim_client = TestClient::connect(&mut comp);
    let mgr_dim = bad_dim_client.data.screencopy_manager.clone().unwrap();
    let out_dim = bad_dim_client.data.outputs[0].clone();
    let frame_dim = mgr_dim.capture_output(0, &out_dim, &bad_dim_client.qh, ());
    bad_dim_client.roundtrip(&mut comp);
    let (_f_dim, _p_dim, buf_dim) =
        create_readable_shm_buffer(&bad_dim_client, 100, 50, wl_shm::Format::Argb8888);
    frame_dim.copy(&buf_dim);
    bad_dim_client.roundtrip(&mut comp);
    let err_dim = bad_dim_client
        .conn
        .protocol_error()
        .expect("mismatched SHM buffer dimensions must raise InvalidBuffer protocol error");
    assert_eq!(
        err_dim.code, 1,
        "expected InvalidBuffer (1), got {err_dim:?}"
    );

    // 3. Supported alternate format (`Xrgb8888`) succeeds.
    capture_client.data.screencopy = ScreencopyFrameEvents::default();
    let frame_xrgb = sc_mgr.capture_output(0, &wl_out, &capture_client.qh, ());
    capture_client.roundtrip(&mut comp);
    let (_f_xrgb, _p_xrgb, buf_xrgb) =
        create_readable_shm_buffer(&capture_client, 200, 100, wl_shm::Format::Xrgb8888);
    frame_xrgb.copy(&buf_xrgb);
    capture_client.roundtrip(&mut comp);
    screencopy::process_pending_screencopies(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        dp1,
        Duration::from_millis(140),
        false,
    );
    capture_client.roundtrip(&mut comp);
    assert!(
        capture_client.data.screencopy.ready && !capture_client.data.screencopy.failed,
        "Xrgb8888 SHM buffer must succeed for screencopy"
    );

    // 4. Mismatched stride (816 instead of 800) -> protocol error InvalidBuffer (1).
    let mut bad_stride_client = TestClient::connect(&mut comp);
    let mgr_stride = bad_stride_client.data.screencopy_manager.clone().unwrap();
    let out_stride = bad_stride_client.data.outputs[0].clone();
    let frame_stride = mgr_stride.capture_output(0, &out_stride, &bad_stride_client.qh, ());
    bad_stride_client.roundtrip(&mut comp);
    let bad_stride = 200 * 4 + 16;
    let bad_size = (bad_stride * 100) as usize;
    let bad_path = unique_temp_path("screencopy-stride", "shm");
    let bad_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&bad_path)
        .expect("create stride shm file");
    let _ = fs::remove_file(&bad_path);
    bad_file.set_len(bad_size as u64).unwrap();
    let shm = bad_stride_client.data.shm.as_ref().unwrap();
    let bad_pool = shm.create_pool(bad_file.as_fd(), bad_size as i32, &bad_stride_client.qh, ());
    let bad_buf = bad_pool.create_buffer(
        0,
        200,
        100,
        bad_stride,
        wl_shm::Format::Argb8888,
        &bad_stride_client.qh,
        (),
    );
    frame_stride.copy(&bad_buf);
    bad_stride_client.roundtrip(&mut comp);
    let err_stride = bad_stride_client
        .conn
        .protocol_error()
        .expect("mismatched SHM buffer stride must raise InvalidBuffer protocol error");
    assert_eq!(
        err_stride.code, 1,
        "expected InvalidBuffer (1), got {err_stride:?}"
    );
}

#[test]
fn offscreen_screencopy_rotated_outputs_region_xbgr_and_cache_reuse() {
    let mut renderer = create_offscreen_renderer();
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    for transform in [Transform::_90, Transform::_180, Transform::_270] {
        let mut cfg = Config::default();
        cfg.general.inner_gap = 0;
        cfg.general.outer_gap = 0;
        cfg.general.smart_gaps = false;
        cfg.general.smart_borders = false;
        cfg.theme.border_width = 0;

        let mut comp = HeadlessCompositor::new(cfg);
        let mid = comp.add_output("DP-1", (240, 120), 1.0, (0, 0));
        comp.state_mut()
            .update_output_geometry(mid, (240, 120), 60_000, 1.0, (0, 0), transform);

        let mode_size: Size<i32, Physical> = Size::from((240, 120));
        let oriented_size = transform.transform_size(mode_size);
        let (lw, lh) = (oriented_size.w, oriented_size.h);

        // Map a 4-quadrant window filling the full logical output:
        // TL = Red, TR = Green, BL = Blue, BR = Yellow.
        let mut app = TestClient::connect(&mut comp);
        let wl_compositor = app.data.compositor.as_ref().unwrap().clone();
        let wm_base = app.data.wm_base.as_ref().unwrap().clone();
        let surface = wl_compositor.create_surface(&app.qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &app.qh, ());
        let _toplevel = xdg_surface.get_toplevel(&app.qh, ());
        surface.commit();
        app.roundtrip(&mut comp);
        assert_eq!(
            (
                app.data.last_configure.width,
                app.data.last_configure.height
            ),
            (lw, lh),
            "logical configure for {transform:?} must match oriented size"
        );

        let (_pool, buf) = app.create_shm_buffer_fn(lw, lh, |x, y| {
            match (x < lw / 2, y < lh / 2) {
                (true, true) => [255, 0, 0, 255],     // TL: Red
                (false, true) => [0, 255, 0, 255],    // TR: Green
                (true, false) => [0, 0, 255, 255],    // BL: Blue
                (false, false) => [255, 255, 0, 255], // BR: Yellow
            }
        });
        surface.attach(Some(&buf), 0, 0);
        surface.damage_buffer(0, 0, lw, lh);
        surface.commit();
        app.roundtrip(&mut comp);

        let mut capture_client = TestClient::connect(&mut comp);
        let sc_mgr = capture_client
            .data
            .screencopy_manager
            .clone()
            .expect("zwlr_screencopy_manager_v1 must be bound");
        let wl_out = capture_client.data.outputs[0].clone();

        // 1. Full CaptureOutput: must advertise Xbgr8888, Abgr8888, Argb8888 with physical
        // mode.size (240x120) before buffer_done.
        capture_client.data.screencopy = ScreencopyFrameEvents::default();
        let frame_full = sc_mgr.capture_output(0, &wl_out, &capture_client.qh, ());
        capture_client.roundtrip(&mut comp);
        assert!(capture_client.data.screencopy.buffer_done);
        let formats: Vec<wl_shm::Format> = capture_client
            .data
            .screencopy
            .buffers
            .iter()
            .map(|(fmt, w, h, stride)| {
                assert_eq!(
                    (*w, *h, *stride),
                    (240, 120, 240 * 4),
                    "CaptureOutput for {transform:?} must advertise untransformed mode.size"
                );
                *fmt
            })
            .collect();
        assert!(formats.contains(&wl_shm::Format::Xbgr8888));
        assert!(formats.contains(&wl_shm::Format::Abgr8888));
        assert!(formats.contains(&wl_shm::Format::Argb8888));

        // Capture into zero-swizzle Xbgr8888 buffer.
        let (mut file_full, _pool_full, buf_full) =
            create_readable_shm_buffer(&capture_client, 240, 120, wl_shm::Format::Xbgr8888);
        frame_full.copy(&buf_full);
        capture_client.roundtrip(&mut comp);

        screencopy::process_pending_screencopies(
            comp.state_mut(),
            &mut renderer,
            &mut cursor_cache,
            mid,
            Duration::from_millis(50),
            false,
        );
        capture_client.roundtrip(&mut comp);
        assert!(
            capture_client.data.screencopy.ready && !capture_client.data.screencopy.failed,
            "rotated full screencopy for {transform:?} must succeed"
        );
        assert!(
            comp.state()
                .screencopy_manager_state
                .has_cached_target(mid, false),
            "renderbuffer must be cached after capture"
        );
        assert_eq!(
            comp.state().screencopy_manager_state.cached_target_count(),
            1
        );

        // Read raw Xbgr8888 (little-endian RGBA) pixels directly without swizzle.
        file_full.seek(SeekFrom::Start(0)).unwrap();
        let mut raw_full = vec![0u8; 240 * 120 * 4];
        file_full.read_exact(&mut raw_full).unwrap();
        let img_full = RgbaImage {
            width: 240,
            height: 120,
            rgba: raw_full,
        };

        // Check all 4 logical quadrant centers mapped into untransformed physical buffer space.
        let quadrant_checks = [
            (lw / 4, lh / 4, [255, 0, 0], "TL red"),
            (3 * lw / 4, lh / 4, [0, 255, 0], "TR green"),
            (lw / 4, 3 * lh / 4, [0, 0, 255], "BL blue"),
            (3 * lw / 4, 3 * lh / 4, [255, 255, 0], "BR yellow"),
        ];
        for (lx, ly, expected_rgb, label) in quadrant_checks {
            let phys_pt = transform
                .invert()
                .transform_point_in(Point::from((lx, ly)), &oriented_size);
            assert_rgb_near(
                img_full.pixel(phys_pt.x, phys_pt.y),
                expected_rgb,
                2,
                &format!("{transform:?} full capture {label}"),
            );
        }

        // 2. CaptureOutputRegion of the logical TR (Green) quadrant: must transform into
        // physical coordinates and reuse the cached renderbuffer.
        capture_client.data.screencopy = ScreencopyFrameEvents::default();
        let frame_reg = sc_mgr.capture_output_region(
            0,
            &wl_out,
            lw / 2,
            0,
            lw / 2,
            lh / 2,
            &capture_client.qh,
            (),
        );
        capture_client.roundtrip(&mut comp);
        assert!(capture_client.data.screencopy.buffer_done);
        let (_, rw, rh, _) = capture_client.data.screencopy.buffers[0];
        let (mut file_reg, _pool_reg, buf_reg) =
            create_readable_shm_buffer(&capture_client, rw, rh, wl_shm::Format::Xbgr8888);
        frame_reg.copy(&buf_reg);
        capture_client.roundtrip(&mut comp);

        screencopy::process_pending_screencopies(
            comp.state_mut(),
            &mut renderer,
            &mut cursor_cache,
            mid,
            Duration::from_millis(80),
            false,
        );
        capture_client.roundtrip(&mut comp);
        assert!(
            capture_client.data.screencopy.ready && !capture_client.data.screencopy.failed,
            "rotated region screencopy for {transform:?} must succeed"
        );
        assert_eq!(
            comp.state().screencopy_manager_state.cached_target_count(),
            1,
            "consecutive capture on same monitor must reuse single cached target"
        );

        file_reg.seek(SeekFrom::Start(0)).unwrap();
        let mut raw_reg = vec![0u8; (rw * rh * 4) as usize];
        file_reg.read_exact(&mut raw_reg).unwrap();
        let img_reg = RgbaImage {
            width: rw,
            height: rh,
            rgba: raw_reg,
        };
        assert_rgb_near(
            img_reg.pixel((rw / 2) as i32, (rh / 2) as i32),
            [0, 255, 0],
            2,
            &format!("{transform:?} CaptureOutputRegion TR green quadrant"),
        );

        // 3. Removing the output evicts the cached renderbuffer.
        comp.remove_output(mid);
        assert_eq!(
            comp.state().screencopy_manager_state.cached_target_count(),
            0,
            "output removal must evict cached screencopy renderbuffer"
        );
    }
}

#[test]
fn offscreen_fullscreen_omits_non_overlay_layers_and_uses_black_clear() {
    let mut cfg = Config::default();
    cfg.general.background = Color::from_rgba(40, 80, 160, 255);
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (400, 300), 1.0, (0, 0));

    let mut app_client = TestClient::connect(&mut comp);
    let mut layer_client = TestClient::connect(&mut comp);

    let mut app_win = app_client.map_solid_window(&mut comp, [220, 30, 30, 255]);

    let map_layer = |client: &mut TestClient,
                     comp: &mut HeadlessCompositor,
                     layer: ClientLayer,
                     anchor: LayerAnchor,
                     w: u32,
                     h: u32,
                     rgba: [u8; 4]| {
        let wl_comp = client.data.compositor.as_ref().unwrap().clone();
        let ls = client.data.layer_shell.as_ref().unwrap().clone();
        let surf = wl_comp.create_surface(&client.qh, ());
        let layer_surf =
            ls.get_layer_surface(&surf, None, layer, "fs-test".to_string(), &client.qh, ());
        layer_surf.set_anchor(anchor);
        layer_surf.set_size(w, h);
        surf.commit();
        client.roundtrip(comp);

        let (pool, buf) = client.create_shm_buffer_fn(w as i32, h as i32, |_, _| rgba);
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, w as i32, h as i32);
        surf.commit();
        client.roundtrip(comp);

        (surf, layer_surf, pool, buf)
    };

    // Map Background, Bottom, and Top layers covering the full output or top-right corner.
    let _bg = map_layer(
        &mut layer_client,
        &mut comp,
        ClientLayer::Background,
        LayerAnchor::Top | LayerAnchor::Bottom | LayerAnchor::Left | LayerAnchor::Right,
        400,
        300,
        [20, 40, 120, 255],
    );
    let _bottom = map_layer(
        &mut layer_client,
        &mut comp,
        ClientLayer::Bottom,
        LayerAnchor::Top | LayerAnchor::Bottom | LayerAnchor::Left | LayerAnchor::Right,
        400,
        300,
        [140, 30, 180, 255],
    );
    let _top = map_layer(
        &mut layer_client,
        &mut comp,
        ClientLayer::Top,
        LayerAnchor::Top | LayerAnchor::Right,
        200,
        150,
        [30, 200, 50, 255],
    );

    // Enter fullscreen on app_win, but attach an under-filled 200x150 red buffer so
    // the uncovered region (e.g. x=350, y=250) reveals the clear color (and any leaked layers).
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    app_client.roundtrip(&mut comp);
    let (fs_pool, fs_buf) = app_client.create_shm_buffer_fn(200, 150, |_, _| [220, 30, 30, 255]);
    app_win.surface.attach(Some(&fs_buf), 0, 0);
    app_win.surface.damage_buffer(0, 0, 200, 150);
    app_win.surface.commit();
    app_client.roundtrip(&mut comp);
    app_win._pool = fs_pool;
    app_win._buffer = fs_buf;

    let mut renderer = create_offscreen_renderer();

    // Verify only the single fullscreen window element is emitted (Top/Bottom/Background omitted).
    let layout = compute_layout(&comp.state().core, dp1).expect("layout must exist");
    let elements =
        render::assemble_output_elements(&mut renderer, comp.state_mut(), dp1, Some(&layout));
    assert_eq!(
        elements.len(),
        1,
        "unoccluded fullscreen must emit only the fullscreen window element (omitting Top/Bottom/Background layers)"
    );

    // Render offscreen and verify pixels: red inside fullscreen buffer, solid opaque black
    // outside (never general.background [40, 80, 160] and never Background/Bottom/Top layers).
    let img_fs = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img_fs.pixel(100, 75),
        [220, 30, 30],
        1,
        "fullscreen window content pixel",
    );
    assert_rgb_near(
        img_fs.pixel(350, 75),
        [0, 0, 0],
        1,
        "top-right behind omitted Top layer must be opaque black clear color",
    );
    assert_rgb_near(
        img_fs.pixel(350, 250),
        [0, 0, 0],
        1,
        "bottom-right uncovered region must be opaque black clear color (not general.background or Background/Bottom)",
    );

    // Mapping an Overlay layer while fullscreen still renders above the fullscreen window.
    let _overlay = map_layer(
        &mut layer_client,
        &mut comp,
        ClientLayer::Overlay,
        LayerAnchor::Top | LayerAnchor::Left,
        80,
        60,
        [240, 220, 20, 255],
    );
    let img_overlay = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img_overlay.pixel(40, 30),
        [240, 220, 20],
        1,
        "Overlay layer must still render above fullscreen window",
    );
}

#[test]
fn offscreen_fullscreen_frame_callbacks_skip_non_overlay_layers() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (400, 300), 1.0, (0, 0));

    let mut app_client = TestClient::connect(&mut comp);
    let mut bg_client = TestClient::connect(&mut comp);
    let mut bottom_client = TestClient::connect(&mut comp);
    let mut top_client = TestClient::connect(&mut comp);
    let mut overlay_client = TestClient::connect(&mut comp);

    let app_win = app_client.map_solid_window(&mut comp, [220, 30, 30, 255]);

    let map_layer = |client: &mut TestClient,
                     comp: &mut HeadlessCompositor,
                     layer: ClientLayer,
                     w: u32,
                     h: u32| {
        let wl_comp = client.data.compositor.as_ref().unwrap().clone();
        let ls = client.data.layer_shell.as_ref().unwrap().clone();
        let surf = wl_comp.create_surface(&client.qh, ());
        let layer_surf =
            ls.get_layer_surface(&surf, None, layer, "cb-test".to_string(), &client.qh, ());
        layer_surf.set_anchor(LayerAnchor::Top | LayerAnchor::Left);
        layer_surf.set_size(w, h);
        surf.commit();
        client.roundtrip(comp);

        let (pool, buf) = client.create_shm_buffer_fn(w as i32, h as i32, |_, _| [80, 80, 80, 255]);
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, w as i32, h as i32);
        surf.commit();
        client.roundtrip(comp);

        (surf, layer_surf, pool, buf)
    };

    let (bg_surf, _bg_ls, _bg_p, _bg_b) =
        map_layer(&mut bg_client, &mut comp, ClientLayer::Background, 400, 300);
    let (bottom_surf, _bot_ls, _bot_p, _bot_b) =
        map_layer(&mut bottom_client, &mut comp, ClientLayer::Bottom, 200, 100);
    let (top_surf, _top_ls, _top_p, _top_b) =
        map_layer(&mut top_client, &mut comp, ClientLayer::Top, 200, 40);
    let (overlay_surf, _ov_ls, _ov_p, _ov_b) =
        map_layer(&mut overlay_client, &mut comp, ClientLayer::Overlay, 80, 40);

    // Enter fullscreen on app_win.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    app_client.roundtrip(&mut comp);

    // Request frame callbacks on all 5 surfaces.
    let _cb_app = app_win.surface.frame(&app_client.qh, ());
    app_win.surface.commit();
    app_client.roundtrip(&mut comp);

    let _cb_bg = bg_surf.frame(&bg_client.qh, ());
    bg_surf.commit();
    bg_client.roundtrip(&mut comp);

    let _cb_bot = bottom_surf.frame(&bottom_client.qh, ());
    bottom_surf.commit();
    bottom_client.roundtrip(&mut comp);

    let _cb_top = top_surf.frame(&top_client.qh, ());
    top_surf.commit();
    top_client.roundtrip(&mut comp);

    let _cb_ov = overlay_surf.frame(&overlay_client.qh, ());
    overlay_surf.commit();
    overlay_client.roundtrip(&mut comp);

    let fs_layout = comp.state().cached_layout(dp1);
    render::send_output_frame_callbacks(
        comp.state(),
        dp1,
        fs_layout.as_deref(),
        Duration::from_millis(100),
    );
    app_client.roundtrip(&mut comp);
    bg_client.roundtrip(&mut comp);
    bottom_client.roundtrip(&mut comp);
    top_client.roundtrip(&mut comp);
    overlay_client.roundtrip(&mut comp);

    assert_eq!(
        app_client.data.frame_done_count, 1,
        "fullscreen window must receive frame callback"
    );
    assert_eq!(
        overlay_client.data.frame_done_count, 1,
        "Overlay layer must receive frame callback during fullscreen"
    );
    assert_eq!(
        bg_client.data.frame_done_count, 0,
        "Background layer must NOT receive frame callback during fullscreen"
    );
    assert_eq!(
        bottom_client.data.frame_done_count, 0,
        "Bottom layer must NOT receive frame callback during fullscreen"
    );
    assert_eq!(
        top_client.data.frame_done_count, 0,
        "Top layer must NOT receive frame callback during fullscreen"
    );

    // Exit fullscreen and send output frame callbacks again: non-Overlay layers now receive them.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    let normal_layout = comp.state().cached_layout(dp1);
    render::send_output_frame_callbacks(
        comp.state(),
        dp1,
        normal_layout.as_deref(),
        Duration::from_millis(116),
    );
    bg_client.roundtrip(&mut comp);
    bottom_client.roundtrip(&mut comp);
    top_client.roundtrip(&mut comp);

    assert_eq!(bg_client.data.frame_done_count, 1);
    assert_eq!(bottom_client.data.frame_done_count, 1);
    assert_eq!(top_client.data.frame_done_count, 1);
}

#[test]
fn offscreen_dnd_icon_renders_at_pointer_moves_and_clears_on_drop_and_lock() {
    let mut renderer = create_offscreen_renderer();
    let mut config = Config::default();
    config.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(config);
    let dp1 = comp.add_output("DP-1", (400, 300), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let mut lock_client = TestClient::connect(&mut comp);

    let bg_color = [20, 30, 140, 255];
    let bg_rgb = [20, 30, 140];
    let win = client.map_solid_window(&mut comp, bg_color);

    let mgr = client.data.data_device_manager.clone().unwrap();
    let seat = client.data.seat.clone().unwrap();
    let data_device = mgr.get_data_device(&seat, &client.qh, ());
    client.roundtrip(&mut comp);

    // Move pointer into window and press BTN_LEFT to obtain a valid drag serial.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((100.0, 100.0)),
        InputTime::from_millis(10),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(11),
    );
    client.roundtrip(&mut comp);
    let serial = client
        .data
        .pointer_button_serial
        .expect("client must receive pointer button serial");

    // Start drag with a 24x24 bright-red drag icon offset by (+8, +6) -> (108..132, 106..130).
    let icon_color = [240, 20, 20, 255];
    let icon_rgb = [240, 20, 20];
    let wl_comp = client.data.compositor.as_ref().unwrap().clone();
    let icon_surf = wl_comp.create_surface(&client.qh, ());
    let (_icon_pool, icon_buf) = client.create_shm_buffer_fn(24, 24, |_, _| icon_color);
    icon_surf.attach(Some(&icon_buf), 0, 0);
    icon_surf.offset(8, 6);
    icon_surf.damage_buffer(0, 0, 24, 24);
    icon_surf.commit();

    let source = mgr.create_data_source(&client.qh, ());
    source.offer("text/plain".to_string());
    source.set_actions(ClientDndAction::Copy);
    data_device.start_drag(Some(&source), &win.surface, Some(&icon_surf), serial);
    client.roundtrip(&mut comp);
    assert!(comp.state().dnd_icon.is_some());

    // 1. Render at initial pointer location (100, 100): icon covers (108..132, 106..130).
    let img1 = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img1.pixel(120, 118),
        icon_rgb,
        2,
        "drag-icon pixels must appear at pointer + offset",
    );
    assert_rgb_near(
        img1.pixel(102, 102),
        bg_rgb,
        2,
        "pixels outside drag-icon offset must show underlying window",
    );

    // 2. Move pointer to (240, 160): icon moves to (248..272, 166..190) and leaves no trails.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((240.0, 160.0)),
        InputTime::from_millis(20),
    );
    client.roundtrip(&mut comp);
    let img2 = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img2.pixel(260, 178),
        icon_rgb,
        2,
        "drag-icon pixels must follow pointer motion",
    );
    assert_rgb_near(
        img2.pixel(120, 118),
        bg_rgb,
        2,
        "previous drag-icon location must restore to window pixels (no trails)",
    );

    // 3. Release BTN_LEFT (drop): drag-icon disappears completely.
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(30),
    );
    client.roundtrip(&mut comp);
    assert!(comp.state().dnd_icon.is_none());
    let img3 = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img3.pixel(260, 178),
        bg_rgb,
        2,
        "drag-icon pixels must disappear after drop",
    );

    // 4. Start a second drag and lock the session mid-drag: icon is cancelled and suppressed.
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(40),
    );
    client.roundtrip(&mut comp);
    let serial2 = client.data.pointer_button_serial.unwrap();

    let green_icon_color = [20, 230, 40, 255];
    let icon_surf2 = wl_comp.create_surface(&client.qh, ());
    let (_icon_pool2, icon_buf2) = client.create_shm_buffer_fn(24, 24, |_, _| green_icon_color);
    icon_surf2.attach(Some(&icon_buf2), 0, 0);
    icon_surf2.damage_buffer(0, 0, 24, 24);
    icon_surf2.commit();

    let source2 = mgr.create_data_source(&client.qh, ());
    source2.offer("text/plain".to_string());
    source2.set_actions(ClientDndAction::Copy);
    data_device.start_drag(Some(&source2), &win.surface, Some(&icon_surf2), serial2);
    client.roundtrip(&mut comp);
    assert!(comp.state().dnd_icon.is_some());

    let lock_mgr = lock_client.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&lock_client.qh, ());
    lock_client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());
    assert!(comp.state().dnd_icon.is_none());

    let img_locked = render_output_to_rgba(&mut renderer, &mut comp, dp1);
    assert_rgb_near(
        img_locked.pixel(250, 170),
        [0, 0, 0],
        1,
        "session lock must suppress drag-icon and render opaque black",
    );

    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
}

#[test]
fn urgent_border_color_renders_on_unfocused_window_and_clears_on_focus() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 4;
    config.theme.focused_border = Color::from_rgba(0, 220, 0, 255);
    config.theme.unfocused_border = Color::from_rgba(80, 80, 80, 255);
    config.theme.urgent_border = Color::from_rgba(255, 20, 20, 255);

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut c2 = TestClient::connect(&mut comp);

    let mut w1 = c1.map_solid_window(&mut comp, [255, 255, 255, 255]);
    c1.roundtrip(&mut comp);
    let wid1 = comp.state().core.derived_focused_window().unwrap();

    let mut w2 = c2.map_solid_window(&mut comp, [0, 0, 255, 255]);
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    let wid2 = comp.state().core.derived_focused_window().unwrap();
    assert_ne!(wid1, wid2);

    let w1_cfg = c1.data.last_configure.clone();
    let w2_cfg = c2.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        w1_cfg.width,
        w1_cfg.height,
        [255, 255, 255, 255],
    );
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_cfg.width,
        w2_cfg.height,
        [0, 0, 255, 255],
    );

    // Initially: w1 (left [0..100)) has gray unfocused border; w2 (right [100..200)) has green focused border.
    let img_before = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_before.pixel(2, 50),
        [80, 80, 80],
        2,
        "unfocused non-urgent window must render unfocused_border",
    );
    assert_rgb_near(
        img_before.pixel(102, 50),
        [0, 220, 0],
        2,
        "focused window must render focused_border",
    );

    // Mark unfocused w1 urgent -> left border must switch to urgent_border ([255, 20, 20]).
    comp.state_mut()
        .apply_core_event(CoreEvent::WindowUrgencyChanged {
            window_id: wid1,
            urgent: true,
        });
    let img_urgent = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_urgent.pixel(2, 50),
        [255, 20, 20],
        2,
        "unfocused urgent window must render theme.urgent_border",
    );
    assert_rgb_near(
        img_urgent.pixel(102, 50),
        [0, 220, 0],
        2,
        "focused window border remains focused_border while sibling is urgent",
    );

    // Focus w1 -> urgency auto-clears and w1 renders focused_border.
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    let img_cleared = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_cleared.pixel(2, 50),
        [0, 220, 0],
        2,
        "focusing urgent window must clear urgency and render focused_border",
    );
    assert_rgb_near(
        img_cleared.pixel(102, 50),
        [80, 80, 80],
        2,
        "previously focused window must render unfocused_border",
    );
}

#[test]
fn ring_hidden_window_absent_until_toggled_and_persists_across_workspace_switch() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.general.default_floating_size = leaf_core::Size::new(100, 50);
    config.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut c2 = TestClient::connect(&mut comp);

    let mut w1 = c1.map_solid_window(&mut comp, [0, 0, 255, 255]); // pure blue
    let mut w2 = c2.map_solid_window(&mut comp, [255, 255, 0, 255]); // pure yellow (focused)
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);

    // Move focused w2 into the Ring (default ring_show_on_add = false): w1 expands to 200x100, w2 disappears.
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggleWindow { target: None })
        .unwrap();
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    let w1_cfg = c1.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        w1_cfg.width,
        w1_cfg.height,
        [0, 0, 255, 255],
    );

    let img_hidden = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_hidden.pixel(100, 50),
        [0, 0, 255],
        2,
        "center pixel must show underlying window while Ring is hidden",
    );
    assert_rgb_near(
        img_hidden.pixel(180, 50),
        [0, 0, 255],
        2,
        "right pixel must show underlying window while Ring is hidden",
    );

    // Toggle Ring visible: yellow floating window appears centered over blue workspace "1".
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggle)
        .unwrap();
    c2.roundtrip(&mut comp);
    let w2_cfg = c2.data.last_configure.clone();
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        w2_cfg.width,
        w2_cfg.height,
        [255, 255, 0, 255],
    );

    let img_shown = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_shown.pixel(100, 50),
        [255, 255, 0],
        2,
        "center pixel must show yellow Ring window after toggle",
    );

    // Switch to empty workspace "2": Ring stays visible as an orthogonal overlay (yellow centered over black bg).
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    let img_ws2 = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_ws2.pixel(100, 50),
        [255, 255, 0],
        2,
        "center pixel must keep showing yellow Ring window after workspace switch",
    );
    assert_rgb_near(
        img_ws2.pixel(2, 2),
        [0, 0, 0],
        2,
        "corner pixel must show empty workspace 2 background behind Ring overlay",
    );

    // Switch back to workspace "1" and toggle Ring hidden: blue window covers the output again.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggle)
        .unwrap();
    let img_rehidden = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_rehidden.pixel(100, 50),
        [0, 0, 255],
        2,
        "center pixel must return to blue window after hiding Ring again",
    );

    // Fullscreen w1 on workspace "1", then toggle Ring visible: Ring must render ABOVE fullscreen w1
    // without clearing fullscreen, and with focused_border color on the Ring frame.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    let ws1 = comp.state().core.monitors[mid].active_workspace;
    assert!(comp.state().core.workspaces[ws1].fullscreen.is_some());

    comp.state_mut()
        .apply_core_action(CoreAction::RingToggle)
        .unwrap();
    assert!(
        comp.state().core.workspaces[ws1].fullscreen.is_some(),
        "toggling Ring visible must preserve underlying workspace fullscreen"
    );
    let img_above_fs = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_above_fs.pixel(100, 50),
        [255, 255, 0],
        2,
        "center pixel must render yellow Ring window above fullscreen window",
    );
    assert_rgb_near(
        img_above_fs.pixel(2, 2),
        [0, 0, 255],
        2,
        "corner pixel must keep rendering blue fullscreen window behind Ring",
    );

    // Enable borders and verify the focused Ring window gets focused_border (green) while
    // unfocused w1 gets unfocused_border (red).
    let fs_wid = comp.state().core.workspaces[ws1].fullscreen.unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen {
            target: Some(leaf_core::NodeSelector::Window(fs_wid)),
        })
        .unwrap();
    comp.state_mut().config.theme.border_width = 4;
    comp.state_mut().config.theme.focused_border = Color::from_rgba(0, 255, 0, 255);
    comp.state_mut().config.theme.unfocused_border = Color::from_rgba(255, 0, 0, 255);
    let mut core_cfg = comp.state().core.config.clone();
    core_cfg.border_width = 4;
    comp.state_mut()
        .apply_core_event(leaf_core::CoreEvent::ConfigUpdated {
            config: core_cfg,
            static_rules: vec![],
        });
    let img_borders = render_output_to_rgba(&mut renderer, &mut comp, mid);
    // Ring window is centered 100x50 at (50, 25) -> top border pixel (100, 26) must be green (focused).
    assert_rgb_near(
        img_borders.pixel(100, 26),
        [0, 255, 0],
        2,
        "focused Ring window must render focused_border",
    );
    // Underlying tiled w1 covers (0, 0, 200, 100) -> top-left border pixel (1, 1) must be red (unfocused).
    assert_rgb_near(
        img_borders.pixel(1, 1),
        [255, 0, 0],
        2,
        "underlying workspace window must render unfocused_border while Ring is focused",
    );
}

#[test]
fn single_pixel_buffer_renders_exact_rgba_fill_color() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let spb_mgr = client
        .data
        .single_pixel_buffer_manager
        .clone()
        .expect("wp_single_pixel_buffer_manager_v1 must be advertised");
    let viewporter = client
        .data
        .viewporter
        .clone()
        .expect("wp_viewporter must be advertised");
    let wl_comp = client.data.compositor.clone().unwrap();
    let wm_base = client.data.wm_base.clone().unwrap();
    let qh = client.queue.handle();

    let surface = wl_comp.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    client.roundtrip(&mut comp);

    let viewport = viewporter.get_viewport(&surface, &qh, ());
    viewport.set_destination(200, 100);

    // 0x4000_0000 / u32::MAX ≈ 64/255, 0x8000_0000 ≈ 128/255, 0xC000_0000 ≈ 192/255.
    let buf =
        spb_mgr.create_u32_rgba_buffer(0x4000_0000, 0x8000_0000, 0xC000_0000, u32::MAX, &qh, ());
    surface.attach(Some(&buf), 0, 0);
    surface.damage_buffer(0, 0, 1, 1);
    surface.commit();
    client.roundtrip(&mut comp);

    let img = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img.pixel(100, 50),
        [64, 128, 192],
        2,
        "wp_single_pixel_buffer_v1 surface must render exact RGBA fill color",
    );
    assert_rgb_near(
        img.pixel(10, 10),
        [64, 128, 192],
        2,
        "wp_single_pixel_buffer_v1 fill must cover full viewport destination",
    );
}

#[test]
fn alpha_modifier_blends_surface_over_compositor_background() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 200, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let alpha_mgr = client
        .data
        .alpha_modifier
        .clone()
        .expect("wp_alpha_modifier_v1 must be advertised");

    // Map opaque red window covering the full 200x100 output.
    let win = client.map_solid_window(&mut comp, [200, 0, 0, 255]);
    client.roundtrip(&mut comp);

    let img_opaque = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_opaque.pixel(100, 50),
        [200, 0, 0],
        2,
        "window must render opaque red before alpha modifier is applied",
    );

    // Apply 50% alpha multiplier without attaching a new buffer.
    comp.state_mut().redraw_requested.clear();
    let qh = client.queue.handle();
    let alpha_surf = alpha_mgr.get_surface(&win.surface, &qh, ());
    alpha_surf.set_multiplier(u32::MAX / 2);
    win.surface.commit();
    client.roundtrip(&mut comp);

    assert!(
        comp.state().redraw_requested.contains(&mid),
        "alpha-only commit must schedule a redraw on the hosting monitor"
    );

    let img_half = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_half.pixel(100, 50),
        [100, 0, 100],
        3,
        "50% wp_alpha_modifier_v1 red surface over [0, 0, 200] background must blend to [100, 0, 100]",
    );

    // Destroying the wp_alpha_modifier_surface_v1 restores full opacity on next commit.
    alpha_surf.destroy();
    win.surface.commit();
    client.roundtrip(&mut comp);

    let img_restored = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_restored.pixel(100, 50),
        [200, 0, 0],
        2,
        "destroying wp_alpha_modifier_surface_v1 must restore opaque red rendering",
    );
}

#[test]
fn ime_popup_renders_at_cursor_offset_clamps_to_output_and_hides_on_dismiss_or_lock() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(10, 10, 10, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (400, 300), 1.0, (0, 0));

    // Mock IME client binds zwp_input_method_v2.
    let mut ime = TestClient::connect(&mut comp);
    let ime_mgr = ime
        .data
        .input_method_manager
        .clone()
        .expect("zwp_input_method_manager_v2 must be advertised");
    let ime_seat = ime.data.seat.clone().unwrap();
    let ime_qh = ime.queue.handle();
    let input_method = ime_mgr.get_input_method(&ime_seat, &ime_qh, ());
    ime.roundtrip(&mut comp);

    // App maps a solid blue 400x300 window and enables zwp_text_input_v3.
    let mut app = TestClient::connect(&mut comp);
    let _win = app.map_solid_window(&mut comp, [0, 0, 200, 255]);
    let ti_mgr = app
        .data
        .text_input_manager
        .clone()
        .expect("zwp_text_input_manager_v3 must be advertised");
    let app_seat = app.data.seat.clone().unwrap();
    let app_qh = app.queue.handle();
    let text_input = ti_mgr.get_text_input(&app_seat, &app_qh, ());
    app.roundtrip(&mut comp);

    text_input.enable();
    text_input.set_cursor_rectangle(40, 30, 2, 20);
    text_input.commit();
    app.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    // Mock IME creates a solid green 80x40 candidate popup surface.
    let ime_comp = ime.data.compositor.clone().unwrap();
    let ime_shm = ime.data.shm.clone().unwrap();
    let popup_surf = ime_comp.create_surface(&ime_qh, ());
    let _ime_popup = input_method.get_input_popup_surface(&popup_surf, &ime_qh, ());
    let (_popup_pool, popup_buf) =
        create_shm_buffer_fn(&ime_shm, &ime_qh, 80, 40, |_, _| [0, 220, 0, 255]);
    popup_surf.attach(Some(&popup_buf), 0, 0);
    popup_surf.damage_buffer(0, 0, 80, 40);
    popup_surf.commit();
    ime.roundtrip(&mut comp);

    // Expected popup rect: x = 40..120, y = 30 + 20 = 50..90.
    let img = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img.pixel(80, 70),
        [0, 220, 0],
        2,
        "IME popup must render green directly below cursor_rectangle at (40..120, 50..90)",
    );
    assert_rgb_near(
        img.pixel(20, 20),
        [0, 0, 200],
        2,
        "window outside IME popup must remain blue",
    );
    assert_rgb_near(
        img.pixel(80, 35),
        [0, 0, 200],
        2,
        "cursor row above IME popup must remain unobscured blue",
    );

    // Move cursor near bottom-right corner: (360, 270, 2, 20).
    // Below would overflow y=300 -> flips above to y = 270 - 40 = 230..270;
    // Right would overflow x=400 -> clamps to x = 400 - 80 = 320..400.
    text_input.set_cursor_rectangle(360, 270, 2, 20);
    text_input.commit();
    app.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    let img_clamped = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_clamped.pixel(350, 250),
        [0, 220, 0],
        2,
        "IME popup near bottom-right edge must flip above cursor and clamp to (320..400, 230..270)",
    );
    assert_rgb_near(
        img_clamped.pixel(80, 70),
        [0, 0, 200],
        2,
        "previous IME popup location must be cleared back to window blue",
    );

    // Locking the session strictly suppresses IME popup rendering (opaque black).
    let mut locker = TestClient::connect(&mut comp);
    let lock_mgr = locker.data.session_lock_manager.clone().unwrap();
    let locker_qh = locker.queue.handle();
    let lock = lock_mgr.lock(&locker_qh, ());
    locker.roundtrip(&mut comp);
    assert!(locker.data.lock_locked);

    let img_locked = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_locked.pixel(350, 250),
        [0, 0, 0],
        1,
        "IME popup MUST be strictly suppressed while session is locked",
    );

    // Unlock and verify dismissing via disable() removes the popup cleanly.
    lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);
    app.roundtrip(&mut comp);

    text_input.disable();
    text_input.commit();
    app.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    let img_dismissed = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_dismissed.pixel(350, 250),
        [0, 0, 200],
        2,
        "dismissed IME popup must disappear from rendered output",
    );
}

fn render_mirror_output_to_rgba_cached(
    renderer: &mut GlesRenderer,
    comp: &mut HeadlessCompositor,
    source_mid: leaf_core::MonitorId,
    mirror_size: (i32, i32),
    cursor_cache: &mut CursorThemeCache,
    cache: &mut Option<render::MirrorRenderCache>,
) -> RgbaImage {
    let mirror_phys: Size<i32, Physical> = Size::from(mirror_size);
    let elements = render::assemble_mirror_output_elements(
        renderer,
        comp.state_mut(),
        source_mid,
        mirror_phys,
        cursor_cache,
        cache,
    );

    let buf_size: Size<i32, Buffer> = Size::from(mirror_size);
    let mut rb: GlesRenderbuffer =
        Offscreen::<GlesRenderbuffer>::create_buffer(renderer, Fourcc::Abgr8888, buf_size)
            .expect("create mirror offscreen GlesRenderbuffer");
    let mut fb = renderer.bind(&mut rb).expect("bind mirror renderbuffer");

    let mut tracker = OutputDamageTracker::new(mirror_phys, Scale::from(1.0), Transform::Normal);
    tracker
        .render_output(
            renderer,
            &mut fb,
            0,
            &elements,
            smithay::backend::renderer::Color32F::new(0.0, 0.0, 0.0, 1.0),
        )
        .expect("render mirror output");

    let mapping = renderer
        .copy_framebuffer(&fb, Rectangle::from_size(buf_size), Fourcc::Abgr8888)
        .expect("copy mirror framebuffer");
    let rgba = renderer
        .map_texture(&mapping)
        .expect("map mirror framebuffer")
        .to_vec();

    RgbaImage {
        width: mirror_size.0 as u32,
        height: mirror_size.1 as u32,
        rgba,
    }
}

fn render_mirror_output_to_rgba(
    renderer: &mut GlesRenderer,
    comp: &mut HeadlessCompositor,
    source_mid: leaf_core::MonitorId,
    mirror_size: (i32, i32),
) -> RgbaImage {
    let mut cursor_cache = CursorThemeCache::with_fallback_only(24);
    let mut cache = None;
    render_mirror_output_to_rgba_cached(
        renderer,
        comp,
        source_mid,
        mirror_size,
        &mut cursor_cache,
        &mut cache,
    )
}

#[test]
fn offscreen_output_mirror_1to1_letterbox_pillarbox_and_session_lock_parity() {
    // Pure geometry sanity checks first.
    assert_eq!(
        render::compute_mirror_dest_rect(Size::from((2256, 1504)), Size::from((1920, 1080))),
        Rectangle::new(Point::from((150, 0)), Size::from((1620, 1080)))
    );
    assert_eq!(
        render::compute_mirror_dest_rect(Size::from((1920, 1080)), Size::from((1024, 768))),
        Rectangle::new(Point::from((0, 96)), Size::from((1024, 576)))
    );

    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.theme.border_width = 0;
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;

    let mut comp = HeadlessCompositor::new(config);
    let source_mid = comp.add_output("eDP-1", (300, 200), 1.0, (0, 0));

    // Map a 300x200 window with top half solid red (220, 20, 20) and bottom half solid blue (20, 20, 220)
    // so we verify exact content parity AND upright Y-orientation.
    let mut client = TestClient::connect(&mut comp);
    let qh = client.queue.handle();
    let compositor = client.data.compositor.clone().unwrap();
    let wm_base = client.data.wm_base.clone().unwrap();
    let shm = client.data.shm.clone().unwrap();

    let wl_surf = compositor.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&wl_surf, &qh, ());
    let _toplevel = xdg_surf.get_toplevel(&qh, ());
    wl_surf.commit();
    client.roundtrip(&mut comp);
    assert!(client.data.last_configure.serial.is_some());

    let (_pool, buf) = create_shm_buffer_fn(&shm, &qh, 300, 200, |_x, y| {
        if y < 100 {
            [20, 20, 220, 255] // ARGB/XRGB little-endian: B=20, G=20, R=220 (Red)
        } else {
            [220, 20, 20, 255] // B=220, G=20, R=20 (Blue)
        }
    });
    wl_surf.attach(Some(&buf), 0, 0);
    wl_surf.damage_buffer(0, 0, 300, 200);
    wl_surf.commit();
    client.roundtrip(&mut comp);

    // 1. 1:1 resolution mirror (300x200 -> 300x200): verify top=red, bottom=blue (upright!).
    let img_1to1 = render_mirror_output_to_rgba(&mut renderer, &mut comp, source_mid, (300, 200));
    assert_rgb_near(
        img_1to1.pixel(150, 40),
        [220, 20, 20],
        3,
        "1:1 mirror top half must be red (verifying upright orientation)",
    );
    assert_rgb_near(
        img_1to1.pixel(150, 160),
        [20, 20, 220],
        3,
        "1:1 mirror bottom half must be blue (verifying upright orientation)",
    );

    // 2. Pillarboxed mirror (3:2 source 300x200 -> 16:9 mirror 320x180 => dest (25, 0, 270, 180)).
    let img_pillar = render_mirror_output_to_rgba(&mut renderer, &mut comp, source_mid, (320, 180));
    assert_rgb_near(
        img_pillar.pixel(10, 90),
        [0, 0, 0],
        1,
        "left pillarbox bar must be opaque black",
    );
    assert_rgb_near(
        img_pillar.pixel(310, 90),
        [0, 0, 0],
        1,
        "right pillarbox bar must be opaque black",
    );
    assert_rgb_near(
        img_pillar.pixel(160, 40),
        [220, 20, 20],
        3,
        "pillarboxed mirror top content must be red",
    );
    assert_rgb_near(
        img_pillar.pixel(160, 140),
        [20, 20, 220],
        3,
        "pillarboxed mirror bottom content must be blue",
    );

    // 3. Letterboxed mirror (3:2 source 300x200 -> 1:1 mirror 300x300 => dest (0, 50, 300, 200)).
    let img_letter = render_mirror_output_to_rgba(&mut renderer, &mut comp, source_mid, (300, 300));
    assert_rgb_near(
        img_letter.pixel(150, 20),
        [0, 0, 0],
        1,
        "top letterbox bar must be opaque black",
    );
    assert_rgb_near(
        img_letter.pixel(150, 280),
        [0, 0, 0],
        1,
        "bottom letterbox bar must be opaque black",
    );
    assert_rgb_near(
        img_letter.pixel(150, 90),
        [220, 20, 20],
        3,
        "letterboxed mirror top content must be red",
    );
    assert_rgb_near(
        img_letter.pixel(150, 210),
        [20, 20, 220],
        3,
        "letterboxed mirror bottom content must be blue",
    );

    // 4. Session-Lock Security Parity:
    // 4a. Locked without lock surface -> 100% solid opaque black (zero desktop leak!).
    let mut locker = TestClient::connect(&mut comp);
    let lock_mgr = locker.data.session_lock_manager.clone().unwrap();
    let locker_qh = locker.queue.handle();
    let lock = lock_mgr.lock(&locker_qh, ());
    locker.roundtrip(&mut comp);
    assert!(locker.data.lock_locked);

    let img_locked_blank =
        render_mirror_output_to_rgba(&mut renderer, &mut comp, source_mid, (320, 180));
    assert_rgb_near(
        img_locked_blank.pixel(160, 40),
        [0, 0, 0],
        1,
        "locked mirror without lock surface must be opaque black (top)",
    );
    assert_rgb_near(
        img_locked_blank.pixel(160, 140),
        [0, 0, 0],
        1,
        "locked mirror without lock surface must be opaque black (bottom)",
    );

    // 4b. Commit a green (0, 200, 0) lock surface on eDP-1 -> mirror shows green lock surface
    //     in content region and black in pillarbox bars.
    let locker_comp = locker.data.compositor.clone().unwrap();
    let locker_shm = locker.data.shm.clone().unwrap();
    let lock_wl_surf = locker_comp.create_surface(&locker_qh, ());
    let wl_out = locker.data.outputs[0].clone();
    let lock_surf = lock.get_lock_surface(&lock_wl_surf, &wl_out, &locker_qh, ());
    locker.roundtrip(&mut comp);
    let _ = lock_surf;
    let (_lpool, lbuf) =
        create_shm_buffer_fn(&locker_shm, &locker_qh, 300, 200, |_, _| [0, 200, 0, 255]);
    lock_wl_surf.attach(Some(&lbuf), 0, 0);
    lock_wl_surf.damage_buffer(0, 0, 300, 200);
    lock_wl_surf.commit();
    locker.roundtrip(&mut comp);

    let img_locked_surface =
        render_mirror_output_to_rgba(&mut renderer, &mut comp, source_mid, (320, 180));
    assert_rgb_near(
        img_locked_surface.pixel(160, 90),
        [0, 200, 0],
        3,
        "locked mirror must display the source output's green lock surface",
    );
    assert_rgb_near(
        img_locked_surface.pixel(10, 90),
        [0, 0, 0],
        1,
        "locked mirror pillarbox bar must remain opaque black",
    );

    // 4c. LockedClientDied -> 100% solid opaque black (never leaks desktop!).
    comp.state_mut().session_lock = SessionLockState::LockedClientDied;
    let img_locked_died =
        render_mirror_output_to_rgba(&mut renderer, &mut comp, source_mid, (320, 180));
    assert_rgb_near(
        img_locked_died.pixel(160, 90),
        [0, 0, 0],
        1,
        "LockedClientDied mirror must be solid opaque black",
    );
}

#[test]
fn session_lock_suppresses_unlocked_client_cursor_surface_and_allows_lock_client_cursor() {
    let mut renderer = create_offscreen_renderer();
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (320, 200), 1.0, (0, 0));
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    // Connect desktop client and map a solid gray window so pointer can enter it.
    let mut desktop = TestClient::connect(&mut comp);
    let d_qh = desktop.queue.handle();
    let d_comp = desktop.data.compositor.clone().unwrap();
    let d_shm = desktop.data.shm.clone().unwrap();
    let d_wm = desktop.data.wm_base.clone().unwrap();

    let win_surf = d_comp.create_surface(&d_qh, ());
    let win_xdg = d_wm.get_xdg_surface(&win_surf, &d_qh, ());
    let _win_top = win_xdg.get_toplevel(&d_qh, ());
    win_surf.commit();
    desktop.roundtrip(&mut comp);

    let (_wpool, wbuf) = create_shm_buffer_fn(&d_shm, &d_qh, 320, 200, |_, _| [60, 60, 60, 255]);
    win_surf.attach(Some(&wbuf), 0, 0);
    win_surf.damage_buffer(0, 0, 320, 200);
    win_surf.commit();
    desktop.roundtrip(&mut comp);

    // Move pointer into the desktop window so desktop client receives wl_pointer.enter.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        (100.0, 100.0).into(),
        InputTime::from_millis(10),
    );
    desktop.roundtrip(&mut comp);
    let d_enter_serial = desktop
        .data
        .pointer_enter_serial
        .expect("desktop client must receive pointer enter serial");
    let d_pointer = desktop.data.pointer.clone().expect("desktop wl_pointer");

    // Desktop client sets a 32x32 bright-magenta custom cursor surface at hotspot (0, 0).
    let d_cursor_surf = d_comp.create_surface(&d_qh, ());
    let (_dcpool, dcbuf) = create_shm_buffer_fn(&d_shm, &d_qh, 32, 32, |_, _| [255, 0, 255, 255]);
    d_cursor_surf.attach(Some(&dcbuf), 0, 0);
    d_cursor_surf.damage_buffer(0, 0, 32, 32);
    let _d_frame_unlocked = d_cursor_surf.frame(&d_qh, ());
    d_cursor_surf.commit();
    d_pointer.set_cursor(d_enter_serial, Some(&d_cursor_surf), 0, 0);
    desktop.roundtrip(&mut comp);
    let desktop_cursor_server_surf = match &comp.state().cursor_status {
        CursorImageStatus::Surface(s) => s.clone(),
        other => panic!("expected Surface cursor status, got {other:?}"),
    };

    // Unlocked: custom magenta cursor renders at (116, 116) (outside 16x16 fallback arrow)
    // and receives frame callbacks.
    let img_unlocked =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, mid, &mut cursor_cache);
    assert_rgb_near(
        img_unlocked.pixel(116, 116),
        [255, 0, 255],
        3,
        "unlocked desktop client custom cursor must be rendered",
    );
    let layout = comp.state().cached_layout(mid);
    render::send_output_frame_callbacks(
        comp.state(),
        mid,
        layout.as_deref(),
        Duration::from_millis(16),
    );
    comp.flush();
    desktop.roundtrip(&mut comp);
    assert_eq!(desktop.data.frame_done_count, 1);

    // Arm a new frame callback on desktop's cursor surface BEFORE locking.
    let _d_frame_locked = d_cursor_surf.frame(&d_qh, ());
    d_cursor_surf.commit();
    desktop.roundtrip(&mut comp);

    // Connect lock client and lock the session with a dark-green (0, 80, 0) lock surface.
    let mut locker = TestClient::connect(&mut comp);
    let l_qh = locker.queue.handle();
    let lock_mgr = locker.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&l_qh, ());
    locker.roundtrip(&mut comp);
    assert!(locker.data.lock_locked);

    let l_comp = locker.data.compositor.clone().unwrap();
    let l_shm = locker.data.shm.clone().unwrap();
    let lock_wl_surf = l_comp.create_surface(&l_qh, ());
    let l_out = locker.data.outputs[0].clone();
    let _lock_surf = lock.get_lock_surface(&lock_wl_surf, &l_out, &l_qh, ());
    locker.roundtrip(&mut comp);
    let (_lpool, lbuf) = create_shm_buffer_fn(&l_shm, &l_qh, 320, 200, |_, _| [0, 80, 0, 255]);
    lock_wl_surf.attach(Some(&lbuf), 0, 0);
    lock_wl_surf.damage_buffer(0, 0, 320, 200);
    lock_wl_surf.commit();
    locker.roundtrip(&mut comp);

    // Force desktop's cursor surface into `state.cursor_status` while `Locked`:
    // `push_cursor_elements`, `send_output_frame_callbacks`, and `signal_output_commit_barriers`
    // MUST suppress it (drawing the fallback default arrow instead) and MUST NOT signal it.
    comp.state_mut().cursor_status = CursorImageStatus::Surface(desktop_cursor_server_surf);
    let img_locked_suppressed =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, mid, &mut cursor_cache);
    assert_rgb_near(
        img_locked_suppressed.pixel(116, 116),
        [0, 80, 0],
        3,
        "unlocked client cursor surface must NOT render while session-locked",
    );
    assert_rgb_near(
        img_locked_suppressed.pixel(101, 102),
        [255, 255, 255],
        3,
        "fallback default arrow cursor must render in place of suppressed desktop cursor",
    );

    render::send_output_frame_callbacks(comp.state(), mid, None, Duration::from_millis(32));
    let now = comp.state().clock.now().into();
    assert_eq!(
        render::signal_output_commit_barriers(comp.state_mut(), mid, None, now),
        0
    );
    comp.flush();
    desktop.roundtrip(&mut comp);
    assert_eq!(
        desktop.data.frame_done_count, 1,
        "unlocked client cursor surface must NOT receive frame callbacks while session-locked"
    );

    // Move pointer over the lock surface so lock client receives wl_pointer.enter and sets its
    // OWN 32x32 bright-cyan custom cursor surface.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        (100.0, 100.0).into(),
        InputTime::from_millis(20),
    );
    locker.roundtrip(&mut comp);
    let l_enter_serial = locker
        .data
        .pointer_enter_serial
        .expect("lock client must receive pointer enter serial");
    let l_pointer = locker.data.pointer.clone().expect("lock wl_pointer");

    let l_cursor_surf = l_comp.create_surface(&l_qh, ());
    let (_lcpool, lcbuf) = create_shm_buffer_fn(&l_shm, &l_qh, 32, 32, |_, _| [0, 255, 255, 255]);
    l_cursor_surf.attach(Some(&lcbuf), 0, 0);
    l_cursor_surf.damage_buffer(0, 0, 32, 32);
    let _l_frame_locked = l_cursor_surf.frame(&l_qh, ());
    l_cursor_surf.commit();
    l_pointer.set_cursor(l_enter_serial, Some(&l_cursor_surf), 0, 0);
    locker.roundtrip(&mut comp);

    // Lock client's own cursor surface IS rendered and DOES receive frame callbacks during Locked.
    let img_lock_cursor =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, mid, &mut cursor_cache);
    assert_rgb_near(
        img_lock_cursor.pixel(116, 116),
        [0, 255, 255],
        3,
        "lock client's own custom cursor surface must render while Locked",
    );
    render::send_output_frame_callbacks(comp.state(), mid, None, Duration::from_millis(48));
    comp.flush();
    locker.roundtrip(&mut comp);
    assert_eq!(
        locker.data.frame_done_count, 1,
        "lock client's own cursor surface must receive frame callbacks while Locked"
    );

    // Re-arm frame callback on lock client's cursor surface, then enter LockedClientDied:
    // NO client cursor surface is allowed in LockedClientDied (falls back to default arrow over
    // opaque black, and receives zero frame callbacks).
    let _l_frame_died = l_cursor_surf.frame(&l_qh, ());
    l_cursor_surf.commit();
    locker.roundtrip(&mut comp);

    comp.state_mut().session_lock = SessionLockState::LockedClientDied;
    let img_died =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, mid, &mut cursor_cache);
    assert_rgb_near(
        img_died.pixel(116, 116),
        [0, 0, 0],
        1,
        "no client cursor surface may render in LockedClientDied",
    );
    assert_rgb_near(
        img_died.pixel(101, 102),
        [255, 255, 255],
        3,
        "fallback default arrow cursor must render in LockedClientDied",
    );

    render::send_output_frame_callbacks(comp.state(), mid, None, Duration::from_millis(64));
    comp.flush();
    locker.roundtrip(&mut comp);
    assert_eq!(
        locker.data.frame_done_count, 1,
        "cursor surface must NOT receive frame callbacks in LockedClientDied"
    );
}

#[test]
fn offscreen_persistent_mirror_cache_incremental_damage_resize_and_lock_transition() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.theme.border_width = 0;
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;

    let mut comp = HeadlessCompositor::new(config);
    let source_mid = comp.add_output("eDP-1", (300, 200), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let qh = client.queue.handle();
    let compositor = client.data.compositor.clone().unwrap();
    let wm_base = client.data.wm_base.clone().unwrap();
    let shm = client.data.shm.clone().unwrap();

    let wl_surf = compositor.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&wl_surf, &qh, ());
    let _toplevel = xdg_surf.get_toplevel(&qh, ());
    wl_surf.commit();
    client.roundtrip(&mut comp);

    // Frame 1: solid red window -> allocates cache and renders full age=0 damage.
    let (_pool1, buf1) = create_shm_buffer_fn(&shm, &qh, 300, 200, |_, _| [220, 10, 10, 255]);
    wl_surf.attach(Some(&buf1), 0, 0);
    wl_surf.damage_buffer(0, 0, 300, 200);
    wl_surf.commit();
    client.roundtrip(&mut comp);

    let mut cursor_cache = CursorThemeCache::with_fallback_only(24);
    let mut cache: Option<render::MirrorRenderCache> = None;
    let img1 = render_mirror_output_to_rgba_cached(
        &mut renderer,
        &mut comp,
        source_mid,
        (300, 200),
        &mut cursor_cache,
        &mut cache,
    );
    assert_rgb_near(img1.pixel(150, 100), [220, 10, 10], 3, "frame 1 red");
    let first_entry = cache.as_ref().expect("mirror cache must be populated");
    assert!(first_entry.is_gles_texture());
    assert!(first_entry.has_rendered());
    assert!(
        first_entry.last_render_had_damage(),
        "initial age=0 mirror render must report damage"
    );
    let initial_tex_id = first_entry.gles_tex_id().expect("GlesTexture tex_id");
    assert_eq!(first_entry.source_phys(), Size::from((300, 200)));

    // Frame 2: no scene changes -> reuses exact same GlesTexture with age=1 and zero damage.
    let img2 = render_mirror_output_to_rgba_cached(
        &mut renderer,
        &mut comp,
        source_mid,
        (300, 200),
        &mut cursor_cache,
        &mut cache,
    );
    assert_rgb_near(
        img2.pixel(150, 100),
        [220, 10, 10],
        3,
        "frame 2 preserves red",
    );
    let second_entry = cache.as_ref().expect("mirror cache must remain populated");
    assert_eq!(
        second_entry.gles_tex_id(),
        Some(initial_tex_id),
        "persistent mirror cache must reuse the same GlesTexture across unchanged frames"
    );
    assert!(
        !second_entry.last_render_had_damage(),
        "unchanged age=1 mirror render must report zero damage"
    );

    // Frame 3: client commits a blue buffer -> reuses same GlesTexture with age=1 incremental damage.
    let (_pool2, buf2) = create_shm_buffer_fn(&shm, &qh, 300, 200, |_, _| [10, 10, 220, 255]);
    wl_surf.attach(Some(&buf2), 0, 0);
    wl_surf.damage_buffer(0, 0, 300, 200);
    wl_surf.commit();
    client.roundtrip(&mut comp);

    let img3 = render_mirror_output_to_rgba_cached(
        &mut renderer,
        &mut comp,
        source_mid,
        (300, 200),
        &mut cursor_cache,
        &mut cache,
    );
    assert_rgb_near(
        img3.pixel(150, 100),
        [10, 10, 220],
        3,
        "frame 3 updates to blue",
    );
    let third_entry = cache.as_ref().expect("mirror cache must remain populated");
    assert_eq!(
        third_entry.gles_tex_id(),
        Some(initial_tex_id),
        "persistent mirror cache must reuse the same GlesTexture on damaged frames"
    );
    assert!(
        third_entry.last_render_had_damage(),
        "client commit must produce incremental damage in mirror cache"
    );

    // Source resize (300x200 -> 320x240): cache must invalidate and reallocate for the new size.
    comp.state_mut().update_output_geometry(
        source_mid,
        (320, 240),
        60_000,
        1.0,
        (0, 0),
        Transform::Normal,
    );
    let (_pool3, buf3) = create_shm_buffer_fn(&shm, &qh, 320, 240, |_, _| [10, 200, 10, 255]);
    wl_surf.attach(Some(&buf3), 0, 0);
    wl_surf.damage_buffer(0, 0, 320, 240);
    wl_surf.commit();
    client.roundtrip(&mut comp);

    let img_resized = render_mirror_output_to_rgba_cached(
        &mut renderer,
        &mut comp,
        source_mid,
        (320, 240),
        &mut cursor_cache,
        &mut cache,
    );
    assert_rgb_near(
        img_resized.pixel(160, 120),
        [10, 200, 10],
        3,
        "resized mirror must display green window",
    );
    let resized_entry = cache
        .as_ref()
        .expect("mirror cache must reallocate after resize");
    assert_eq!(resized_entry.source_phys(), Size::from((320, 240)));
    assert!(
        resized_entry.last_render_had_damage(),
        "reallocated cache must perform a full age=0 render with damage"
    );

    // Session-lock transition without lock surface -> drops cache immediately and clears to black.
    let mut locker = TestClient::connect(&mut comp);
    let lock_mgr = locker.data.session_lock_manager.clone().unwrap();
    let locker_qh = locker.queue.handle();
    let lock = lock_mgr.lock(&locker_qh, ());
    locker.roundtrip(&mut comp);
    assert!(locker.data.lock_locked);

    let img_locked_blank = render_mirror_output_to_rgba_cached(
        &mut renderer,
        &mut comp,
        source_mid,
        (320, 240),
        &mut cursor_cache,
        &mut cache,
    );
    assert!(
        cache.is_none(),
        "mirror cache must be dropped when session-locked without a lock surface"
    );
    assert_rgb_near(
        img_locked_blank.pixel(160, 120),
        [0, 0, 0],
        1,
        "locked mirror without lock surface must be opaque black",
    );

    // Unlocking restores desktop rendering with a fresh cache entry.
    lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);
    let img_unlocked = render_mirror_output_to_rgba_cached(
        &mut renderer,
        &mut comp,
        source_mid,
        (320, 240),
        &mut cursor_cache,
        &mut cache,
    );
    assert_rgb_near(
        img_unlocked.pixel(160, 120),
        [10, 200, 10],
        3,
        "unlocked mirror must restore green desktop window",
    );
    assert!(
        cache
            .as_ref()
            .is_some_and(render::MirrorRenderCache::last_render_had_damage),
        "first frame after unlock must perform fresh age=0 render"
    );
}

#[test]
fn per_window_border_override_renders_in_tiled_and_monocle_layouts() {
    use leaf_core::{
        CoreAction, FocusDirection, LayoutSelection, RuleAction, RuleMatcher, WindowBorder,
        WindowRule,
    };

    let mut renderer = create_offscreen_renderer();
    let mut cfg = Config::default();
    cfg.general.background = Color::from_rgba(0, 0, 0, 255);
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_borders = true;
    cfg.general.smart_gaps = true;
    cfg.theme.border_width = 4;
    cfg.theme.focused_border = Color::from_rgba(255, 255, 0, 255); // Yellow
    cfg.theme.unfocused_border = Color::from_rgba(0, 255, 255, 255); // Cyan

    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (400, 200), 1.0, (0, 0));
    let mut client = TestClient::connect(&mut comp);

    // Window 1: explicit border = Pixel(10) (overrides smart_borders and global border_width=4).
    comp.state_mut()
        .apply_core_action(CoreAction::AddOneShotRule {
            rule: WindowRule {
                matcher: RuleMatcher::default(),
                action: RuleAction {
                    border: Some(WindowBorder::Pixel(10)),
                    ..Default::default()
                },
                one_shot: true,
            },
        })
        .unwrap();
    let _w1 = client.map_solid_window(&mut comp, [20, 40, 220, 255]); // Blue

    // Window 2: explicit border = None (0px border).
    comp.state_mut()
        .apply_core_action(CoreAction::AddOneShotRule {
            rule: WindowRule {
                matcher: RuleMatcher::default(),
                action: RuleAction {
                    border: Some(WindowBorder::None),
                    ..Default::default()
                },
                one_shot: true,
            },
        })
        .unwrap();
    let _w2 = client.map_solid_window(&mut comp, [220, 40, 20, 255]); // Red

    // Tiled layout (400x200 split horizontally into [0..200) blue w1 and [200..400) red w2):
    // w2 is focused with border 0 -> pixel (200, 100) must be red (no border).
    // w1 is unfocused with border 10 -> pixel (5, 100) must be cyan border, pixel (15, 100) must be blue content.
    let tiled_img = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        tiled_img.pixel(5, 100),
        [0, 255, 255],
        2,
        "w1 custom 10px unfocused border at x=5 must be cyan",
    );
    assert_rgb_near(
        tiled_img.pixel(15, 100),
        [20, 40, 220],
        2,
        "w1 content inside 10px border at x=15 must be blue",
    );
    assert_rgb_near(
        tiled_img.pixel(200, 100),
        [220, 40, 20],
        2,
        "w2 border=none must render red content right at x=200 with zero border pixels",
    );

    // Switch to Monocle layout:
    // Focused window is w2 (border = None) -> pixel (2, 100) must be red (0px border).
    comp.state_mut()
        .apply_core_action(CoreAction::SetLayout {
            selection: LayoutSelection::Monocle,
        })
        .unwrap();
    client.roundtrip(&mut comp);
    let monocle_none_img = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        monocle_none_img.pixel(2, 100),
        [220, 40, 20],
        2,
        "monocle window with border=none must render red right at edge x=2",
    );

    // Focus w1 in Monocle (border = Pixel(10), overriding smart_borders=true!):
    // Re-attach buffer for w1 at its new monocle content size (380x180) so it fills the monocle slot.
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: FocusDirection::Prev,
        })
        .unwrap();
    client.roundtrip(&mut comp);
    let (pool, buf) = client.create_shm_buffer_fn(380, 180, |_, _| [20, 40, 220, 255]);
    _w1.surface.attach(Some(&buf), 0, 0);
    _w1.surface.damage_buffer(0, 0, 380, 180);
    _w1.surface.commit();
    client.roundtrip(&mut comp);
    let _keep = (pool, buf);

    let monocle_thick_img = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        monocle_thick_img.pixel(5, 100),
        [255, 255, 0],
        2,
        "monocle window with border=Pixel(10) must render 10px yellow focused border at x=5",
    );
    assert_rgb_near(
        monocle_thick_img.pixel(15, 100),
        [20, 40, 220],
        2,
        "monocle window with border=Pixel(10) must render blue content inside border at x=15",
    );
}

#[test]
fn cursor_auto_hidden_renders_zero_cursor_pixels_and_unhides_cleanly() {
    let mut renderer = create_offscreen_renderer();
    let mut cfg = Config::default();
    cfg.general.background = Color::from_rgba(0, 120, 200, 255);
    cfg.cursor.hide_when_typing = true;

    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((40.0, 30.0)),
        InputTime::from_millis(1),
    );
    comp.state_mut().cursor_status = CursorImageStatus::Named(CursorIcon::Default);
    assert!(!comp.state().cursor_auto_hidden);

    // 1. Visible cursor renders dark outline at tip (40, 30) and white interior at (42, 35).
    let img_visible =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, mid, &mut cursor_cache);
    assert_rgb_near(
        img_visible.pixel(40, 30),
        [0, 0, 0],
        2,
        "visible cursor tip outline must render black at (40, 30)",
    );

    // 2. Enable compositor-level cursor_auto_hidden while cursor_status remains Named(Default).
    comp.state_mut().set_cursor_auto_hidden(true);
    assert!(comp.state().cursor_auto_hidden);
    assert!(matches!(
        comp.state().cursor_status,
        CursorImageStatus::Named(CursorIcon::Default)
    ));
    assert!(matches!(
        comp.state().effective_cursor_status(),
        CursorImageStatus::Hidden
    ));

    let img_hidden =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, mid, &mut cursor_cache);
    for y in 28..48 {
        for x in 38..56 {
            assert_rgb_near(
                img_hidden.pixel(x, y),
                [0, 120, 200],
                1,
                &format!("auto-hidden cursor must render zero cursor pixels at ({x}, {y})"),
            );
        }
    }

    // 3. Pointer motion unhides and restores the Named(Default) cursor immediately.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((40.0, 30.0)),
        InputTime::from_millis(2),
    );
    assert!(!comp.state().cursor_auto_hidden);
    let img_restored =
        render_output_with_cursor_to_rgba(&mut renderer, &mut comp, mid, &mut cursor_cache);
    assert_rgb_near(
        img_restored.pixel(40, 30),
        [0, 0, 0],
        2,
        "unhidden cursor tip outline must render black again at (40, 30)",
    );
}

#[test]
fn window_surface_elements_carry_scanout_candidate_kind() {
    use leaf::render::LeafRenderElement;
    use smithay::backend::renderer::element::{Element, Kind};

    let mut renderer = create_offscreen_renderer();
    let mut cfg = Config::default();
    cfg.theme.border_width = 4;
    cfg.general.smart_borders = false;

    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (400, 300), 1.0, (0, 0));
    let mut client = TestClient::connect(&mut comp);
    let _win = client.map_solid_window(&mut comp, [40, 120, 220, 255]);

    let layout = comp.state().cached_layout(mid);
    let elements =
        render::assemble_output_elements(&mut renderer, comp.state_mut(), mid, layout.as_deref());

    let mut surface_count = 0usize;
    let mut solid_count = 0usize;
    for elem in &elements {
        match elem {
            LeafRenderElement::CroppedSurface(_) => {
                surface_count += 1;
                assert_eq!(
                    elem.kind(),
                    Kind::ScanoutCandidate,
                    "window surface elements must carry Kind::ScanoutCandidate for DRM overlay scanout"
                );
            }
            LeafRenderElement::Solid(_) => {
                solid_count += 1;
                assert_eq!(
                    elem.kind(),
                    Kind::Unspecified,
                    "solid border/decoration elements must remain Kind::Unspecified"
                );
            }
            _ => {}
        }
    }
    assert!(
        surface_count > 0,
        "expected at least one window surface element"
    );
    assert!(
        solid_count > 0,
        "expected at least one solid border element"
    );
}

#[test]
fn mirror_render_cache_preserves_element_id_and_tracks_mirror_damage() {
    use smithay::backend::renderer::element::Element;

    let mut renderer = create_offscreen_renderer();
    let mut cfg = Config::default();
    cfg.general.background = Color::from_rgba(0, 0, 0, 255);
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let source_mid = comp.add_output("DP-1", (320, 240), 1.0, (0, 0));
    let mut client = TestClient::connect(&mut comp);
    let win = client.map_solid_window(&mut comp, [220, 20, 20, 255]);
    let shm = client.data.shm.clone().expect("wl_shm");
    let qh = client.qh.clone();

    let mut cursor_cache = CursorThemeCache::with_fallback_only(24);
    let mut cache: Option<render::MirrorRenderCache> = None;
    let mut mirror_tracker = OutputDamageTracker::new((320, 240), 1.0, Transform::Normal);
    let mirror_phys = Size::from((320, 240));

    // Frame 1: initial mirror render produces a stable Id and non-empty mirror damage.
    let elems1 = render::assemble_mirror_output_elements(
        &mut renderer,
        comp.state_mut(),
        source_mid,
        mirror_phys,
        &mut cursor_cache,
        &mut cache,
    );
    assert_eq!(elems1.len(), 1);
    let id1 = elems1[0].id().clone();
    let commit1 = cache.as_ref().expect("cache populated").commit_counter();
    assert_eq!(
        cache.as_ref().expect("cache populated").element_id(),
        id1,
        "mirror element Id must match MirrorRenderCache::element_id()"
    );
    let (dmg1, _) = mirror_tracker
        .damage_output(0, &elems1)
        .expect("mirror damage_output frame 1");
    assert!(
        dmg1.as_ref().is_some_and(|rects| !rects.is_empty()),
        "initial mirror frame must report non-empty damage"
    );

    // Frame 2: source unchanged -> same Id, unchanged CommitCounter, zero mirror damage.
    let elems2 = render::assemble_mirror_output_elements(
        &mut renderer,
        comp.state_mut(),
        source_mid,
        mirror_phys,
        &mut cursor_cache,
        &mut cache,
    );
    assert_eq!(elems2.len(), 1);
    assert_eq!(
        elems2[0].id(),
        &id1,
        "unchanged mirror frame must preserve the same element Id"
    );
    let entry2 = cache.as_ref().expect("cache populated");
    assert_eq!(
        entry2.commit_counter(),
        commit1,
        "unchanged mirror frame must not advance damage_bag CommitCounter"
    );
    assert!(!entry2.last_render_had_damage());
    let (dmg2, _) = mirror_tracker
        .damage_output(1, &elems2)
        .expect("mirror damage_output frame 2");
    assert!(
        dmg2.is_none(),
        "unchanged mirror frame must report zero damage to mirror OutputDamageTracker"
    );

    // Frame 3: source commits a green buffer -> same Id, CommitCounter advances, non-empty mirror damage.
    let (_pool2, buf2) = create_shm_buffer_fn(&shm, &qh, 320, 240, |_, _| [20, 210, 20, 255]);
    win.surface.attach(Some(&buf2), 0, 0);
    win.surface.damage_buffer(0, 0, 320, 240);
    win.surface.commit();
    client.roundtrip(&mut comp);

    let elems3 = render::assemble_mirror_output_elements(
        &mut renderer,
        comp.state_mut(),
        source_mid,
        mirror_phys,
        &mut cursor_cache,
        &mut cache,
    );
    assert_eq!(elems3.len(), 1);
    assert_eq!(
        elems3[0].id(),
        &id1,
        "damaged mirror frame must preserve the same element Id"
    );
    let entry3 = cache.as_ref().expect("cache populated");
    assert_ne!(
        entry3.commit_counter(),
        commit1,
        "damaged mirror frame must advance damage_bag CommitCounter"
    );
    assert!(entry3.last_render_had_damage());
    let (dmg3, _) = mirror_tracker
        .damage_output(1, &elems3)
        .expect("mirror damage_output frame 3");
    assert!(
        dmg3.as_ref().is_some_and(|rects| !rects.is_empty()),
        "damaged mirror frame must report non-empty damage to mirror OutputDamageTracker"
    );
}

#[test]
fn screencopy_clear_color_change_invalidates_age_and_session_lock_evicts_cache() {
    let mut renderer = create_offscreen_renderer();
    let mut cfg = Config::default();
    cfg.general.background = Color::from_rgba(20, 80, 220, 255); // Blue
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (200, 150), 1.0, (0, 0));

    let mut capture_client = TestClient::connect(&mut comp);
    let mut lock_client = TestClient::connect(&mut comp);
    let sc_mgr = capture_client
        .data
        .screencopy_manager
        .clone()
        .expect("zwlr_screencopy_manager_v1");
    let wl_out = capture_client.data.outputs[0].clone();
    let mut cursor_cache = CursorThemeCache::with_fallback_only(24);

    // Capture 1: blue background -> populates cached renderbuffer.
    let frame1 = sc_mgr.capture_output(0, &wl_out, &capture_client.qh, ());
    capture_client.roundtrip(&mut comp);
    assert!(capture_client.data.screencopy.buffer_done);
    let (_, w1, h1, _) = capture_client.data.screencopy.buffers[0];
    let (mut file1, _pool1, buf1) =
        create_readable_shm_buffer(&capture_client, w1, h1, wl_shm::Format::Xbgr8888);
    frame1.copy(&buf1);
    capture_client.roundtrip(&mut comp);

    screencopy::process_pending_screencopies(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        mid,
        Duration::from_millis(20),
        false,
    );
    capture_client.roundtrip(&mut comp);
    assert!(capture_client.data.screencopy.ready && !capture_client.data.screencopy.failed);
    assert_eq!(
        comp.state().screencopy_manager_state.cached_target_count(),
        1
    );

    file1.seek(SeekFrom::Start(0)).unwrap();
    let mut raw1 = vec![0u8; (w1 * h1 * 4) as usize];
    file1.read_exact(&mut raw1).unwrap();
    let img1 = RgbaImage {
        width: w1,
        height: h1,
        rgba: raw1,
    };
    assert_rgb_near(
        img1.pixel(100, 75),
        [20, 80, 220],
        2,
        "initial screencopy must capture blue background",
    );

    // Change background clear_color without changing scene elements -> cached target must
    // invalidate age (age = 0) and render the new green clear color instead of stale blue pixels.
    comp.state_mut().config.general.background = Color::from_rgba(30, 210, 40, 255); // Green

    capture_client.data.screencopy = ScreencopyFrameEvents::default();
    let frame2 = sc_mgr.capture_output(0, &wl_out, &capture_client.qh, ());
    capture_client.roundtrip(&mut comp);
    assert!(capture_client.data.screencopy.buffer_done);
    let (_, w2, h2, _) = capture_client.data.screencopy.buffers[0];
    let (mut file2, _pool2, buf2) =
        create_readable_shm_buffer(&capture_client, w2, h2, wl_shm::Format::Xbgr8888);
    frame2.copy(&buf2);
    capture_client.roundtrip(&mut comp);

    screencopy::process_pending_screencopies(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        mid,
        Duration::from_millis(40),
        false,
    );
    capture_client.roundtrip(&mut comp);
    assert!(capture_client.data.screencopy.ready && !capture_client.data.screencopy.failed);
    assert_eq!(
        comp.state().screencopy_manager_state.cached_target_count(),
        1
    );

    file2.seek(SeekFrom::Start(0)).unwrap();
    let mut raw2 = vec![0u8; (w2 * h2 * 4) as usize];
    file2.read_exact(&mut raw2).unwrap();
    let img2 = RgbaImage {
        width: w2,
        height: h2,
        rgba: raw2,
    };
    assert_rgb_near(
        img2.pixel(100, 75),
        [30, 210, 40],
        2,
        "clear_color change must invalidate cached screencopy age and render exact green pixels",
    );

    // Locking the session must immediately evict cached unlocked screencopy renderbuffers.
    let lock_mgr = lock_client
        .data
        .session_lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let lock = lock_mgr.lock(&lock_client.qh, ());
    lock_client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());
    assert_eq!(
        comp.state().screencopy_manager_state.cached_target_count(),
        0,
        "SessionLockHandler::lock must evict all cached screencopy renderbuffers"
    );
    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
}

#[test]
fn hud_z_order_borders_in_passthrough_and_layout_mode_and_session_lock() {
    let mut renderer = create_offscreen_renderer();

    let mut config = Config::default();
    config.general.background = Color::from_rgba(0, 0, 0, 255);
    config.general.inner_gap = 0;
    config.general.outer_gap = 0;
    config.general.smart_gaps = false;
    config.general.smart_borders = false;
    config.general.default_floating_size = leaf_core::Size::new(100, 60);
    config.theme.border_width = 4;
    config.theme.focused_border = Color::from_rgba(0, 255, 0, 255); // pure green
    config.theme.unfocused_border = Color::from_rgba(255, 0, 0, 255); // pure red
    config.theme.mode_layout_border = Color::from_rgba(255, 165, 0, 255); // orange
    config.theme.mode_unfocused_border = Color::from_rgba(80, 80, 80, 255); // gray
    config.theme.hud_border = Color::from_rgba(0, 200, 255, 255); // bright cyan
    config.theme.hud_focused_border = Color::from_rgba(255, 0, 255, 255); // magenta

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (200, 120), 1.0, (0, 0));

    // 1. Map tiled window W1 (blue), workspace floating window W2 (green-ish),
    //    HUD window W3 (yellow), and Ring window W4 (white).
    let mut c1 = TestClient::connect(&mut comp);
    let mut w1 = c1.map_solid_window(&mut comp, [0, 0, 255, 255]); // blue (tiled)
    let wid1 = comp.state().core.derived_focused_window().unwrap();

    let mut c2 = TestClient::connect(&mut comp);
    let mut w2 = c2.map_solid_window(&mut comp, [0, 180, 0, 255]); // green (workspace float)
    let wid2 = comp.state().core.derived_focused_window().unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating {
            target: Some(leaf_core::NodeSelector::Window(wid2)),
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: wid2,
            rect: leaf_core::Rect::new(20, 20, 120, 80),
        })
        .unwrap();

    let mut c3 = TestClient::connect(&mut comp);
    let mut w3 = c3.map_solid_window(&mut comp, [255, 255, 0, 255]); // yellow (HUD)
    let wid3 = comp.state().core.derived_focused_window().unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::HudToggleWindow {
            target: Some(leaf_core::NodeSelector::Window(wid3)),
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: wid3,
            rect: leaf_core::Rect::new(50, 30, 100, 60),
        })
        .unwrap();

    // Focus workspace float W2 so HUD is unfocused before mapping W4.
    comp.state_mut()
        .apply_core_event(leaf_core::CoreEvent::PointerFocusWindow { window_id: wid2 });
    assert_eq!(comp.state().core.hud_focused, None);

    let mut c4 = TestClient::connect(&mut comp);
    let mut w4 = c4.map_solid_window(&mut comp, [255, 255, 255, 255]); // white (Ring)
    let wid4 = comp
        .state()
        .core
        .windows
        .keys()
        .find(|&id| id != wid1 && id != wid2 && id != wid3)
        .expect("w4 must exist");
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggleWindow {
            target: Some(leaf_core::NodeSelector::Window(wid4)),
        })
        .unwrap();

    // Reattach solid buffers at configured sizes for all 4 windows.
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    c3.roundtrip(&mut comp);
    c4.roundtrip(&mut comp);
    let cfg1 = c1.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        cfg1.width,
        cfg1.height,
        [0, 0, 255, 255],
    );
    let cfg2 = c2.data.last_configure.clone();
    c2.reattach_solid(
        &mut comp,
        &mut w2,
        cfg2.width,
        cfg2.height,
        [0, 180, 0, 255],
    );
    let cfg3 = c3.data.last_configure.clone();
    c3.reattach_solid(
        &mut comp,
        &mut w3,
        cfg3.width,
        cfg3.height,
        [255, 255, 0, 255],
    );

    // 2. HUD renders ABOVE workspace floating (at overlapping center (100, 60)),
    //    with unfocused `hud_border` (cyan) while workspace float W2 is focused (green border).
    assert!(comp.state().core.hud_visible);
    assert_eq!(comp.state().core.hud_focused, None);
    let img_hud_unfocused = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_hud_unfocused.pixel(100, 60),
        [255, 255, 0],
        2,
        "HUD window (yellow) must render above workspace floating window (green)",
    );
    assert_rgb_near(
        img_hud_unfocused.pixel(30, 60),
        [0, 180, 0],
        2,
        "workspace floating window (green) must remain visible outside HUD rect",
    );
    // HUD top border at (100, 31) must be `hud_border` (cyan) in Passthrough mode.
    assert_rgb_near(
        img_hud_unfocused.pixel(100, 31),
        [0, 200, 255],
        2,
        "unfocused HUD window must render hud_border (cyan) in Passthrough mode",
    );

    // 3. Focus HUD window W3 -> HUD border switches to `hud_focused_border` (magenta),
    //    and underlying workspace floating window W2 loses its focused border (switches to red).
    comp.state_mut()
        .apply_core_event(leaf_core::CoreEvent::PointerFocusWindow { window_id: wid3 });
    assert_eq!(comp.state().core.hud_focused, Some(wid3));
    let img_hud_focused = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_hud_focused.pixel(100, 31),
        [255, 0, 255],
        2,
        "focused HUD window must render hud_focused_border (magenta) in Passthrough mode",
    );
    // W2 border at (21, 21) must be unfocused_border (red), not focused_border (green).
    assert_rgb_near(
        img_hud_focused.pixel(21, 21),
        [255, 0, 0],
        2,
        "workspace floating window must lose focused border while HUD window is focused",
    );

    // 4. Enter Layout mode -> HUD MUST keep its distinct `hud_focused_border` (magenta),
    //    and when unfocused in Layout mode MUST keep `hud_border` (cyan), never mode_unfocused_border.
    comp.state_mut().set_keybind_mode("layout".to_string());
    let img_layout_focused = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_layout_focused.pixel(100, 31),
        [255, 0, 255],
        2,
        "focused HUD window must keep hud_focused_border (magenta) in Layout mode",
    );

    comp.state_mut()
        .apply_core_event(leaf_core::CoreEvent::PointerFocusWindow { window_id: wid2 });
    assert_eq!(comp.state().core.hud_focused, None);
    let img_layout_unfocused = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_layout_unfocused.pixel(100, 31),
        [0, 200, 255],
        2,
        "unfocused HUD window must keep hud_border (cyan) in Layout mode",
    );
    comp.state_mut().set_keybind_mode("default".to_string());

    // 5. Toggle Ring visible -> Ring (white) renders ABOVE HUD (yellow).
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggle)
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: wid4,
            rect: leaf_core::Rect::new(70, 40, 60, 40),
        })
        .unwrap();
    c4.roundtrip(&mut comp);
    let cfg4 = c4.data.last_configure.clone();
    c4.reattach_solid(
        &mut comp,
        &mut w4,
        cfg4.width,
        cfg4.height,
        [255, 255, 255, 255],
    );
    let img_ring_above_hud = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_ring_above_hud.pixel(100, 60),
        [255, 255, 255],
        2,
        "Ring window (white) must render above HUD window (yellow)",
    );
    assert_rgb_near(
        img_ring_above_hud.pixel(58, 60),
        [255, 255, 0],
        2,
        "HUD window (yellow) must remain visible outside Ring rect",
    );

    // Hide Ring again.
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggle)
        .unwrap();

    // 6. Fullscreen tiled window W1 -> Fullscreen (blue) renders ABOVE HUD (yellow).
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen {
            target: Some(leaf_core::NodeSelector::Window(wid1)),
        })
        .unwrap();
    c1.roundtrip(&mut comp);
    let cfg1_fs = c1.data.last_configure.clone();
    c1.reattach_solid(
        &mut comp,
        &mut w1,
        cfg1_fs.width,
        cfg1_fs.height,
        [0, 0, 255, 255],
    );
    let img_fs_above_hud = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_fs_above_hud.pixel(100, 60),
        [0, 0, 255],
        2,
        "workspace fullscreen window (blue) must occlude HUD window (yellow)",
    );

    // Exit fullscreen so HUD is visible again, then lock the session -> HUD must be completely hidden (opaque black).
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen {
            target: Some(leaf_core::NodeSelector::Window(wid1)),
        })
        .unwrap();
    let mut lock_client = TestClient::connect(&mut comp);
    let lock_mgr = lock_client
        .data
        .session_lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let lock = lock_mgr.lock(&lock_client.qh, ());
    lock_client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());

    let img_locked = render_output_to_rgba(&mut renderer, &mut comp, mid);
    assert_rgb_near(
        img_locked.pixel(100, 60),
        [0, 0, 0],
        2,
        "session lock must completely hide HUD surfaces (opaque black)",
    );

    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
}
