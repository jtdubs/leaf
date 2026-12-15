//! Headless Wayland protocol integration tests for virtual input:
//! `zwp_virtual_keyboard_v1` and `zwlr_virtual_pointer_v1`.

mod common;

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};

use common::{create_shm_buffer, roundtrip_client, unique_temp_path};
use leaf::HeadlessCompositor;
use leaf::input::keybinds;
use leaf::input::pointer::BTN_LEFT;
use leaf_config::Config;
use smithay::backend::input::{InputTime, KeyState};
use smithay::input::keyboard::{Keycode, xkb};
use smithay::wayland::input_method::InputMethodSeat;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, KeymapFormat, WlKeyboard};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::WlShm;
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
use wayland_protocols::wp::security_context::v1::client::wp_security_context_manager_v1::WpSecurityContextManagerV1;
use wayland_protocols::wp::security_context::v1::client::wp_security_context_v1::WpSecurityContextV1;
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_keyboard_grab_v2::{
    self, ZwpInputMethodKeyboardGrabV2,
};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_manager_v2::ZwpInputMethodManagerV2;
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::{
    self, ZwpInputMethodV2,
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

#[derive(Default)]
struct VirtualInputClientData {
    globals: HashSet<String>,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    outputs: Vec<(WlOutput, Option<String>)>,
    session_lock_manager: Option<ExtSessionLockManagerV1>,
    security_context_manager: Option<WpSecurityContextManagerV1>,
    input_method_manager: Option<ZwpInputMethodManagerV2>,
    virtual_keyboard_manager: Option<ZwpVirtualKeyboardManagerV1>,
    virtual_pointer_manager: Option<ZwlrVirtualPointerManagerV1>,

    configure_serial: Option<u32>,
    lock_locked: bool,
    lock_surface_configure_serial: Option<u32>,

    // Keyboard events received on `wl_keyboard`
    keymap_events: usize,
    key_events: Vec<(u32, wl_keyboard::KeyState)>,
    modifier_events: Vec<(u32, u32, u32, u32)>,

    // IME keyboard grab events
    ime_grab_keys: Vec<(u32, wl_keyboard::KeyState)>,
    ime_grab_modifiers: Vec<(u32, u32, u32, u32)>,

    // Pointer events received on `wl_pointer`
    pointer_enter_count: usize,
    pointer_motions: Vec<(f64, f64)>,
    pointer_buttons: Vec<(u32, wl_pointer::ButtonState)>,
    pointer_axes: Vec<(wl_pointer::Axis, f64)>,
    pointer_axis_sources: Vec<wl_pointer::AxisSource>,
    pointer_frames: usize,
}

delegate_noop!(VirtualInputClientData: ignore WlCompositor);
delegate_noop!(VirtualInputClientData: ignore WlSurface);
delegate_noop!(VirtualInputClientData: ignore WlShm);
delegate_noop!(VirtualInputClientData: ignore WlShmPool);
delegate_noop!(VirtualInputClientData: ignore WlBuffer);
delegate_noop!(VirtualInputClientData: ignore ExtSessionLockManagerV1);
delegate_noop!(VirtualInputClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(VirtualInputClientData: ignore WpSecurityContextV1);
delegate_noop!(VirtualInputClientData: ignore ZwpInputMethodManagerV2);
delegate_noop!(VirtualInputClientData: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(VirtualInputClientData: ignore ZwpVirtualKeyboardV1);
delegate_noop!(VirtualInputClientData: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(VirtualInputClientData: ignore ZwlrVirtualPointerV1);

impl Dispatch<WlRegistry, ()> for VirtualInputClientData {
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
            state.globals.insert(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "wl_output" => {
                    let idx = state.outputs.len();
                    let output = registry.bind(name, version.min(4), qh, idx);
                    state.outputs.push((output, None));
                }
                "ext_session_lock_manager_v1" => {
                    state.session_lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_security_context_manager_v1" => {
                    state.security_context_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_input_method_manager_v2" => {
                    state.input_method_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_virtual_keyboard_manager_v1" => {
                    state.virtual_keyboard_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwlr_virtual_pointer_manager_v1" => {
                    state.virtual_pointer_manager =
                        Some(registry.bind(name, version.min(2), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlOutput, usize> for VirtualInputClientData {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(entry) = state.outputs.get_mut(idx)
        {
            entry.1 = Some(name);
        }
    }
}

impl Dispatch<WlSeat, ()> for VirtualInputClientData {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for VirtualInputClientData {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { .. } => {
                state.keymap_events += 1;
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                state.key_events.push((key, key_state));
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state
                    .modifier_events
                    .push((mods_depressed, mods_latched, mods_locked, group));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for VirtualInputClientData {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_enter_count += 1;
                state.pointer_motions.push((surface_x, surface_y));
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_motions.push((surface_x, surface_y));
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(button_state),
                ..
            } => {
                state.pointer_buttons.push((button, button_state));
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                state.pointer_axes.push((axis, value));
            }
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(source),
            } => {
                state.pointer_axis_sources.push(source);
            }
            wl_pointer::Event::Frame => {
                state.pointer_frames += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for VirtualInputClientData {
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

impl Dispatch<XdgSurface, ()> for VirtualInputClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            state.configure_serial = Some(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for VirtualInputClientData {
    fn event(
        _: &mut Self,
        _: &XdgToplevel,
        _: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtSessionLockV1, ()> for VirtualInputClientData {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_v1::Event::Locked = event {
            state.lock_locked = true;
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for VirtualInputClientData {
    fn event(
        state: &mut Self,
        lock_surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure { serial, .. } = event {
            lock_surface.ack_configure(serial);
            state.lock_surface_configure_serial = Some(serial);
        }
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for VirtualInputClientData {
    fn event(
        _: &mut Self,
        _: &ZwpInputMethodV2,
        _: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpInputMethodKeyboardGrabV2, ()> for VirtualInputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodKeyboardGrabV2,
        event: zwp_input_method_keyboard_grab_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_keyboard_grab_v2::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                state.ime_grab_keys.push((key, key_state));
            }
            zwp_input_method_keyboard_grab_v2::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state
                    .ime_grab_modifiers
                    .push((mods_depressed, mods_latched, mods_locked, group));
            }
            _ => {}
        }
    }
}

struct ClientHarness {
    conn: Connection,
    queue: EventQueue<VirtualInputClientData>,
    data: VirtualInputClientData,
}

impl ClientHarness {
    fn connect(comp: &mut HeadlessCompositor) -> Self {
        let stream = comp.connect_client().expect("connect_client failed");
        Self::from_stream(stream, comp)
    }

    fn from_stream(stream: UnixStream, comp: &mut HeadlessCompositor) -> Self {
        let conn = Connection::from_socket(stream).expect("Connection::from_socket failed");
        let queue = conn.new_event_queue::<VirtualInputClientData>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            data: VirtualInputClientData::default(),
        };
        client.roundtrip(comp);
        // Second roundtrip completes wl_seat capabilities -> wl_keyboard/wl_pointer binding.
        client.roundtrip(comp);
        client
    }

    fn qh(&self) -> QueueHandle<VirtualInputClientData> {
        self.queue.handle()
    }

    fn roundtrip(&mut self, comp: &mut HeadlessCompositor) {
        roundtrip_client(&self.conn, &mut self.queue, &mut self.data, comp, 4);
    }

    fn map_toplevel(
        &mut self,
        comp: &mut HeadlessCompositor,
        width: i32,
        height: i32,
    ) -> (WlSurface, XdgSurface, XdgToplevel, WlShmPool, WlBuffer) {
        let qh = self.qh();
        let surface = self
            .data
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let xdg_surface = self
            .data
            .wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        self.roundtrip(comp);
        assert!(
            self.data.configure_serial.is_some(),
            "toplevel should receive initial configure"
        );
        let (pool, buffer) = create_shm_buffer(self.data.shm.as_ref().unwrap(), &qh, width, height);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        self.roundtrip(comp);
        (surface, xdg_surface, toplevel, pool, buffer)
    }

    fn output_by_name(&self, name: &str) -> WlOutput {
        self.data
            .outputs
            .iter()
            .find(|(_, n)| n.as_deref() == Some(name))
            .map(|(o, _)| o.clone())
            .unwrap_or_else(|| panic!("expected wl_output named '{name}'"))
    }
}

/// Write a temporary file containing `bytes`, unlink it immediately, and return the open file.
fn temp_mem_file(prefix: &str, bytes: &[u8]) -> std::fs::File {
    let path = unique_temp_path(prefix, "xkb");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .expect("create temp keymap file");
    file.write_all(bytes).expect("write keymap bytes");
    file.flush().expect("flush keymap file");
    let _ = fs::remove_file(&path);
    file
}

#[test]
fn virtual_keyboard_no_keymap_typing_modifiers_keybinds_and_cleanup() {
    let config = leaf_config::parse_and_validate(
        "test.kdl",
        r#"
        binds {
            Mod4+1 { workspace "1"; }
            Mod4+2 { workspace "2"; }
        }
        "#,
    )
    .expect("parse test keybind config");
    let mut comp = HeadlessCompositor::new(config);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut target = ClientHarness::connect(&mut comp);
    let _win = target.map_toplevel(&mut comp, 800, 600);
    target.data.key_events.clear();
    target.data.modifier_events.clear();

    let mut vk_client = ClientHarness::connect(&mut comp);
    let vk_mgr = vk_client
        .data
        .virtual_keyboard_manager
        .clone()
        .expect("zwp_virtual_keyboard_manager_v1 must be advertised");
    let seat = vk_client.data.seat.clone().unwrap();
    let vkbd = vk_mgr.create_virtual_keyboard(&seat, &vk_client.qh(), ());

    // Use `no_keymap` (seat's own keymap).
    let dummy_fd = temp_mem_file("vk-nokeymap", &[]);
    vkbd.keymap(KeymapFormat::NoKeymap as u32, dummy_fd.as_fd(), 0);
    vk_client.roundtrip(&mut comp);

    // 1. Modifiers delivery (Shift = bit 0 = 1).
    vkbd.modifiers(1, 0, 0, 0);
    vk_client.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    assert!(
        target
            .data
            .modifier_events
            .iter()
            .any(|&(dep, _, _, _)| dep == 1),
        "focused client must receive virtual keyboard modifiers (got {:?})",
        target.data.modifier_events
    );
    vkbd.modifiers(0, 0, 0, 0);
    vk_client.roundtrip(&mut comp);
    target.roundtrip(&mut comp);

    // 2. Typing key press + release (evdev KEY_A = 30).
    vkbd.key(10, 30, 1);
    vkbd.key(20, 30, 0);
    vk_client.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    assert_eq!(
        target.data.key_events,
        vec![
            (30, wl_keyboard::KeyState::Pressed),
            (30, wl_keyboard::KeyState::Released),
        ]
    );

    // 3. Compositor keybind via virtual keyboard (`Mod4+2` -> FocusWorkspace "2"):
    //    evdev KEY_LEFTMETA = 125, KEY_2 = 3.
    target.data.key_events.clear();
    vkbd.key(30, 125, 1);
    vkbd.key(40, 3, 1);
    vkbd.key(50, 3, 0);
    vkbd.key(60, 125, 0);
    vk_client.roundtrip(&mut comp);
    target.roundtrip(&mut comp);

    let active_ws_name = comp
        .state()
        .core
        .focused_monitor
        .and_then(|mid| comp.state().core.monitors.get(mid))
        .and_then(|mon| comp.state().core.workspaces.get(mon.active_workspace))
        .map(|ws| ws.name.clone());
    assert_eq!(
        active_ws_name.as_deref(),
        Some("2"),
        "Mod4+2 via virtual keyboard must switch to workspace 2"
    );
    assert!(
        !target.data.key_events.iter().any(|&(k, _)| k == 3),
        "intercepted keybind key `2` must not leak to focused client"
    );

    // Switch back to workspace "1" so target regains focus.
    vkbd.key(70, 125, 1);
    vkbd.key(80, 2, 1); // KEY_1 = 2
    vkbd.key(90, 2, 0);
    vkbd.key(100, 125, 0);
    vk_client.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    target.data.key_events.clear();

    // 4. Destroy with held key (KEY_A = 30) and depressed modifier (Shift = 1):
    //    must release held key and clear modifier cleanly (no stuck keys/modifiers).
    vkbd.modifiers(1, 0, 0, 0);
    vkbd.key(110, 30, 1);
    vk_client.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    assert_eq!(
        target.data.key_events,
        vec![(30, wl_keyboard::KeyState::Pressed)]
    );

    vkbd.destroy();
    vk_client.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    assert_eq!(
        target.data.key_events,
        vec![
            (30, wl_keyboard::KeyState::Pressed),
            (30, wl_keyboard::KeyState::Released),
        ],
        "destroying virtual keyboard must release held keys"
    );
    let mods = comp
        .state()
        .seat
        .get_keyboard()
        .unwrap()
        .modifier_state()
        .serialized;
    assert_eq!(
        mods.depressed, 0,
        "destroying no_keymap virtual keyboard must clear its depressed modifier mask"
    );
}

#[test]
fn virtual_keyboard_custom_keymap_activates_and_restores_seat_keymap() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut target = ClientHarness::connect(&mut comp);
    let _win = target.map_toplevel(&mut comp, 800, 600);
    let initial_keymaps = target.data.keymap_events;
    target.data.key_events.clear();

    // Compile a valid custom XKB keymap (German layout) to upload over `zwp_virtual_keyboard_v1`.
    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_names(
        &xkb_ctx,
        "",
        "",
        "de",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("compile custom XKB keymap");
    let mut keymap_bytes = keymap
        .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
        .into_bytes();
    keymap_bytes.push(0); // NUL-terminated for libxkbcommon mmap
    let keymap_file = temp_mem_file("vk-custom", &keymap_bytes);

    let mut vk_client = ClientHarness::connect(&mut comp);
    let vk_mgr = vk_client.data.virtual_keyboard_manager.clone().unwrap();
    let seat = vk_client.data.seat.clone().unwrap();
    let vkbd = vk_mgr.create_virtual_keyboard(&seat, &vk_client.qh(), ());
    vkbd.keymap(
        KeymapFormat::XkbV1 as u32,
        keymap_file.as_fd(),
        keymap_bytes.len() as u32,
    );
    vk_client.roundtrip(&mut comp);
    target.roundtrip(&mut comp);

    assert!(
        comp.state().virtual_keyboard.has_active_custom_keymap(),
        "custom virtual keymap must be active on the seat"
    );
    assert!(
        target.data.keymap_events > initial_keymaps,
        "focused client must receive updated wl_keyboard.keymap"
    );

    // Physical key event while custom virtual keymap is active must restore seat keymap.
    let keymaps_before_physical = target.data.keymap_events;
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::from(30u32 + 8),
        KeyState::Pressed,
        InputTime::from_millis(100),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::from(30u32 + 8),
        KeyState::Released,
        InputTime::from_millis(110),
    );
    target.roundtrip(&mut comp);
    assert!(
        !comp.state().virtual_keyboard.has_active_custom_keymap(),
        "physical keyboard input must restore the seat keymap"
    );
    assert!(
        target.data.keymap_events > keymaps_before_physical,
        "focused client must receive restored seat keymap"
    );

    // Sending another key from the virtual keyboard re-activates its custom keymap;
    // destroying it must restore the seat keymap again.
    vkbd.key(120, 30, 1);
    vkbd.key(130, 30, 0);
    vk_client.roundtrip(&mut comp);
    assert!(comp.state().virtual_keyboard.has_active_custom_keymap());

    vkbd.destroy();
    vk_client.roundtrip(&mut comp);
    assert!(
        !comp.state().virtual_keyboard.has_active_custom_keymap(),
        "destroying custom-keymap virtual keyboard must restore seat keymap"
    );
}

#[test]
fn virtual_keyboard_ime_grab_bypass_prevents_infinite_loop() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut target = ClientHarness::connect(&mut comp);
    let _win = target.map_toplevel(&mut comp, 800, 600);
    target.data.key_events.clear();

    // Single IME client binds BOTH `zwp_input_method_manager_v2` and
    // `zwp_virtual_keyboard_manager_v1` (just like fcitx5).
    let mut ime = ClientHarness::connect(&mut comp);
    let ime_mgr = ime.data.input_method_manager.clone().unwrap();
    let vk_mgr = ime.data.virtual_keyboard_manager.clone().unwrap();
    let seat = ime.data.seat.clone().unwrap();

    let input_method = ime_mgr.get_input_method(&seat, &ime.qh(), ());
    let _grab = input_method.grab_keyboard(&ime.qh(), ());
    let vkbd = vk_mgr.create_virtual_keyboard(&seat, &ime.qh(), ());
    let dummy_fd = temp_mem_file("ime-vk", &[]);
    vkbd.keymap(KeymapFormat::NoKeymap as u32, dummy_fd.as_fd(), 0);
    ime.roundtrip(&mut comp);

    assert!(
        comp.state().seat.input_method().keyboard_grabbed(),
        "IME keyboard grab must be active"
    );

    // Physical key arrives -> goes to IME grab, NOT directly to target.
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::from(30u32 + 8),
        KeyState::Pressed,
        InputTime::from_millis(10),
    );
    ime.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    assert_eq!(
        ime.data.ime_grab_keys,
        vec![(30, wl_keyboard::KeyState::Pressed)]
    );
    assert!(
        target.data.key_events.is_empty(),
        "grabbed physical key must go to IME grab first"
    );

    // IME forwards the key through its own virtual keyboard -> must bypass the IME grab
    // and arrive at the focused client without looping back to `ime_grab_keys`.
    ime.data.ime_grab_keys.clear();
    vkbd.key(20, 30, 1);
    vkbd.key(30, 30, 0);
    ime.roundtrip(&mut comp);
    target.roundtrip(&mut comp);

    assert_eq!(
        target.data.key_events,
        vec![
            (30, wl_keyboard::KeyState::Pressed),
            (30, wl_keyboard::KeyState::Released),
        ],
        "IME virtual keyboard key must reach the focused client"
    );
    assert!(
        ime.data.ime_grab_keys.is_empty(),
        "IME virtual keyboard key must NOT loop back to the IME keyboard grab"
    );
}

#[test]
fn virtual_keyboard_session_lock_blocks_normal_binds_and_desktop_focus() {
    let config = leaf_config::parse_and_validate(
        "test.kdl",
        r#"
        binds {
            Mod4+2 { workspace "2"; }
        }
        "#,
    )
    .expect("parse session lock test config");
    let mut comp = HeadlessCompositor::new(config);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut desktop = ClientHarness::connect(&mut comp);
    let _win = desktop.map_toplevel(&mut comp, 800, 600);
    desktop.data.key_events.clear();

    // Lock the session and map a lock surface.
    let mut locker = ClientHarness::connect(&mut comp);
    let lock_mgr = locker.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&locker.qh(), ());
    let lock_wl_surface = locker
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&locker.qh(), ());
    let dp1 = locker.output_by_name("DP-1");
    let _lock_surface = lock.get_lock_surface(&lock_wl_surface, &dp1, &locker.qh(), ());
    locker.roundtrip(&mut comp);
    assert!(locker.data.lock_locked);
    assert!(locker.data.lock_surface_configure_serial.is_some());
    let (_lpool, lbuf) =
        create_shm_buffer(locker.data.shm.as_ref().unwrap(), &locker.qh(), 1920, 1080);
    lock_wl_surface.attach(Some(&lbuf), 0, 0);
    lock_wl_surface.commit();
    locker.roundtrip(&mut comp);
    locker.data.key_events.clear();
    desktop.roundtrip(&mut comp);
    desktop.data.key_events.clear();

    // Virtual keyboard sends normal typing + non-allow-when-locked workspace switch (`Mod4+2`).
    let mut vk_client = ClientHarness::connect(&mut comp);
    let vk_mgr = vk_client.data.virtual_keyboard_manager.clone().unwrap();
    let seat = vk_client.data.seat.clone().unwrap();
    let vkbd = vk_mgr.create_virtual_keyboard(&seat, &vk_client.qh(), ());
    let dummy_fd = temp_mem_file("vk-locked", &[]);
    vkbd.keymap(KeymapFormat::NoKeymap as u32, dummy_fd.as_fd(), 0);

    vkbd.key(10, 30, 1);
    vkbd.key(20, 30, 0);
    vkbd.key(30, 125, 1);
    vkbd.key(40, 3, 1);
    vkbd.key(50, 3, 0);
    vkbd.key(60, 125, 0);
    vk_client.roundtrip(&mut comp);
    desktop.roundtrip(&mut comp);
    locker.roundtrip(&mut comp);

    assert!(
        desktop.data.key_events.is_empty(),
        "desktop client must not receive virtual keyboard input while session-locked"
    );
    let active_ws_name = comp
        .state()
        .core
        .focused_monitor
        .and_then(|mid| comp.state().core.monitors.get(mid))
        .and_then(|mon| comp.state().core.workspaces.get(mon.active_workspace))
        .map(|ws| ws.name.clone());
    assert_eq!(
        active_ws_name.as_deref(),
        Some("1"),
        "normal workspace bind must NOT execute while session-locked"
    );
    assert!(
        locker
            .data
            .key_events
            .contains(&(30, wl_keyboard::KeyState::Pressed)),
        "lock surface must receive typed key events"
    );
}

#[test]
fn virtual_pointer_relative_absolute_output_and_desktop_buttons_and_axis() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));
    comp.add_output("DP-2", (1000, 800), 1.0, (1000, 0));

    // Map one window on DP-1 (workspace 1) and one window on DP-2 (workspace 2).
    let mut client1 = ClientHarness::connect(&mut comp);
    let _win1 = client1.map_toplevel(&mut comp, 1000, 800);

    // Focus DP-2 so the second window maps on DP-2.
    let _ = comp
        .state_mut()
        .apply_core_action(leaf_core::CoreAction::FocusMonitor {
            target: leaf_core::MonitorTarget::Name("DP-2".to_string()),
        });
    let mut client2 = ClientHarness::connect(&mut comp);
    let _win2 = client2.map_toplevel(&mut comp, 1000, 800);

    let mut vp_client = ClientHarness::connect(&mut comp);
    let vp_mgr = vp_client
        .data
        .virtual_pointer_manager
        .clone()
        .expect("zwlr_virtual_pointer_manager_v1 must be advertised");
    let seat = vp_client.data.seat.clone().unwrap();

    // 1. Desktop-scoped virtual pointer across combined bounding box (0..2000 x 0..800).
    let vp = vp_mgr.create_virtual_pointer(Some(&seat), &vp_client.qh(), ());
    vp.motion_absolute(10, 25, 50, 100, 100);
    vp_client.roundtrip(&mut comp);
    client1.roundtrip(&mut comp);
    assert!(
        (comp.state().pointer.location.x - 500.0).abs() < 1.0
            && (comp.state().pointer.location.y - 400.0).abs() < 1.0,
        "desktop-scoped (25%, 50%) must map to (500, 400) on DP-1, got {:?}",
        comp.state().pointer.location
    );
    assert!(
        client1.data.pointer_enter_count >= 1,
        "client1 on DP-1 must receive pointer enter"
    );

    // Move to 75% across combined desktop -> (1500, 400) on DP-2.
    vp.motion_absolute(20, 75, 50, 100, 100);
    vp_client.roundtrip(&mut comp);
    client2.roundtrip(&mut comp);
    assert!(
        (comp.state().pointer.location.x - 1500.0).abs() < 1.0
            && (comp.state().pointer.location.y - 400.0).abs() < 1.0,
        "desktop-scoped (75%, 50%) must map to (1500, 400) on DP-2, got {:?}",
        comp.state().pointer.location
    );
    assert!(
        client2.data.pointer_enter_count >= 1,
        "client2 on DP-2 must receive pointer enter"
    );

    // 2. Relative motion.
    vp.motion(30, 15.0, -25.0);
    vp_client.roundtrip(&mut comp);
    assert!(
        (comp.state().pointer.location.x - 1515.0).abs() < 1.0
            && (comp.state().pointer.location.y - 375.0).abs() < 1.0,
        "relative motion (+15, -25) must move pointer to (1515, 375), got {:?}",
        comp.state().pointer.location
    );

    // 3. Button press & release.
    client2.data.pointer_buttons.clear();
    vp.button(40, BTN_LEFT, wl_pointer::ButtonState::Pressed);
    vp.button(50, BTN_LEFT, wl_pointer::ButtonState::Released);
    vp_client.roundtrip(&mut comp);
    client2.roundtrip(&mut comp);
    assert_eq!(
        client2.data.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ]
    );

    // 4. Buffered axis scroll + frame.
    client2.data.pointer_axes.clear();
    client2.data.pointer_axis_sources.clear();
    vp.axis_source(wl_pointer::AxisSource::Wheel);
    vp.axis_discrete(60, wl_pointer::Axis::VerticalScroll, 15.0, 1);
    vp.frame();
    vp_client.roundtrip(&mut comp);
    client2.roundtrip(&mut comp);
    assert!(
        client2
            .data
            .pointer_axes
            .iter()
            .any(|&(axis, val)| axis == wl_pointer::Axis::VerticalScroll && val > 0.0),
        "client2 must receive vertical scroll axis event (got {:?})",
        client2.data.pointer_axes
    );
    assert!(
        client2
            .data
            .pointer_axis_sources
            .contains(&wl_pointer::AxisSource::Wheel),
        "client2 must receive axis_source(Wheel)"
    );

    // 5. Output-scoped virtual pointer bound to DP-2: (50%, 50%) maps to (1500, 400).
    let dp2 = vp_client.output_by_name("DP-2");
    let vp_dp2 =
        vp_mgr.create_virtual_pointer_with_output(Some(&seat), Some(&dp2), &vp_client.qh(), ());
    vp_dp2.motion_absolute(70, 50, 50, 100, 100);
    vp_client.roundtrip(&mut comp);
    assert!(
        (comp.state().pointer.location.x - 1500.0).abs() < 1.0
            && (comp.state().pointer.location.y - 400.0).abs() < 1.0,
        "output-scoped DP-2 (50%, 50%) must map to (1500, 400), got {:?}",
        comp.state().pointer.location
    );

    // 6. Destroying a virtual pointer with a held button must release the button.
    client2.data.pointer_buttons.clear();
    vp_dp2.button(80, BTN_LEFT, wl_pointer::ButtonState::Pressed);
    vp_client.roundtrip(&mut comp);
    client2.roundtrip(&mut comp);
    assert_eq!(
        client2.data.pointer_buttons,
        vec![(BTN_LEFT, wl_pointer::ButtonState::Pressed)]
    );
    vp_dp2.destroy();
    vp_client.roundtrip(&mut comp);
    client2.roundtrip(&mut comp);
    assert_eq!(
        client2.data.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ],
        "destroying virtual pointer must release held buttons"
    );
    vp.destroy();
    vp_client.roundtrip(&mut comp);
}

#[test]
fn virtual_pointer_session_lock_suppresses_desktop_input() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut desktop = ClientHarness::connect(&mut comp);
    let _win = desktop.map_toplevel(&mut comp, 1920, 1080);

    // Lock the session with a lock surface.
    let mut locker = ClientHarness::connect(&mut comp);
    let lock_mgr = locker.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&locker.qh(), ());
    let lock_wl_surface = locker
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&locker.qh(), ());
    let dp1 = locker.output_by_name("DP-1");
    let _lock_surface = lock.get_lock_surface(&lock_wl_surface, &dp1, &locker.qh(), ());
    locker.roundtrip(&mut comp);
    let (_lpool, lbuf) =
        create_shm_buffer(locker.data.shm.as_ref().unwrap(), &locker.qh(), 1920, 1080);
    lock_wl_surface.attach(Some(&lbuf), 0, 0);
    lock_wl_surface.commit();
    locker.roundtrip(&mut comp);

    desktop.roundtrip(&mut comp);
    desktop.data.pointer_motions.clear();
    desktop.data.pointer_buttons.clear();
    desktop.data.pointer_axes.clear();
    locker.data.pointer_motions.clear();
    locker.data.pointer_buttons.clear();

    let mut vp_client = ClientHarness::connect(&mut comp);
    let vp_mgr = vp_client.data.virtual_pointer_manager.clone().unwrap();
    let seat = vp_client.data.seat.clone().unwrap();
    let vp = vp_mgr.create_virtual_pointer(Some(&seat), &vp_client.qh(), ());

    vp.motion_absolute(10, 50, 50, 100, 100);
    vp.motion(20, 10.0, 10.0);
    vp.button(30, BTN_LEFT, wl_pointer::ButtonState::Pressed);
    vp.button(40, BTN_LEFT, wl_pointer::ButtonState::Released);
    vp.axis_discrete(50, wl_pointer::Axis::VerticalScroll, 15.0, 1);
    vp.frame();
    vp_client.roundtrip(&mut comp);
    desktop.roundtrip(&mut comp);
    locker.roundtrip(&mut comp);

    assert!(
        desktop.data.pointer_motions.is_empty()
            && desktop.data.pointer_buttons.is_empty()
            && desktop.data.pointer_axes.is_empty(),
        "desktop client must receive zero virtual pointer events while session-locked"
    );
    assert!(
        !locker.data.pointer_motions.is_empty()
            && locker
                .data
                .pointer_buttons
                .contains(&(BTN_LEFT, wl_pointer::ButtonState::Pressed)),
        "lock surface must receive virtual pointer motion and clicks while locked"
    );
}

#[test]
fn virtual_input_globals_hidden_from_sandboxed_clients() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut host = ClientHarness::connect(&mut comp);
    assert!(
        host.data
            .globals
            .contains("zwp_virtual_keyboard_manager_v1"),
        "unsandboxed client must see zwp_virtual_keyboard_manager_v1"
    );
    assert!(
        host.data
            .globals
            .contains("zwlr_virtual_pointer_manager_v1"),
        "unsandboxed client must see zwlr_virtual_pointer_manager_v1"
    );

    let socket_path = unique_temp_path("vk-secctx", "sock");
    let listener = UnixListener::bind(&socket_path).expect("bind sandbox socket");
    let (close_read, _close_write) = UnixStream::pair().expect("UnixStream::pair");

    let sec_mgr = host.data.security_context_manager.clone().unwrap();
    let sec_ctx = sec_mgr.create_listener(listener.as_fd(), close_read.as_fd(), &host.qh(), ());
    sec_ctx.set_sandbox_engine("flatpak".to_string());
    sec_ctx.set_app_id("org.example.SandboxedVirtualInput".to_string());
    sec_ctx.commit();
    sec_ctx.destroy();
    drop(listener);
    drop(close_read);
    host.roundtrip(&mut comp);

    let sandbox_stream = UnixStream::connect(&socket_path).expect("connect sandboxed client");
    let sandboxed = ClientHarness::from_stream(sandbox_stream, &mut comp);
    let _ = fs::remove_file(&socket_path);

    assert!(
        !sandboxed
            .data
            .globals
            .contains("zwp_virtual_keyboard_manager_v1"),
        "sandboxed client must NOT see zwp_virtual_keyboard_manager_v1"
    );
    assert!(
        !sandboxed
            .data
            .globals
            .contains("zwlr_virtual_pointer_manager_v1"),
        "sandboxed client must NOT see zwlr_virtual_pointer_manager_v1"
    );
}

#[test]
fn virtual_pointer_disconnect_releases_held_buttons() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut desktop = ClientHarness::connect(&mut comp);
    let _win = desktop.map_toplevel(&mut comp, 1000, 800);
    desktop.data.pointer_buttons.clear();

    // Connect a virtual pointer client, move over the window, and press BTN_LEFT without releasing.
    {
        let mut vp_client = ClientHarness::connect(&mut comp);
        let vp_mgr = vp_client.data.virtual_pointer_manager.clone().unwrap();
        let seat = vp_client.data.seat.clone().unwrap();
        let vp = vp_mgr.create_virtual_pointer(Some(&seat), &vp_client.qh(), ());
        vp.motion_absolute(10, 500, 400, 1000, 800);
        vp.button(20, 0x110, wl_pointer::ButtonState::Pressed);
        vp.frame();
        vp_client.roundtrip(&mut comp);
        desktop.roundtrip(&mut comp);

        assert!(
            comp.state().pointer.pressed_buttons.contains(&0x110),
            "BTN_LEFT must be tracked as pressed"
        );
        assert_eq!(
            desktop.data.pointer_buttons,
            vec![(0x110, wl_pointer::ButtonState::Pressed)]
        );
        desktop.data.pointer_buttons.clear();

        // Destroy the virtual pointer while BTN_LEFT is still held.
        vp.destroy();
        vp_client.roundtrip(&mut comp);
    }
    desktop.roundtrip(&mut comp);

    assert!(
        !comp.state().pointer.pressed_buttons.contains(&0x110),
        "disconnecting virtual pointer must clear held button from pressed_buttons"
    );
    assert_eq!(
        desktop.data.pointer_buttons,
        vec![(0x110, wl_pointer::ButtonState::Released)],
        "disconnecting virtual pointer must synthesize Released event to client"
    );
}

#[test]
fn virtual_keyboard_session_lock_gates_custom_keymap_and_raw_modifiers() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut desktop = ClientHarness::connect(&mut comp);
    let _win = desktop.map_toplevel(&mut comp, 800, 600);

    // Lock the session and map a lock surface.
    let mut locker = ClientHarness::connect(&mut comp);
    let lock_mgr = locker.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&locker.qh(), ());
    let lock_wl_surface = locker
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&locker.qh(), ());
    let dp1 = locker.output_by_name("DP-1");
    let _lock_surface = lock.get_lock_surface(&lock_wl_surface, &dp1, &locker.qh(), ());
    locker.roundtrip(&mut comp);
    let (_lpool, lbuf) =
        create_shm_buffer(locker.data.shm.as_ref().unwrap(), &locker.qh(), 1920, 1080);
    lock_wl_surface.attach(Some(&lbuf), 0, 0);
    lock_wl_surface.commit();
    locker.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());

    let mods_before = comp
        .state()
        .seat
        .get_keyboard()
        .expect("seat keyboard")
        .modifier_state()
        .serialized;

    // Compile a valid custom XKB keymap (German layout).
    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let custom_keymap = xkb::Keymap::new_from_names(
        &xkb_ctx,
        "",
        "",
        "de",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("compile de XKB keymap");
    let keymap_str = custom_keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let mut keymap_bytes = keymap_str.into_bytes();
    keymap_bytes.push(0);
    let keymap_file = temp_mem_file("vk-locked-de", &keymap_bytes);

    let mut vk_client = ClientHarness::connect(&mut comp);
    let vk_mgr = vk_client.data.virtual_keyboard_manager.clone().unwrap();
    let seat = vk_client.data.seat.clone().unwrap();
    let vkbd = vk_mgr.create_virtual_keyboard(&seat, &vk_client.qh(), ());
    vkbd.keymap(
        KeymapFormat::XkbV1 as u32,
        keymap_file.as_fd(),
        keymap_bytes.len() as u32,
    );
    // Attempt to override raw modifier mask while session-locked.
    vkbd.modifiers(0x01, 0x02, 0x04, 0);
    vk_client.roundtrip(&mut comp);

    assert!(
        !comp.state().virtual_keyboard.has_active_custom_keymap(),
        "virtual keyboard must NOT activate a custom keymap while session is locked"
    );
    let mods_after = comp
        .state()
        .seat
        .get_keyboard()
        .expect("seat keyboard")
        .modifier_state()
        .serialized;
    assert_eq!(
        (
            mods_after.depressed,
            mods_after.latched,
            mods_after.locked,
            mods_after.layout_effective,
        ),
        (
            mods_before.depressed,
            mods_before.latched,
            mods_before.locked,
            mods_before.layout_effective,
        ),
        "virtual keyboard raw Modifiers must be ignored while session is locked"
    );
}

#[test]
fn virtual_keyboard_ime_bypass_release_after_ungrab_and_disconnect() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut target = ClientHarness::connect(&mut comp);
    let _win = target.map_toplevel(&mut comp, 800, 600);
    target.data.key_events.clear();

    let mut ime = ClientHarness::connect(&mut comp);
    let ime_mgr = ime.data.input_method_manager.clone().unwrap();
    let vk_mgr = ime.data.virtual_keyboard_manager.clone().unwrap();
    let seat = ime.data.seat.clone().unwrap();

    let input_method = ime_mgr.get_input_method(&seat, &ime.qh(), ());
    let grab = input_method.grab_keyboard(&ime.qh(), ());
    let vkbd = vk_mgr.create_virtual_keyboard(&seat, &ime.qh(), ());
    let dummy_fd = temp_mem_file("ime-vk-ungrab", &[]);
    vkbd.keymap(KeymapFormat::NoKeymap as u32, dummy_fd.as_fd(), 0);
    ime.roundtrip(&mut comp);
    assert!(comp.state().seat.input_method().keyboard_grabbed());

    // 1. Press KEY_TAB (evdev 15) via IME virtual keyboard while IME holds the grab,
    //    then release the IME grab BEFORE sending KeyState::Released.
    vkbd.key(10, 15, 1);
    ime.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    assert_eq!(
        target.data.key_events,
        vec![(15, wl_keyboard::KeyState::Pressed)],
        "focused client must receive grab-bypassed press"
    );

    grab.release();
    ime.roundtrip(&mut comp);
    assert!(
        !comp.state().seat.input_method().keyboard_grabbed(),
        "IME grab must be inactive after release"
    );

    vkbd.key(20, 15, 0);
    ime.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    assert_eq!(
        target.data.key_events,
        vec![
            (15, wl_keyboard::KeyState::Pressed),
            (15, wl_keyboard::KeyState::Released),
        ],
        "release after IME ungrab must still reach focused client (no stuck repeating key)"
    );

    // 2. Press KEY_ENTER (evdev 28) via IME virtual keyboard while IME holds the grab,
    //    then destroy the virtual keyboard without sending release -> must synthesize Released.
    target.data.key_events.clear();
    let _grab2 = input_method.grab_keyboard(&ime.qh(), ());
    ime.roundtrip(&mut comp);
    assert!(comp.state().seat.input_method().keyboard_grabbed());

    vkbd.key(30, 28, 1);
    ime.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    assert_eq!(
        target.data.key_events,
        vec![(28, wl_keyboard::KeyState::Pressed)]
    );

    vkbd.destroy();
    ime.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    assert_eq!(
        target.data.key_events,
        vec![
            (28, wl_keyboard::KeyState::Pressed),
            (28, wl_keyboard::KeyState::Released),
        ],
        "destroying IME virtual keyboard while grab-bypassed key is held must synthesize Released"
    );

    // 3. Session lock clears tracked bypassed keys so a DeviceRemoved arriving while locked
    //    cannot synthesize a spurious Released event to the lock surface.
    let vkbd2 = vk_mgr.create_virtual_keyboard(&seat, &ime.qh(), ());
    let dummy_fd2 = temp_mem_file("ime-vk-lock", &[]);
    vkbd2.keymap(KeymapFormat::NoKeymap as u32, dummy_fd2.as_fd(), 0);
    vkbd2.key(40, 30, 1); // KEY_A held via bypass
    ime.roundtrip(&mut comp);
    target.roundtrip(&mut comp);

    let mut locker = ClientHarness::connect(&mut comp);
    let lock_mgr = locker.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&locker.qh(), ());
    let lock_wl = locker
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&locker.qh(), ());
    let dp1 = locker.output_by_name("DP-1");
    let _lock_surface = lock.get_lock_surface(&lock_wl, &dp1, &locker.qh(), ());
    locker.roundtrip(&mut comp);
    let (_lpool, lbuf) =
        create_shm_buffer(locker.data.shm.as_ref().unwrap(), &locker.qh(), 1920, 1080);
    lock_wl.attach(Some(&lbuf), 0, 0);
    lock_wl.commit();
    locker.roundtrip(&mut comp);
    locker.data.key_events.clear();

    vkbd2.destroy();
    ime.roundtrip(&mut comp);
    locker.roundtrip(&mut comp);
    assert!(
        locker.data.key_events.is_empty(),
        "destroying IME virtual keyboard while locked must not synthesize Released to lock surface (got {:?})",
        locker.data.key_events
    );
}

#[test]
fn virtual_keyboard_ime_grab_bypass_forwards_modifiers_when_xkb_unchanged() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut target = ClientHarness::connect(&mut comp);
    let _win = target.map_toplevel(&mut comp, 800, 600);
    target.data.key_events.clear();
    target.data.modifier_events.clear();

    let mut ime = ClientHarness::connect(&mut comp);
    let ime_mgr = ime.data.input_method_manager.clone().unwrap();
    let vk_mgr = ime.data.virtual_keyboard_manager.clone().unwrap();
    let seat = ime.data.seat.clone().unwrap();

    let input_method = ime_mgr.get_input_method(&seat, &ime.qh(), ());
    let _grab = input_method.grab_keyboard(&ime.qh(), ());
    let vkbd = vk_mgr.create_virtual_keyboard(&seat, &ime.qh(), ());
    let dummy_fd = temp_mem_file("ime-vk-mods", &[]);
    vkbd.keymap(KeymapFormat::NoKeymap as u32, dummy_fd.as_fd(), 0);
    ime.roundtrip(&mut comp);
    target.roundtrip(&mut comp);
    target.data.modifier_events.clear();
    ime.data.ime_grab_modifiers.clear();

    // Physical Left Ctrl (evdev 29 -> XKB keycode 37) is depressed while IME holds the grab:
    // `xkb.state` now has Ctrl depressed (mask 4), routed to `InputMethodKeyboardGrab` rather
    // than `target` (which still has mods = 0).
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::from(29u32 + 8),
        KeyState::Pressed,
        InputTime::from_millis(10),
    );
    ime.roundtrip(&mut comp);
    target.roundtrip(&mut comp);

    let ctrl_mask = comp
        .state()
        .seat
        .get_keyboard()
        .expect("seat keyboard")
        .modifier_state()
        .serialized
        .depressed;
    assert_ne!(
        ctrl_mask, 0,
        "physical Ctrl must depress modifier mask in xkb state"
    );
    assert!(
        target.data.modifier_events.is_empty(),
        "grabbed physical Ctrl must not be delivered directly to focused client before IME forwards"
    );

    // IME forwards Ctrl+S via its virtual keyboard (`Modifiers(ctrl_mask)` + `KEY_S = 31`).
    // Even though `xkb.state` already has `ctrl_mask` depressed, `target` must receive
    // `wl_keyboard.modifiers(ctrl_mask)` and `ime` must NOT receive it bounced back.
    ime.data.ime_grab_modifiers.clear();
    vkbd.modifiers(ctrl_mask, 0, 0, 0);
    vkbd.key(20, 31, 1);
    vkbd.key(30, 31, 0);
    ime.roundtrip(&mut comp);
    target.roundtrip(&mut comp);

    assert!(
        target
            .data
            .modifier_events
            .iter()
            .any(|&(dep, _, _, _)| dep == ctrl_mask),
        "focused client must receive wl_keyboard.modifiers(Ctrl) forwarded by IME virtual keyboard (got {:?})",
        target.data.modifier_events
    );
    assert_eq!(
        target.data.key_events,
        vec![
            (31, wl_keyboard::KeyState::Pressed),
            (31, wl_keyboard::KeyState::Released),
        ],
        "focused client must receive forwarded KEY_S press and release"
    );
    assert!(
        ime.data.ime_grab_modifiers.is_empty(),
        "IME virtual keyboard modifiers must not bounce back to the IME grab (got {:?})",
        ime.data.ime_grab_modifiers
    );
}
