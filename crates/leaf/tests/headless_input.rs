//! Headless synthetic keyboard & pointer input integration tests for Phase 1 Batch 3.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use std::{env, process, thread};

use leaf::HeadlessCompositor;
use leaf::config_reload;
use leaf::input::keybinds::handle_key_event;
use leaf::input::pointer::{
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, handle_pointer_button_raw, handle_pointer_motion_at,
    handle_pointer_scroll,
};
use leaf::input::{dispatch_shell_action, handle_switch_toggle};
use leaf_config::{Config, KeyChord, Keybind, ModeConfig, Modifier};
use leaf_core::{
    CoreAction, Direction, FocusDirection, FocusTarget, LeafContent, NodeKind, Rect, WindowId,
    compute_layout,
};
use leaf_ipc::{IpcEvent, ShellAction};
use smithay::backend::input::{ButtonState, InputTime, KeyState, Switch, SwitchState};
use smithay::input::keyboard::Keycode;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

static SHM_COUNTER: AtomicU64 = AtomicU64::new(0);

// XKB keycodes (evdev + 8) for standard US QWERTY layout.
const KEY_ESC: u32 = 1 + 8;
const KEY_R: u32 = 19 + 8;
const KEY_T: u32 = 20 + 8;
const KEY_P: u32 = 25 + 8;
const KEY_A: u32 = 30 + 8;
const KEY_H: u32 = 35 + 8;
const KEY_LEFTSHIFT: u32 = 42 + 8;
const KEY_Z: u32 = 44 + 8;
const KEY_X: u32 = 45 + 8;
const KEY_LEFTALT: u32 = 56 + 8;
const KEY_SPACE: u32 = 57 + 8;
const KEY_LEFTMETA: u32 = 125 + 8;

fn ts(ms: u32) -> InputTime {
    InputTime::from_millis(ms)
}

#[derive(Debug, Clone, Default)]
struct ToplevelConfigure {
    width: i32,
    height: i32,
    serial: Option<u32>,
}

#[derive(Default)]
struct InputClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    wm_base: Option<XdgWmBase>,

    pending_width: i32,
    pending_height: i32,
    configures: Vec<ToplevelConfigure>,
    received_keys: Vec<(u32, wl_keyboard::KeyState)>,
    pointer_enter_coords: Vec<(f64, f64)>,
    pointer_motion_coords: Vec<(f64, f64)>,
    pointer_buttons: Vec<(u32, wl_pointer::ButtonState)>,
}

impl Dispatch<WlRegistry, ()> for InputClientData {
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
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for InputClientData {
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

impl Dispatch<WlKeyboard, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(kstate),
            ..
        } = event
        {
            state.received_keys.push((key, kstate));
        }
    }
}

impl Dispatch<WlPointer, ()> for InputClientData {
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
                state.pointer_enter_coords.push((surface_x, surface_y));
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_motion_coords.push((surface_x, surface_y));
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(bstate),
                ..
            } => {
                state.pointer_buttons.push((button, bstate));
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for InputClientData {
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

impl Dispatch<XdgSurface, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.configures.push(ToplevelConfigure {
                width: state.pending_width,
                height: state.pending_height,
                serial: Some(serial),
            });
        }
    }
}

impl Dispatch<XdgToplevel, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            state.pending_width = width;
            state.pending_height = height;
        }
    }
}

delegate_noop!(InputClientData: ignore WlCompositor);
delegate_noop!(InputClientData: ignore WlSurface);
delegate_noop!(InputClientData: ignore WlShm);
delegate_noop!(InputClientData: ignore WlShmPool);
delegate_noop!(InputClientData: ignore WlBuffer);

struct TestClient {
    conn: Connection,
    queue: EventQueue<InputClientData>,
    qh: QueueHandle<InputClientData>,
    data: InputClientData,
}

impl TestClient {
    fn connect(comp: &mut HeadlessCompositor) -> Self {
        let stream = comp.connect_client().expect("connect_client failed");
        let conn = Connection::from_socket(stream).expect("Connection::from_socket failed");
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let data = InputClientData::default();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            qh,
            data,
        };
        client.roundtrip(comp);
        client.roundtrip(comp);
        client
    }

    fn roundtrip(&mut self, comp: &mut HeadlessCompositor) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            comp.dispatch();
            let _ = self.queue.dispatch_pending(&mut self.data);
            if let Some(guard) = self.conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.data);
        }
    }

    fn create_shm_buffer(&self, width: i32, height: i32) -> (WlShmPool, WlBuffer) {
        let shm = self.data.shm.as_ref().expect("wl_shm not bound");
        let stride = width * 4;
        let size = (stride * height) as usize;
        let id = SHM_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("leaf-input-shm-{}-{id}", process::id()));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("open temp shm file");
        file.write_all(&vec![0xFFu8; size]).expect("write shm data");
        let _ = fs::remove_file(&path);
        let pool = shm.create_pool(file.as_fd(), size as i32, &self.qh, ());
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            stride,
            wl_shm::Format::Argb8888,
            &self.qh,
            (),
        );
        (pool, buffer)
    }

    fn spawn_mapped_window(
        &mut self,
        comp: &mut HeadlessCompositor,
        csd_offset: Option<(i32, i32)>,
    ) -> (WlSurface, XdgSurface, XdgToplevel, WlShmPool, WlBuffer) {
        let compositor = self.data.compositor.as_ref().expect("wl_compositor");
        let wm_base = self.data.wm_base.as_ref().expect("xdg_wm_base");
        let surface = compositor.create_surface(&self.qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &self.qh, ());
        let toplevel = xdg_surface.get_toplevel(&self.qh, ());

        // Initial empty commit -> initial configure.
        surface.commit();
        self.roundtrip(comp);

        let last_cfg = self
            .data
            .configures
            .last()
            .cloned()
            .expect("expected initial configure");
        let serial = last_cfg.serial.expect("initial configure serial");
        let w = last_cfg.width.max(100);
        let h = last_cfg.height.max(100);

        xdg_surface.ack_configure(serial);
        let (buf_w, buf_h) = if let Some((ox, oy)) = csd_offset {
            xdg_surface.set_window_geometry(ox, oy, w, h);
            (w + ox * 2, h + oy * 2)
        } else {
            (w, h)
        };
        let (pool, buffer) = self.create_shm_buffer(buf_w, buf_h);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        self.roundtrip(comp);

        (surface, xdg_surface, toplevel, pool, buffer)
    }
}

fn press_and_release(comp: &mut HeadlessCompositor, xkb_keycode: u32, time_ms: u32) {
    handle_key_event(
        comp.state_mut(),
        Keycode::new(xkb_keycode),
        KeyState::Pressed,
        ts(time_ms),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(xkb_keycode),
        KeyState::Released,
        ts(time_ms + 10),
    );
}

fn press_chord(comp: &mut HeadlessCompositor, mod_keycodes: &[u32], key: u32, time_ms: u32) {
    for (i, &m) in mod_keycodes.iter().enumerate() {
        handle_key_event(
            comp.state_mut(),
            Keycode::new(m),
            KeyState::Pressed,
            ts(time_ms + i as u32),
        );
    }
    handle_key_event(
        comp.state_mut(),
        Keycode::new(key),
        KeyState::Pressed,
        ts(time_ms + 10),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(key),
        KeyState::Released,
        ts(time_ms + 20),
    );
    for (i, &m) in mod_keycodes.iter().rev().enumerate() {
        handle_key_event(
            comp.state_mut(),
            Keycode::new(m),
            KeyState::Released,
            ts(time_ms + 30 + i as u32),
        );
    }
}

fn test_keybind_config() -> Config {
    let mut cfg = Config::default();
    cfg.modes.get_mut("default").unwrap().binds = vec![
        Keybind {
            chord: KeyChord::parse("Mod4+h").unwrap(),
            action: ShellAction::Core(CoreAction::Focus {
                direction: FocusDirection::West,
            }),
            allow_when_locked: false,
        },
        Keybind {
            chord: KeyChord::parse("Mod4+l").unwrap(),
            action: ShellAction::Core(CoreAction::Focus {
                direction: FocusDirection::East,
            }),
            allow_when_locked: false,
        },
        Keybind {
            chord: KeyChord::parse("Mod4+Shift+t").unwrap(),
            action: ShellAction::Core(CoreAction::ToggleFloating { target: None }),
            allow_when_locked: false,
        },
        Keybind {
            chord: KeyChord::parse("Mod4+p").unwrap(),
            action: ShellAction::EnterMode {
                name: "preselect".into(),
            },
            allow_when_locked: false,
        },
        Keybind {
            chord: KeyChord::parse("Mod4+Space").unwrap(),
            action: ShellAction::EnterMode {
                name: "leader".into(),
            },
            allow_when_locked: false,
        },
    ];
    cfg.modes.insert(
        "preselect".into(),
        ModeConfig {
            name: "preselect".into(),
            one_shot: false,
            binds: vec![
                Keybind {
                    chord: KeyChord::parse("h").unwrap(),
                    action: ShellAction::Core(CoreAction::Preselect {
                        direction: Direction::West,
                        ratio: Some(0.4),
                        target: None,
                    }),
                    allow_when_locked: false,
                },
                Keybind {
                    chord: KeyChord::parse("Escape").unwrap(),
                    action: ShellAction::EnterMode {
                        name: "default".into(),
                    },
                    allow_when_locked: false,
                },
            ],
        },
    );
    cfg.modes.insert(
        "leader".into(),
        ModeConfig {
            name: "leader".into(),
            one_shot: true,
            binds: vec![
                Keybind {
                    chord: KeyChord::parse("r").unwrap(),
                    action: ShellAction::Core(CoreAction::InsertReceptacle),
                    allow_when_locked: false,
                },
                Keybind {
                    chord: KeyChord::parse("Escape").unwrap(),
                    action: ShellAction::EnterMode {
                        name: "default".into(),
                    },
                    allow_when_locked: false,
                },
            ],
        },
    );
    cfg
}

#[test]
fn chords_persistent_modes_and_one_shot_leaders_zero_key_leak() {
    let mut comp = HeadlessCompositor::new(test_keybind_config());
    let mid = comp.add_output("DP-1", (1200, 800), 1.0, (0, 0));

    let mut client1 = TestClient::connect(&mut comp);
    let _w1 = client1.spawn_mapped_window(&mut comp, None);
    let mut client2 = TestClient::connect(&mut comp);
    let _w2 = client2.spawn_mapped_window(&mut comp, None);

    let win1_id = comp.state().core.windows.keys().next().unwrap();
    let win2_id = comp.state().core.windows.keys().nth(1).unwrap();
    assert_eq!(comp.state().core.derived_focused_window(), Some(win2_id));

    client1.data.received_keys.clear();
    client2.data.received_keys.clear();

    // 1. Default mode chord `Mod4+h` moves focus west to win1 with zero leak of `h` to client2.
    press_chord(&mut comp, &[KEY_LEFTMETA], KEY_H, 100);
    client1.roundtrip(&mut comp);
    client2.roundtrip(&mut comp);
    assert_eq!(comp.state().core.derived_focused_window(), Some(win1_id));
    assert!(
        !client2
            .data
            .received_keys
            .iter()
            .any(|&(k, _)| k == KEY_H - 8),
        "matched chord key 'h' must never leak to client"
    );

    // 2. Normal unbound key `a` DOES forward to focused client1.
    client1.data.received_keys.clear();
    press_and_release(&mut comp, KEY_A, 200);
    client1.roundtrip(&mut comp);
    assert!(
        client1
            .data
            .received_keys
            .iter()
            .any(|&(k, s)| k == KEY_A - 8 && s == wl_keyboard::KeyState::Pressed),
        "unbound key 'a' should forward to focused client"
    );

    // 3. `Mod4+Shift+t` toggles floating on win1 with zero leak of `t`.
    client1.data.received_keys.clear();
    press_chord(&mut comp, &[KEY_LEFTMETA, KEY_LEFTSHIFT], KEY_T, 300);
    client1.roundtrip(&mut comp);
    assert!(comp.state().core.windows[win1_id].floating);
    assert!(
        !client1
            .data
            .received_keys
            .iter()
            .any(|&(k, _)| k == KEY_T - 8),
        "matched chord key 't' must never leak to client"
    );
    // Toggle back to tiled.
    press_chord(&mut comp, &[KEY_LEFTMETA, KEY_LEFTSHIFT], KEY_T, 350);
    assert!(!comp.state().core.windows[win1_id].floating);

    // 4. Persistent mode: `Mod4+p` -> `"preselect"`, `h` preselects west, `x` swallowed, `Escape` -> `"default"`.
    comp.state_mut().ipc_events.clear();
    client1.data.received_keys.clear();
    press_chord(&mut comp, &[KEY_LEFTMETA], KEY_P, 400);
    assert_eq!(comp.state().keybinds.current_mode(), "preselect");
    assert!(comp.state().ipc_events.contains(&IpcEvent::ModeChanged {
        mode: "preselect".into()
    }));

    press_and_release(&mut comp, KEY_H, 450);
    let layout = compute_layout(&comp.state().core, mid).unwrap();
    assert!(
        layout.preselect_rect.is_some(),
        "preselect mode 'h' should set preselect_rect"
    );
    assert_eq!(comp.state().keybinds.current_mode(), "preselect");

    // Unmatched key `x` in persistent mode must stay in mode and not leak to client.
    press_and_release(&mut comp, KEY_X, 500);
    client1.roundtrip(&mut comp);
    assert_eq!(comp.state().keybinds.current_mode(), "preselect");
    assert!(
        !client1
            .data
            .received_keys
            .iter()
            .any(|&(k, _)| k == KEY_H - 8 || k == KEY_X - 8),
        "keys in persistent mode must never leak to client"
    );

    press_and_release(&mut comp, KEY_ESC, 550);
    assert_eq!(comp.state().keybinds.current_mode(), "default");
    assert!(comp.state().ipc_events.contains(&IpcEvent::ModeChanged {
        mode: "default".into()
    }));

    // 5. One-shot leader mode: `Mod4+Space` -> `"leader"`, `r` inserts receptacle and auto-returns to `"default"`.
    comp.state_mut().ipc_events.clear();
    client1.data.received_keys.clear();
    press_chord(&mut comp, &[KEY_LEFTMETA], KEY_SPACE, 600);
    assert_eq!(comp.state().keybinds.current_mode(), "leader");

    press_and_release(&mut comp, KEY_R, 650);
    client1.roundtrip(&mut comp);
    assert_eq!(comp.state().keybinds.current_mode(), "default");
    let mode_events: Vec<String> = comp
        .state()
        .ipc_events
        .iter()
        .filter_map(|ev| match ev {
            IpcEvent::ModeChanged { mode } => Some(mode.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        mode_events,
        vec!["leader".to_string(), "default".to_string()]
    );
    assert!(
        !client1
            .data
            .received_keys
            .iter()
            .any(|&(k, _)| k == KEY_R - 8),
        "one-shot leader key 'r' must never leak to client"
    );

    let layout = compute_layout(&comp.state().core, mid).unwrap();
    assert!(
        layout
            .leaves
            .iter()
            .any(|l| l.content == LeafContent::Receptacle),
        "one-shot leader 'r' should have inserted a receptacle"
    );

    // Unmatched key in one-shot mode cancels back to `"default"` with zero key-leak.
    press_chord(&mut comp, &[KEY_LEFTMETA], KEY_SPACE, 700);
    assert_eq!(comp.state().keybinds.current_mode(), "leader");
    client1.data.received_keys.clear();
    press_and_release(&mut comp, KEY_X, 750);
    client1.roundtrip(&mut comp);
    assert_eq!(comp.state().keybinds.current_mode(), "default");
    assert!(
        !client1
            .data
            .received_keys
            .iter()
            .any(|&(k, _)| k == KEY_X - 8)
    );
}

#[test]
fn nested_mod_alt_remapping_and_shell_actions() {
    let mut comp = HeadlessCompositor::new(test_keybind_config());
    comp.state_mut().nested_mod = Some(Modifier::Alt);
    comp.state_mut().wayland_display = Some("wayland-leaf-test".into());
    comp.state_mut().leaf_socket = Some("/tmp/leaf-test.sock".into());
    let _mid = comp.add_output("DP-1", (1200, 800), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let _w1 = c1.spawn_mapped_window(&mut comp, None);
    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);

    let win1_id = comp.state().core.windows.keys().next().unwrap();
    let win2_id = comp.state().core.windows.keys().nth(1).unwrap();
    assert_eq!(comp.state().core.derived_focused_window(), Some(win2_id));

    // Super+h should NOT match when `--nested-mod alt` is active.
    press_chord(&mut comp, &[KEY_LEFTMETA], KEY_H, 100);
    assert_eq!(comp.state().core.derived_focused_window(), Some(win2_id));

    // Alt+h SHOULD match `Mod4+h` and focus win1!
    press_chord(&mut comp, &[KEY_LEFTALT], KEY_H, 200);
    assert_eq!(comp.state().core.derived_focused_window(), Some(win1_id));

    // ShellAction::ReloadConfig (returns error when no config_path is set), OutputDisable/Enable, Exit, and Spawn env propagation.
    let reload_err = dispatch_shell_action(comp.state_mut(), ShellAction::ReloadConfig)
        .expect_err("ReloadConfig without config_path should return an error");
    assert!(reload_err.contains("no configuration file path"));

    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::OutputDisable {
            name: "eDP-1".into(),
        },
    )
    .unwrap();
    assert_eq!(
        comp.state().output_enabled_overrides.get("eDP-1"),
        Some(&false)
    );
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::OutputEnable {
            name: "eDP-1".into(),
        },
    )
    .unwrap();
    assert_eq!(
        comp.state().output_enabled_overrides.get("eDP-1"),
        Some(&true)
    );

    let probe_path = env::temp_dir().join(format!("leaf-spawn-probe-{}.txt", process::id()));
    let _ = fs::remove_file(&probe_path);
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Spawn {
            argv: vec![
                "sh".into(),
                "-c".into(),
                format!(
                    "printf '%s|%s' \"$WAYLAND_DISPLAY\" \"$LEAF_SOCKET\" > '{}'",
                    probe_path.display()
                ),
            ],
        },
    )
    .unwrap();
    for _ in 0..40 {
        if probe_path.exists()
            && fs::read_to_string(&probe_path)
                .map(|s| !s.is_empty())
                .unwrap_or(false)
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let contents = fs::read_to_string(&probe_path).expect("spawned process should write env");
    let _ = fs::remove_file(&probe_path);
    assert_eq!(contents, "wayland-leaf-test|/tmp/leaf-test.sock");

    dispatch_shell_action(comp.state_mut(), ShellAction::Exit).unwrap();
    assert!(!comp.state().running);
}

#[test]
fn pointer_hit_test_csd_offset_click_to_focus_and_focus_follows_mouse() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    cfg.general.focus_follows_mouse = false;
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let _w1 = c1.spawn_mapped_window(&mut comp, Some((12, 16)));
    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);

    let win1_id = comp.state().core.windows.keys().next().unwrap();
    let win2_id = comp.state().core.windows.keys().nth(1).unwrap();
    assert_eq!(comp.state().core.derived_focused_window(), Some(win2_id));

    let layout = compute_layout(&comp.state().core, mid).unwrap();
    let r1 = layout
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(win1_id))
        .unwrap()
        .content_rect;
    let r2 = layout
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(win2_id))
        .unwrap()
        .content_rect;

    // Move pointer into win1 at (r1.x + 10, r1.y + 20). With CSD offset (12, 16),
    // surface-local coordinates must be (22.0, 36.0).
    let target = Point::<f64, Logical>::from((f64::from(r1.x + 10), f64::from(r1.y + 20)));
    handle_pointer_motion_at(comp.state_mut(), target, ts(100));
    c1.roundtrip(&mut comp);
    assert_eq!(
        c1.data.pointer_enter_coords.last().copied(),
        Some((22.0, 36.0)),
        "pointer enter coords must account for CSD window_geometry.loc offset"
    );
    // With focus_follows_mouse = false, focus remains on win2 until clicked.
    assert_eq!(comp.state().core.derived_focused_window(), Some(win2_id));

    // Click inside win1 -> click-to-focus activates win1.
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(110));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(120));
    assert_eq!(comp.state().core.derived_focused_window(), Some(win1_id));

    // Enable focus_follows_mouse and hover into win2 -> focus switches without clicking.
    comp.state_mut().config.general.focus_follows_mouse = true;
    let in_win2 = Point::<f64, Logical>::from((f64::from(r2.x + 50), f64::from(r2.y + 50)));
    handle_pointer_motion_at(comp.state_mut(), in_win2, ts(130));
    assert_eq!(comp.state().core.derived_focused_window(), Some(win2_id));
}

#[test]
fn direct_split_divider_drag_updates_ratio_cursor_and_coalesces_configures() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let (s1, xdg1, _t1, _p1, _b1) = c1.spawn_mapped_window(&mut comp, None);
    let mut c2 = TestClient::connect(&mut comp);
    let (s2, xdg2, _t2, _p2, _b2) = c2.spawn_mapped_window(&mut comp, None);

    // Ensure c1 receives the post-split/unfocus configure triggered by c2 mapping.
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);

    // Ack & commit any post-map configure so in-flight configure map is clean before drag starts.
    if let Some(serial) = c1.data.configures.last().and_then(|c| c.serial) {
        xdg1.ack_configure(serial);
        s1.commit();
    }
    if let Some(serial) = c2.data.configures.last().and_then(|c| c.serial) {
        xdg2.ack_configure(serial);
        s2.commit();
    }
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    c1.data.configures.clear();
    c2.data.configures.clear();

    let layout = compute_layout(&comp.state().core, mid).unwrap();
    assert_eq!(layout.dividers.len(), 1);
    let div = &layout.dividers[0];
    let split_id = div.split_id;

    // Hover over divider -> cursor becomes EwResize.
    let div_pos = Point::<f64, Logical>::from((
        f64::from(div.rect.x + div.rect.width / 2),
        f64::from(div.rect.y + div.rect.height / 2),
    ));
    handle_pointer_motion_at(comp.state_mut(), div_pos, ts(100));
    assert_eq!(
        comp.state().cursor_status,
        CursorImageStatus::Named(CursorIcon::EwResize)
    );

    // Press left button to start divider drag, then send 20 rapid motion events to x = 700
    // WITHOUT acknowledging any configures yet.
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(110));
    for step in 1..=20 {
        let x = 500.0 + f64::from(step) * 10.0; // ends at 700.0 => ratio 0.7
        handle_pointer_motion_at(
            comp.state_mut(),
            Point::from((x, 400.0)),
            ts(110 + step as u32),
        );
    }
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);

    // Configure-coalescing invariant: at most 1 configure sent per window while unacked!
    assert_eq!(
        c1.data.configures.len(),
        1,
        "coalescing must cap unacked configures to 1 per window during drag"
    );
    assert_eq!(
        c2.data.configures.len(),
        1,
        "coalescing must cap unacked configures to 1 per window during drag"
    );
    assert!(
        comp.state().coalesced_configures.len() == 2,
        "latest coalesced configures should be queued waiting for ack"
    );

    // Verify core split ratio updated to ~0.7 immediately.
    let ratio = match &comp.state().core.nodes[split_id].kind {
        NodeKind::Split { children, .. } => {
            let total = children[0].weight + children[1].weight;
            children[0].weight / total
        }
        NodeKind::Leaf(_) => panic!("expected split"),
    };
    assert!(
        (ratio - 0.7).abs() < 0.01,
        "expected ratio ~0.7, got {ratio}"
    );

    // Client 1 acks & commits its in-flight configure -> compositor immediately sends coalesced width 700!
    let ack_serial = c1.data.configures[0].serial.unwrap();
    xdg1.ack_configure(ack_serial);
    s1.commit();
    c1.roundtrip(&mut comp);
    assert_eq!(c1.data.configures.len(), 2);
    assert_eq!(c1.data.configures[1].width, 700);

    // Release button -> flushes client 2's coalesced configure (width 300).
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(200));
    c2.roundtrip(&mut comp);
    assert_eq!(c2.data.configures.last().unwrap().width, 300);
    assert!(!comp.state().interactive_resize_active);
    // Pointer is still positioned on the divider at x=700, so hover cursor stays EwResize.
    assert_eq!(
        comp.state().cursor_status,
        CursorImageStatus::Named(CursorIcon::EwResize)
    );
    // Moving away from the divider restores the default cursor.
    handle_pointer_motion_at(comp.state_mut(), Point::from((200.0, 400.0)), ts(210));
    assert_eq!(
        comp.state().cursor_status,
        CursorImageStatus::default_named()
    );
}

#[test]
fn mod_left_drag_moves_floating_and_repositions_tiled_with_drop_preview() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let _w1 = c1.spawn_mapped_window(&mut comp, None);
    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);

    let win1_id: WindowId = comp.state().core.windows.keys().next().unwrap();
    let win2_id: WindowId = comp.state().core.windows.keys().nth(1).unwrap();

    // Part A: `Mod4 + left-drag` on a tiled window (win1 on left -> drop on center of win2 on right => Swap).
    let before = compute_layout(&comp.state().core, mid).unwrap();
    let r1_before = before
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(win1_id))
        .unwrap()
        .frame_rect;
    let r2_before = before
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(win2_id))
        .unwrap()
        .frame_rect;
    assert_eq!(r1_before.x, 0);
    assert_eq!(r2_before.x, 500);

    // Move to win1, hold Mod4, press left button, drag to center of win2.
    handle_pointer_motion_at(comp.state_mut(), Point::from((250.0, 400.0)), ts(100));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(105),
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(110));
    handle_pointer_motion_at(comp.state_mut(), Point::from((750.0, 400.0)), ts(120));

    // Drop-zone preview rect should cover win2's frame_rect (Swap placement).
    assert_eq!(
        comp.state().pointer.drop_preview_rect_for_monitor(mid),
        Some(r2_before)
    );

    // Release -> RepositionNode swaps win1 and win2!
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(130));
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

    let after = compute_layout(&comp.state().core, mid).unwrap();
    let r1_after = after
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(win1_id))
        .unwrap()
        .frame_rect;
    let r2_after = after
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(win2_id))
        .unwrap()
        .frame_rect;
    assert_eq!(
        r1_after.x, 500,
        "win1 should have swapped to the right half"
    );
    assert_eq!(r2_after.x, 0, "win2 should have swapped to the left half");

    // Part B: Toggle win1 floating, then `Mod4 + left-drag` moves it via MoveFloating,
    // and `Mod4 + right-drag` resizes it via SetFloatingRect.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating { target: None })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win1_id,
            rect: Rect::new(100, 100, 300, 200),
        })
        .unwrap();
    assert_eq!(
        comp.state().core.windows[win1_id].floating_rect,
        Rect::new(100, 100, 300, 200)
    );

    // `Mod4 + left-drag` by (+50, +40).
    handle_pointer_motion_at(comp.state_mut(), Point::from((200.0, 200.0)), ts(200));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(205),
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(210));
    handle_pointer_motion_at(comp.state_mut(), Point::from((250.0, 240.0)), ts(220));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(230));
    assert_eq!(
        comp.state().core.windows[win1_id].floating_rect,
        Rect::new(150, 140, 300, 200)
    );

    // `Mod4 + right-drag` from bottom-right quadrant by (+80, +60) => size becomes 380x260.
    handle_pointer_motion_at(comp.state_mut(), Point::from((400.0, 300.0)), ts(240));
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Pressed, ts(250));
    handle_pointer_motion_at(comp.state_mut(), Point::from((480.0, 360.0)), ts(260));
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Released, ts(270));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(275),
    );
    assert_eq!(
        comp.state().core.windows[win1_id].floating_rect,
        Rect::new(150, 140, 380, 260)
    );
}

#[test]
fn mod_right_drag_resizes_tiled_split_and_edge_drop_resplits_tree() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let _w1 = c1.spawn_mapped_window(&mut comp, None);
    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);

    let win1_id: WindowId = comp.state().core.windows.keys().next().unwrap();
    let win2_id: WindowId = comp.state().core.windows.keys().nth(1).unwrap();

    // `Mod4 + right-drag` on win1 by (+150, 0) changes horizontal split ratio from 0.5 to 0.65.
    handle_pointer_motion_at(comp.state_mut(), Point::from((250.0, 400.0)), ts(100));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(105),
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Pressed, ts(110));
    handle_pointer_motion_at(comp.state_mut(), Point::from((400.0, 400.0)), ts(120));
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Released, ts(130));

    let layout = compute_layout(&comp.state().core, mid).unwrap();
    let r1 = layout
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(win1_id))
        .unwrap()
        .frame_rect;
    assert_eq!(r1.width, 650);

    // `Mod4 + left-drag` win1 onto the bottom edge of win2 -> vertical split (win1 below win2).
    handle_pointer_motion_at(comp.state_mut(), Point::from((200.0, 400.0)), ts(200));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(210));
    handle_pointer_motion_at(comp.state_mut(), Point::from((800.0, 760.0)), ts(220));
    let preview = comp.state().pointer.drop_preview_rect_for_monitor(mid);
    assert!(
        preview.is_some_and(|p| p.y > 0 && p.height == 400),
        "expected bottom-half drop preview rect, got {preview:?}"
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(230));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(235),
    );

    let after = compute_layout(&comp.state().core, mid).unwrap();
    let r1_after = after
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(win1_id))
        .unwrap()
        .frame_rect;
    let r2_after = after
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(win2_id))
        .unwrap()
        .frame_rect;
    assert_eq!(r2_after.y, 0);
    assert_eq!(r1_after.y, 400);
    assert_eq!(r1_after.width, 1000);
    assert_eq!(r2_after.width, 1000);
}

#[test]
fn interactive_resize_not_starved_by_unacked_pre_drag_configures() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    let _mid = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let _w1 = c1.spawn_mapped_window(&mut comp, None);
    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);

    // Intentionally do NOT ack post-split/unfocus configures before starting `Mod4 + right-drag`
    // on unfocused win1 (which also sends pre-drag `Activated` focus configures to win1 and win2).
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    c1.data.configures.clear();
    c2.data.configures.clear();

    handle_pointer_motion_at(comp.state_mut(), Point::from((250.0, 400.0)), ts(100));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(105),
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Pressed, ts(110));

    // Flush the focus-change configures triggered by PointerFocusWindow on press, then clear.
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    c1.data.configures.clear();
    c2.data.configures.clear();

    // Send 10 rapid resize motions without acking anything.
    for step in 1..=10 {
        let x = 250.0 + f64::from(step) * 15.0; // ends at +150px => ratio 0.65 (650 / 350)
        handle_pointer_motion_at(
            comp.state_mut(),
            Point::from((x, 400.0)),
            ts(110 + step as u32),
        );
    }
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);

    // Both windows must immediately receive their first resize configure (no starvation),
    // and subsequent 9 motions must be coalesced to 1 in flight per window.
    assert_eq!(
        c1.data.configures.len(),
        1,
        "win1 must receive first resize configure without starvation"
    );
    assert_eq!(
        c2.data.configures.len(),
        1,
        "win2 must receive first resize configure without starvation"
    );

    // Releasing the button flushes the final coalesced sizes (650 / 350).
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Released, ts(200));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(205),
    );
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    assert_eq!(c1.data.configures.last().unwrap().width, 650);
    assert_eq!(c2.data.configures.last().unwrap().width, 350);
    assert!(comp.state().in_flight_configures.is_empty());
}

#[test]
fn destroying_window_mid_drag_cancels_grab_and_clears_state() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    // Part A: Destroying the dragged window during `RepositionTiled` clears grab & drop preview.
    let mut c1 = TestClient::connect(&mut comp);
    let (s1, xdg1, t1, _p1, _b1) = c1.spawn_mapped_window(&mut comp, None);
    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);

    handle_pointer_motion_at(comp.state_mut(), Point::from((250.0, 400.0)), ts(100));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(105),
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(110));
    handle_pointer_motion_at(comp.state_mut(), Point::from((750.0, 400.0)), ts(120));
    assert!(comp.state().pointer.grab.is_some());
    assert!(
        comp.state()
            .pointer
            .drop_preview_rect_for_monitor(mid)
            .is_some()
    );

    // Destroy dragged toplevel mid-drag.
    t1.destroy();
    xdg1.destroy();
    s1.destroy();
    c1.roundtrip(&mut comp);

    assert!(
        comp.state().pointer.grab.is_none(),
        "destroying dragged window must cancel RepositionTiled grab"
    );
    assert_eq!(
        comp.state().pointer.drop_preview_rect_for_monitor(mid),
        None,
        "drop preview must be cleared when dragged window is destroyed"
    );
    assert_eq!(
        comp.state().cursor_status,
        CursorImageStatus::default_named()
    );

    // Release Mod4 + left button cleanly.
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(130));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(135),
    );

    // Part B: Destroying a tiled window during direct split-divider drag (collapsing the split)
    // cancels the grab and clears `interactive_resize_active`.
    let mut c3 = TestClient::connect(&mut comp);
    let (s3, xdg3, t3, _p3, _b3) = c3.spawn_mapped_window(&mut comp, None);

    let layout = compute_layout(&comp.state().core, mid).unwrap();
    assert_eq!(layout.dividers.len(), 1);
    let div = &layout.dividers[0];
    let div_pos = Point::<f64, Logical>::from((
        f64::from(div.rect.x + div.rect.width / 2),
        f64::from(div.rect.y + div.rect.height / 2),
    ));
    handle_pointer_motion_at(comp.state_mut(), div_pos, ts(200));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(210));
    assert!(comp.state().interactive_resize_active);
    assert!(comp.state().pointer.grab.is_some());

    t3.destroy();
    xdg3.destroy();
    s3.destroy();
    c3.roundtrip(&mut comp);

    assert!(
        comp.state().pointer.grab.is_none(),
        "collapsing split must cancel SplitDivider grab"
    );
    assert!(
        !comp.state().interactive_resize_active,
        "interactive_resize_active must be cleared when split collapses"
    );
    assert_eq!(
        comp.state().cursor_status,
        CursorImageStatus::default_named()
    );

    // Part C: Unmatched `Mod4 + right-click` on a single tiled window (no split ancestor)
    // must not leak `ButtonState::Released` to the focused client.
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(220));
    c2.roundtrip(&mut comp);
    c2.data.pointer_buttons.clear();

    handle_pointer_motion_at(comp.state_mut(), Point::from((500.0, 400.0)), ts(300));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(305),
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Pressed, ts(310));
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Released, ts(320));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(325),
    );
    c2.roundtrip(&mut comp);
    assert!(
        c2.data.pointer_buttons.is_empty(),
        "intercepted Mod4+right-click must not leak press or release to client"
    );
}

#[test]
fn vt_switch_keysym_sets_pending_vt_without_leaking_to_client() {
    const KEY_LEFTCTRL: u32 = 29 + 8;
    const KEY_F2: u32 = 60 + 8;
    const KEY_F12: u32 = 88 + 8;

    let mut comp = HeadlessCompositor::new(Config::default());
    let _mid = comp.add_output("DP-1", (1200, 800), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);
    client.data.received_keys.clear();

    assert_eq!(comp.state().pending_vt_switch, None);

    // Press Ctrl+Alt+F2 -> XF86Switch_VT_2
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTCTRL),
        KeyState::Pressed,
        ts(100),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTALT),
        KeyState::Pressed,
        ts(105),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_F2),
        KeyState::Pressed,
        ts(110),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_F2),
        KeyState::Released,
        ts(120),
    );
    assert_eq!(comp.state().pending_vt_switch, Some(2));

    // Also verify Ctrl+Alt+F12 -> XF86Switch_VT_12
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_F12),
        KeyState::Pressed,
        ts(130),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_F12),
        KeyState::Released,
        ts(140),
    );
    assert_eq!(comp.state().pending_vt_switch, Some(12));

    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTALT),
        KeyState::Released,
        ts(145),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTCTRL),
        KeyState::Released,
        ts(150),
    );
    client.roundtrip(&mut comp);

    // Neither F2 (evdev 60) nor F12 (evdev 88) press or release may leak to the focused client.
    let leaked: Vec<_> = client
        .data
        .received_keys
        .iter()
        .copied()
        .filter(|(code, _)| *code == 60 || *code == 88)
        .collect();
    assert!(
        leaked.is_empty(),
        "VT switch function keys must not leak to focused Wayland client: {leaked:?}"
    );
}

#[test]
fn lid_switch_toggle_dispatches_lid_close_and_lid_open_actions() {
    let mut cfg = Config::default();
    cfg.switches.lid_close = Some(ShellAction::OutputDisable {
        name: "eDP-1".to_string(),
    });
    cfg.switches.lid_open = Some(ShellAction::OutputEnable {
        name: "eDP-1".to_string(),
    });

    let mut comp = HeadlessCompositor::new(cfg);
    assert!(!comp.state().output_config_dirty);
    assert!(comp.state().output_enabled_overrides.is_empty());

    // Lid closed (`SwitchState::On`) -> disables `eDP-1` and marks output config dirty.
    handle_switch_toggle(comp.state_mut(), Switch::Lid, SwitchState::On);
    assert_eq!(
        comp.state().output_enabled_overrides.get("eDP-1"),
        Some(&false)
    );
    assert!(comp.state().output_config_dirty);

    // Reset dirty flag as a backend would after reconciling.
    comp.state_mut().output_config_dirty = false;

    // Lid opened (`SwitchState::Off`) -> re-enables `eDP-1` and marks output config dirty.
    handle_switch_toggle(comp.state_mut(), Switch::Lid, SwitchState::Off);
    assert_eq!(
        comp.state().output_enabled_overrides.get("eDP-1"),
        Some(&true)
    );
    assert!(comp.state().output_config_dirty);
}

#[test]
fn numlock_applied_on_init_and_reload_marks_dirty_flags() {
    let mut cfg = Config::default();
    cfg.input.keyboard.numlock = true;

    let mut comp = HeadlessCompositor::new(cfg);
    let kb = comp
        .state()
        .seat
        .get_keyboard()
        .expect("seat keyboard must exist");
    assert!(
        kb.modifier_state().num_lock,
        "initial numlock=true must activate NumLock on seat keyboard"
    );
    assert!(!comp.state().output_config_dirty);
    assert!(!comp.state().input_config_dirty);

    let mut reloaded = Config::default();
    reloaded.input.keyboard.numlock = false;
    config_reload::apply_config(comp.state_mut(), reloaded);

    assert!(
        !kb.modifier_state().num_lock,
        "reloading with numlock=false must clear NumLock on seat keyboard"
    );
    assert!(comp.state().output_config_dirty);
    assert!(comp.state().input_config_dirty);
}

#[test]
fn quasi_mode_latch_visual_resize_and_unified_pointer_gestures() {
    const KEY_U: u32 = 22 + 8;
    const KEY_D: u32 = 32 + 8;
    const KEY_L: u32 = 38 + 8;
    const KEY_V: u32 = 47 + 8;

    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../leaf-config/tests/fixtures/full-config.kdl");
    let mut cfg = leaf_config::load_from_path(&fixture).expect("load full-config.kdl");
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let _mid = comp.add_output("DP-1", (1200, 800), 1.0, (0, 0));

    // Spawn 3 tiled windows A, B, C in a horizontal strip H[A, B, C] (400px each).
    let mut c1 = TestClient::connect(&mut comp);
    let _w1 = c1.spawn_mapped_window(&mut comp, None);
    comp.state_mut()
        .apply_core_action(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);
    comp.state_mut()
        .apply_core_action(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let mut c3 = TestClient::connect(&mut comp);
    let _w3 = c3.spawn_mapped_window(&mut comp, None);

    let ws_id = comp.state().core.active_or_fallback_workspace();
    let root = comp.state().core.workspaces[ws_id].root.unwrap();

    let tap = |comp: &mut HeadlessCompositor, kc: u32, t: u32| {
        handle_key_event(comp.state_mut(), Keycode::new(kc), KeyState::Pressed, ts(t));
        handle_key_event(
            comp.state_mut(),
            Keycode::new(kc),
            KeyState::Released,
            ts(t + 5),
        );
    };

    // 1. Hold Mod4 -> Quasi-Normal active; elevate with `u`; release Mod4 -> exits & collapses to leaf.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(10),
    );
    assert_eq!(comp.state().keybinds.current_mode(), "layout");
    assert!(comp.state().keybinds.quasi_active);

    tap(&mut comp, KEY_U, 20);
    assert_eq!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(root))
    );

    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(30),
    );
    assert_eq!(comp.state().keybinds.current_mode(), "default");
    assert!(!comp.state().keybinds.quasi_active);
    assert_ne!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(root)),
        "releasing Mod4 must collapse elevated Split selection back to MRU leaf"
    );

    // 2. Hold Mod4, mark with Space, elevate with `u`, press Esc to LATCH, then release Mod4.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(40),
    );
    tap(&mut comp, KEY_SPACE, 50);
    let marked = comp.state().core.mark.expect("Space should set Mark");
    tap(&mut comp, KEY_U, 60);
    tap(&mut comp, KEY_ESC, 70);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(80),
    );
    assert_eq!(comp.state().keybinds.current_mode(), "layout");
    assert!(
        !comp.state().keybinds.quasi_active,
        "Esc in Quasi-Normal must latch into hands-free Normal"
    );
    assert_eq!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(root)),
        "latching must preserve elevated Split selection"
    );
    assert_eq!(comp.state().core.mark, Some(marked));

    // 3. In Latched Normal: step down (`d`), move west to A (`h`, `h`), enter Visual (`v`),
    //    extend east (`l`) -> TiledSlice [0..2], step back (`Esc`) -> normal, enter Resize (`Shift+r`),
    //    step back (`Esc`) -> normal, step back (`Esc`) -> default (Mark STILL persists!).
    tap(&mut comp, KEY_D, 90);
    tap(&mut comp, KEY_H, 100);
    tap(&mut comp, KEY_H, 110);
    tap(&mut comp, KEY_V, 120);
    assert_eq!(comp.state().keybinds.current_mode(), "visual");
    assert!(comp.state().core.workspaces[ws_id].visual_anchor.is_some());
    tap(&mut comp, KEY_L, 130);
    assert_eq!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledSlice {
            parent: root,
            start: 0,
            end: 2,
        })
    );
    tap(&mut comp, KEY_ESC, 140);
    assert_eq!(comp.state().keybinds.current_mode(), "layout");
    assert!(comp.state().core.workspaces[ws_id].visual_anchor.is_none());

    // Enter Resize mode via Shift+z.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTSHIFT),
        KeyState::Pressed,
        ts(150),
    );
    tap(&mut comp, KEY_Z, 155);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTSHIFT),
        KeyState::Released,
        ts(165),
    );
    assert_eq!(comp.state().keybinds.current_mode(), "resize");
    assert!(comp.state().core.workspaces[ws_id].resize_edge.is_some());

    tap(&mut comp, KEY_ESC, 175);
    assert_eq!(comp.state().keybinds.current_mode(), "layout");
    assert!(comp.state().core.workspaces[ws_id].resize_edge.is_none());

    tap(&mut comp, KEY_ESC, 185);
    assert_eq!(comp.state().keybinds.current_mode(), "default");
    assert_eq!(
        comp.state().core.mark,
        Some(marked),
        "Mark must persist in Passthrough mode"
    );

    // 4. Unified mouse gestures in Latched Normal (no Mod4 held!):
    dispatch_shell_action(comp.state_mut(), ShellAction::LatchNormal).unwrap();
    assert_eq!(comp.state().keybinds.current_mode(), "layout");

    // Scroll up -> FocusParent (root), scroll down -> FocusChild (leaf).
    assert!(handle_pointer_scroll(comp.state_mut(), -15.0));
    assert_eq!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(root))
    );
    assert!(handle_pointer_scroll(comp.state_mut(), 15.0));
    assert_ne!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(root))
    );

    // Middle-click on A (x=100, y=400) toggles Mark onto A.
    handle_pointer_motion_at(comp.state_mut(), Point::from((100.0, 400.0)), ts(200));
    handle_pointer_button_raw(comp.state_mut(), BTN_MIDDLE, ButtonState::Pressed, ts(210));
    handle_pointer_button_raw(comp.state_mut(), BTN_MIDDLE, ButtonState::Released, ts(220));
    let a_mark = comp.state().core.mark.expect("middle-click should mark A");
    assert_ne!(a_mark, marked);

    // Shift + left-drag from A (x=100) to B (x=500) -> marquee selects TiledSlice [0..2]!
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTSHIFT),
        KeyState::Pressed,
        ts(230),
    );
    handle_pointer_motion_at(comp.state_mut(), Point::from((100.0, 400.0)), ts(235));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(240));
    handle_pointer_motion_at(comp.state_mut(), Point::from((500.0, 400.0)), ts(250));
    assert!(
        comp.state()
            .pointer
            .marquee_preview_rect_for_monitor(_mid)
            .is_some()
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(260));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTSHIFT),
        KeyState::Released,
        ts(265),
    );
    assert_eq!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledSlice {
            parent: root,
            start: 0,
            end: 2,
        })
    );

    // 5. Safety reset: config reload while in Latched Normal with elevated TiledSlice must
    //    reset to "default" AND collapse the elevated selection back to a leaf (preserving Mark).
    let reloaded = comp.state().config.clone();
    config_reload::apply_config(comp.state_mut(), reloaded);
    assert_eq!(comp.state().keybinds.current_mode(), "default");
    assert!(!comp.state().keybinds.quasi_active);
    assert!(matches!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(nid)) if comp.state().core.nodes[nid].is_leaf()
    ));
    assert_eq!(comp.state().core.mark, Some(a_mark));

    // 6. Auto-latching submodes from Quasi-Layout: `Mod4+z` (Resize) and `Mod4+v` (Visual)
    //    must stay latched after releasing `Mod4`, until `Esc` steps back out.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(270),
    );
    assert_eq!(comp.state().keybinds.current_mode(), "layout");
    assert!(comp.state().keybinds.quasi_active);
    tap(&mut comp, KEY_Z, 280);
    assert_eq!(comp.state().keybinds.current_mode(), "resize");
    assert!(!comp.state().keybinds.quasi_active);
    // Releasing Mod4 must stay in latched Resize mode!
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(290),
    );
    assert_eq!(comp.state().keybinds.current_mode(), "resize");
    assert!(comp.state().core.workspaces[ws_id].resize_edge.is_some());
    tap(&mut comp, KEY_ESC, 300);
    assert_eq!(comp.state().keybinds.current_mode(), "layout");
    tap(&mut comp, KEY_ESC, 310);
    assert_eq!(comp.state().keybinds.current_mode(), "default");

    // Same for `Mod4+v` (Visual): even tapping `l` while Mod4 is still held works, and releasing
    // Mod4 keeps Visual mode latched.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(320),
    );
    tap(&mut comp, KEY_V, 330);
    assert_eq!(comp.state().keybinds.current_mode(), "visual");
    assert!(!comp.state().keybinds.quasi_active);
    tap(&mut comp, KEY_L, 340);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(350),
    );
    assert_eq!(comp.state().keybinds.current_mode(), "visual");
    assert!(comp.state().core.workspaces[ws_id].visual_anchor.is_some());
    tap(&mut comp, KEY_ESC, 360);
    assert_eq!(comp.state().keybinds.current_mode(), "layout");
    tap(&mut comp, KEY_ESC, 370);
    assert_eq!(comp.state().keybinds.current_mode(), "default");
}
