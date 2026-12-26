//! Headless synthetic keyboard, pointer, switch, and quasi-mode input integration tests.

mod common;

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use common::{create_shm_buffer, ipc_request, poll_until, roundtrip_client, unique_temp_path};
use leaf::HeadlessCompositor;
use leaf::config_reload;
use leaf::input::gestures::{
    handle_gesture_hold_begin_raw, handle_gesture_hold_end_raw, handle_gesture_pinch_begin_raw,
    handle_gesture_pinch_end_raw, handle_gesture_pinch_update_raw, handle_gesture_swipe_begin_raw,
    handle_gesture_swipe_end_raw, handle_gesture_swipe_update_raw,
};
use leaf::input::keybinds::handle_key_event;
use leaf::input::pointer::{
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, PointerLeafTarget, handle_pointer_axis_raw,
    handle_pointer_button_raw, handle_pointer_motion_at, handle_pointer_motion_relative,
    handle_pointer_scroll, monitor_at,
};
use leaf::input::tablet::{
    handle_tablet_tool_axis_raw, handle_tablet_tool_button_raw, handle_tablet_tool_proximity_raw,
    handle_tablet_tool_tip_raw, map_tablet_normalized, resolve_tablet_monitor,
};
use leaf::input::touch::{
    handle_touch_cancel, handle_touch_down_raw, handle_touch_frame, handle_touch_motion_raw,
    handle_touch_up_raw, map_touch_normalized, resolve_touch_monitor,
};
use leaf::input::{dispatch_shell_action, handle_switch_toggle};
use leaf::ipc;
use leaf::state::PointerFocusTarget;
use leaf_config::{
    Config, DeviceInputMatcher, DeviceInputOverrides, DeviceInputRule, InputDeviceType, KeyChord,
    Keybind, ModeConfig, Modifier, SwipeBinding, SwipeDirection, WarpCursorMode,
};
use leaf_core::{
    CoreAction, Direction, FocusDirection, FocusTarget, LeafContent, MonitorTarget, NodeKind, Rect,
    WindowId, compute_layout,
};
use leaf_ipc::{IpcEvent, Query, Request, ResponseData, ShellAction, XkbLayoutTarget};
use smithay::backend::input::{
    AxisRelativeDirection, AxisSource, ButtonState, InputTime, KeyState, ProximityState, Switch,
    SwitchState, TabletToolCapabilities, TabletToolDescriptor, TabletToolTipState, TabletToolType,
    TouchSlot,
};
use smithay::input::dnd::{DndGrabHandler, DndTarget};
use smithay::input::keyboard::{Keycode, keysyms};
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::input::tablet::tool::AxisFrame as TabletAxisFrame;
use smithay::input::tablet::{TabletDescriptor, TabletSeatTrait};
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::protocol::wl_touch::{self, WlTouch};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
    self, ExtSessionLockSurfaceV1,
};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1;
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::{
    self, ZwpKeyboardShortcutsInhibitorV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_confined_pointer_v1::{
    self, ZwpConfinedPointerV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_locked_pointer_v1::{
    self, ZwpLockedPointerV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::{
    Lifetime, ZwpPointerConstraintsV1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_hold_v1::{
    self, ZwpPointerGestureHoldV1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_pinch_v1::{
    self, ZwpPointerGesturePinchV1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_swipe_v1::{
    self, ZwpPointerGestureSwipeV1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use wayland_protocols::wp::relative_pointer::zv1::client::zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1;
use wayland_protocols::wp::relative_pointer::zv1::client::zwp_relative_pointer_v1::{
    self, ZwpRelativePointerV1,
};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_manager_v2::ZwpTabletManagerV2;
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_seat_v2::{self, ZwpTabletSeatV2};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_tool_v2::{self, ZwpTabletToolV2};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_v2::{self, ZwpTabletV2};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

// XKB keycodes (evdev + 8) for standard US QWERTY layout.
const KEY_ESC: u32 = 1 + 8;
const KEY_R: u32 = 19 + 8;
const KEY_T: u32 = 20 + 8;
const KEY_P: u32 = 25 + 8;
const KEY_ENTER: u32 = 28 + 8;
const KEY_LEFTCTRL: u32 = 29 + 8;
const KEY_A: u32 = 30 + 8;
const KEY_H: u32 = 35 + 8;
const KEY_LEFTSHIFT: u32 = 42 + 8;
const KEY_Z: u32 = 44 + 8;
const KEY_X: u32 = 45 + 8;
const KEY_LEFTALT: u32 = 56 + 8;
const KEY_SPACE: u32 = 57 + 8;
const KEY_F1: u32 = 59 + 8;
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
    output: Option<WlOutput>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    touch: Option<WlTouch>,
    wm_base: Option<XdgWmBase>,
    pointer_constraints: Option<ZwpPointerConstraintsV1>,
    pointer_gestures: Option<ZwpPointerGesturesV1>,
    relative_pointer_manager: Option<ZwpRelativePointerManagerV1>,
    tablet_manager: Option<ZwpTabletManagerV2>,
    tablet_seat: Option<ZwpTabletSeatV2>,
    tablets: Vec<ZwpTabletV2>,
    tablet_tools: Vec<ZwpTabletToolV2>,
    shortcuts_inhibit_manager: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    session_lock_manager: Option<ExtSessionLockManagerV1>,

    pending_width: i32,
    pending_height: i32,
    configures: Vec<ToplevelConfigure>,
    toplevel_close_count: usize,
    received_keys: Vec<(u32, wl_keyboard::KeyState)>,
    received_modifier_groups: Vec<u32>,
    keyboard_enters: usize,
    keyboard_leaves: usize,
    pointer_enter_serial: Option<u32>,
    pointer_enter_coords: Vec<(f64, f64)>,
    pointer_motion_coords: Vec<(f64, f64)>,
    pointer_buttons: Vec<(u32, wl_pointer::ButtonState)>,
    pointer_axes: Vec<(wl_pointer::Axis, f64)>,
    pointer_axis_v120: Vec<(wl_pointer::Axis, i32)>,
    relative_motions: Vec<(f64, f64, f64, f64)>,
    touch_downs: Vec<(i32, f64, f64)>,
    touch_motions: Vec<(i32, f64, f64)>,
    touch_ups: Vec<i32>,
    touch_frames: usize,
    touch_cancels: usize,
    swipe_begins: Vec<u32>,
    swipe_updates: Vec<(f64, f64)>,
    swipe_ends: Vec<bool>,
    pinch_begins: Vec<u32>,
    pinch_updates: Vec<(f64, f64, f64, f64)>,
    pinch_ends: Vec<bool>,
    hold_begins: Vec<u32>,
    hold_ends: Vec<bool>,
    tablet_names: Vec<String>,
    tablet_done_count: usize,
    tablet_removed_count: usize,
    tablet_proximity_ins: Vec<u32>,
    tablet_proximity_outs: usize,
    tablet_motions: Vec<(f64, f64)>,
    tablet_pressures: Vec<u32>,
    tablet_distances: Vec<u32>,
    tablet_tilts: Vec<(f64, f64)>,
    tablet_rotations: Vec<f64>,
    tablet_sliders: Vec<i32>,
    tablet_wheels: Vec<(f64, i32)>,
    tablet_downs: Vec<u32>,
    tablet_ups: usize,
    tablet_buttons: Vec<(u32, zwp_tablet_tool_v2::ButtonState)>,
    tablet_frames: usize,
    locked_events: usize,
    unlocked_events: usize,
    confined_events: usize,
    unconfined_events: usize,
    shortcuts_inhibit_active_events: usize,
    shortcuts_inhibit_inactive_events: usize,
    session_locked: bool,
    lock_surface_configures: Vec<(u32, u32, u32)>,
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
                "wl_output" => {
                    if state.output.is_none() {
                        state.output = Some(registry.bind(name, version.min(4), qh, ()));
                    }
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "zwp_pointer_constraints_v1" => {
                    state.pointer_constraints = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_pointer_gestures_v1" => {
                    state.pointer_gestures = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zwp_relative_pointer_manager_v1" => {
                    state.relative_pointer_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_tablet_manager_v2" => {
                    state.tablet_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                    state.shortcuts_inhibit_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    state.session_lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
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
            if caps.contains(wl_seat::Capability::Touch) && state.touch.is_none() {
                state.touch = Some(seat.get_touch(qh, ()));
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
        match event {
            wl_keyboard::Event::Enter { .. } => {
                state.keyboard_enters += 1;
            }
            wl_keyboard::Event::Leave { .. } => {
                state.keyboard_leaves += 1;
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(kstate),
                ..
            } => {
                state.received_keys.push((key, kstate));
            }
            wl_keyboard::Event::Modifiers { group, .. } => {
                state.received_modifier_groups.push(group);
            }
            _ => {}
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
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_enter_serial = Some(serial);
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
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                state.pointer_axes.push((axis, value));
            }
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(axis),
                value120,
            } => {
                state.pointer_axis_v120.push((axis, value120));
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
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                state.pending_width = width;
                state.pending_height = height;
            }
            xdg_toplevel::Event::Close => {
                state.toplevel_close_count += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion {
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
            ..
        } = event
        {
            state
                .relative_motions
                .push((dx, dy, dx_unaccel, dy_unaccel));
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_locked_pointer_v1::Event::Locked => state.locked_events += 1,
            zwp_locked_pointer_v1::Event::Unlocked => state.unlocked_events += 1,
            _ => {}
        }
    }
}

impl Dispatch<ZwpConfinedPointerV1, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_confined_pointer_v1::Event::Confined => state.confined_events += 1,
            zwp_confined_pointer_v1::Event::Unconfined => state.unconfined_events += 1,
            _ => {}
        }
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => {
                state.shortcuts_inhibit_active_events += 1;
            }
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => {
                state.shortcuts_inhibit_inactive_events += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => state.session_locked = true,
            ext_session_lock_v1::Event::Finished => state.session_locked = false,
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for InputClientData {
    fn event(
        state: &mut Self,
        lock_surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            lock_surface.ack_configure(serial);
            state.lock_surface_configures.push((serial, width, height));
        }
    }
}

impl Dispatch<WlTouch, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down { id, x, y, .. } => {
                state.touch_downs.push((id, x, y));
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                state.touch_motions.push((id, x, y));
            }
            wl_touch::Event::Up { id, .. } => {
                state.touch_ups.push(id);
            }
            wl_touch::Event::Frame => {
                state.touch_frames += 1;
            }
            wl_touch::Event::Cancel => {
                state.touch_cancels += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGestureSwipeV1, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGestureSwipeV1,
        event: zwp_pointer_gesture_swipe_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_swipe_v1::Event::Begin { fingers, .. } => {
                state.swipe_begins.push(fingers);
            }
            zwp_pointer_gesture_swipe_v1::Event::Update { dx, dy, .. } => {
                state.swipe_updates.push((dx, dy));
            }
            zwp_pointer_gesture_swipe_v1::Event::End { cancelled, .. } => {
                state.swipe_ends.push(cancelled != 0);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { fingers, .. } => {
                state.pinch_begins.push(fingers);
            }
            zwp_pointer_gesture_pinch_v1::Event::Update {
                dx,
                dy,
                scale,
                rotation,
                ..
            } => {
                state.pinch_updates.push((dx, dy, scale, rotation));
            }
            zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                state.pinch_ends.push(cancelled != 0);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGestureHoldV1, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGestureHoldV1,
        event: zwp_pointer_gesture_hold_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_hold_v1::Event::Begin { fingers, .. } => {
                state.hold_begins.push(fingers);
            }
            zwp_pointer_gesture_hold_v1::Event::End { cancelled, .. } => {
                state.hold_ends.push(cancelled != 0);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTabletSeatV2, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpTabletSeatV2,
        event: zwp_tablet_seat_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_tablet_seat_v2::Event::TabletAdded { id } => {
                state.tablets.push(id);
            }
            zwp_tablet_seat_v2::Event::ToolAdded { id } => {
                state.tablet_tools.push(id);
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(InputClientData, ZwpTabletSeatV2, [
        zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, ()),
        zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, ()),
    ]);
}

impl Dispatch<ZwpTabletV2, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpTabletV2,
        event: zwp_tablet_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_tablet_v2::Event::Name { name } => state.tablet_names.push(name),
            zwp_tablet_v2::Event::Done => state.tablet_done_count += 1,
            zwp_tablet_v2::Event::Removed => state.tablet_removed_count += 1,
            _ => {}
        }
    }
}

impl Dispatch<ZwpTabletToolV2, ()> for InputClientData {
    fn event(
        state: &mut Self,
        _: &ZwpTabletToolV2,
        event: zwp_tablet_tool_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_tablet_tool_v2::Event::ProximityIn { serial, .. } => {
                state.tablet_proximity_ins.push(serial);
            }
            zwp_tablet_tool_v2::Event::ProximityOut => {
                state.tablet_proximity_outs += 1;
            }
            zwp_tablet_tool_v2::Event::Motion { x, y } => {
                state.tablet_motions.push((x, y));
            }
            zwp_tablet_tool_v2::Event::Pressure { pressure } => {
                state.tablet_pressures.push(pressure);
            }
            zwp_tablet_tool_v2::Event::Distance { distance } => {
                state.tablet_distances.push(distance);
            }
            zwp_tablet_tool_v2::Event::Tilt { tilt_x, tilt_y } => {
                state.tablet_tilts.push((tilt_x, tilt_y));
            }
            zwp_tablet_tool_v2::Event::Rotation { degrees } => {
                state.tablet_rotations.push(degrees);
            }
            zwp_tablet_tool_v2::Event::Slider { position } => {
                state.tablet_sliders.push(position);
            }
            zwp_tablet_tool_v2::Event::Wheel { degrees, clicks } => {
                state.tablet_wheels.push((degrees, clicks));
            }
            zwp_tablet_tool_v2::Event::Down { serial } => {
                state.tablet_downs.push(serial);
            }
            zwp_tablet_tool_v2::Event::Up => {
                state.tablet_ups += 1;
            }
            zwp_tablet_tool_v2::Event::Button {
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                state.tablet_buttons.push((button, btn_state));
            }
            zwp_tablet_tool_v2::Event::Frame { .. } => {
                state.tablet_frames += 1;
            }
            _ => {}
        }
    }
}

delegate_noop!(InputClientData: ignore WlCompositor);
delegate_noop!(InputClientData: ignore WlOutput);
delegate_noop!(InputClientData: ignore WlRegion);
delegate_noop!(InputClientData: ignore WlSurface);
delegate_noop!(InputClientData: ignore WlShm);
delegate_noop!(InputClientData: ignore WlShmPool);
delegate_noop!(InputClientData: ignore WlBuffer);
delegate_noop!(InputClientData: ignore ZwpPointerConstraintsV1);
delegate_noop!(InputClientData: ignore ZwpPointerGesturesV1);
delegate_noop!(InputClientData: ignore ZwpRelativePointerManagerV1);
delegate_noop!(InputClientData: ignore ZwpTabletManagerV2);
delegate_noop!(InputClientData: ignore ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(InputClientData: ignore ExtSessionLockManagerV1);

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
        roundtrip_client(&self.conn, &mut self.queue, &mut self.data, comp, 4);
    }

    fn create_shm_buffer(&self, width: i32, height: i32) -> (WlShmPool, WlBuffer) {
        let shm = self.data.shm.as_ref().expect("wl_shm not bound");
        create_shm_buffer(shm, &self.qh, width, height)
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
            allow_when_inhibited: false,
            repeat: false,
        },
        Keybind {
            chord: KeyChord::parse("Mod4+l").unwrap(),
            action: ShellAction::Core(CoreAction::Focus {
                direction: FocusDirection::East,
            }),
            allow_when_locked: false,
            allow_when_inhibited: false,
            repeat: false,
        },
        Keybind {
            chord: KeyChord::parse("Mod4+Shift+t").unwrap(),
            action: ShellAction::Core(CoreAction::ToggleFloating { target: None }),
            allow_when_locked: false,
            allow_when_inhibited: false,
            repeat: false,
        },
        Keybind {
            chord: KeyChord::parse("Mod4+p").unwrap(),
            action: ShellAction::EnterMode {
                name: "split".into(),
            },
            allow_when_locked: false,
            allow_when_inhibited: false,
            repeat: false,
        },
        Keybind {
            chord: KeyChord::parse("Mod4+Space").unwrap(),
            action: ShellAction::EnterMode {
                name: "leader".into(),
            },
            allow_when_locked: false,
            allow_when_inhibited: false,
            repeat: false,
        },
    ];
    cfg.modes.insert(
        "split".into(),
        ModeConfig {
            name: "split".into(),
            one_shot: false,
            binds: vec![
                Keybind {
                    chord: KeyChord::parse("h").unwrap(),
                    action: ShellAction::Core(CoreAction::OpenReceptacle {
                        direction: Direction::West,
                    }),
                    allow_when_locked: false,
                    allow_when_inhibited: false,
                    repeat: false,
                },
                Keybind {
                    chord: KeyChord::parse("Escape").unwrap(),
                    action: ShellAction::EnterMode {
                        name: "default".into(),
                    },
                    allow_when_locked: false,
                    allow_when_inhibited: false,
                    repeat: false,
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
                    allow_when_inhibited: false,
                    repeat: false,
                },
                Keybind {
                    chord: KeyChord::parse("Escape").unwrap(),
                    action: ShellAction::EnterMode {
                        name: "default".into(),
                    },
                    allow_when_locked: false,
                    allow_when_inhibited: false,
                    repeat: false,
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

    // 4. Persistent mode: `Mod4+p` -> `"split"`, `h` opens a receptacle west, `x` swallowed, `Escape` -> `"default"`.
    comp.state_mut().ipc_events.clear();
    client1.data.received_keys.clear();
    press_chord(&mut comp, &[KEY_LEFTMETA], KEY_P, 400);
    assert_eq!(comp.state().keybinds.current_mode(), "split");
    assert!(comp.state().ipc_events.contains(&IpcEvent::ModeChanged {
        mode: "split".into()
    }));

    press_and_release(&mut comp, KEY_H, 450);
    let layout = compute_layout(&comp.state().core, mid).unwrap();
    assert!(
        layout
            .leaves
            .iter()
            .any(|l| matches!(l.content, LeafContent::Receptacle)),
        "split mode 'h' should open a receptacle"
    );
    assert_eq!(comp.state().keybinds.current_mode(), "split");

    // Unmatched key `x` in persistent mode must stay in mode and not leak to client.
    press_and_release(&mut comp, KEY_X, 500);
    client1.roundtrip(&mut comp);
    assert_eq!(comp.state().keybinds.current_mode(), "split");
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
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::OutputToggle {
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
        ShellAction::OutputToggle {
            name: "eDP-1".into(),
        },
    )
    .unwrap();
    assert_eq!(
        comp.state().output_enabled_overrides.get("eDP-1"),
        Some(&true)
    );

    let probe_path = unique_temp_path("spawn-probe", "txt");
    let probe_tmp = unique_temp_path("spawn-probe", "tmp");
    let _ = fs::remove_file(&probe_path);
    let _ = fs::remove_file(&probe_tmp);
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Spawn {
            argv: vec![
                "sh".into(),
                "-c".into(),
                format!(
                    "printf '%s|%s' \"$WAYLAND_DISPLAY\" \"$LEAF_SOCKET\" > '{}' && mv '{}' '{}'",
                    probe_tmp.display(),
                    probe_tmp.display(),
                    probe_path.display()
                ),
            ],
        },
    )
    .unwrap();
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            probe_path.exists()
        }),
        "timed out waiting for spawned process to atomically write env probe"
    );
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
    config_reload::apply_config(comp.state_mut(), reloaded).expect("apply_config");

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
    config_reload::apply_config(comp.state_mut(), reloaded).expect("apply_config");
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

#[test]
fn relative_pointer_receives_deltas_on_synthetic_motion() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1280, 800), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    assert!(client.data.relative_pointer_manager.is_some());
    assert!(client.data.pointer_constraints.is_some());

    let (_surface, _xdg, _top, _pool, _buf) = client.spawn_mapped_window(&mut comp, None);
    let pointer = client.data.pointer.clone().expect("wl_pointer");
    let rel_mgr = client
        .data
        .relative_pointer_manager
        .clone()
        .expect("zwp_relative_pointer_manager_v1");
    let _rel_ptr = rel_mgr.get_relative_pointer(&pointer, &client.qh, ());
    client.roundtrip(&mut comp);

    // Move pointer into the window first so it acquires pointer focus.
    handle_pointer_motion_at(comp.state_mut(), Point::from((300.0, 200.0)), ts(10));
    client.roundtrip(&mut comp);
    client.data.relative_motions.clear();

    // Inject unaccelerated relative motion (simulating libinput/udev backend).
    handle_pointer_motion_relative(
        comp.state_mut(),
        Point::from((12.5, -7.25)),
        Point::from((15.0, -9.0)),
        ts(20),
    );
    client.roundtrip(&mut comp);

    assert_eq!(client.data.relative_motions.len(), 1);
    let (dx, dy, dx_unaccel, dy_unaccel) = client.data.relative_motions[0];
    assert!((dx - 12.5).abs() < 0.01);
    assert!((dy - (-7.25)).abs() < 0.01);
    assert!((dx_unaccel - 15.0).abs() < 0.01);
    assert!((dy_unaccel - (-9.0)).abs() < 0.01);

    // Absolute motion (simulating winit backend) also emits relative deltas.
    client.data.relative_motions.clear();
    let prev = comp.state().pointer.location;
    handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((prev.x + 20.0, prev.y + 10.0)),
        ts(30),
    );
    client.roundtrip(&mut comp);

    assert_eq!(client.data.relative_motions.len(), 1);
    let (dx, dy, _, _) = client.data.relative_motions[0];
    assert!((dx - 20.0).abs() < 0.01);
    assert!((dy - 10.0).abs() < 0.01);
}

#[test]
fn locked_pointer_pins_position_delivers_relative_motion_honors_hint_and_releases_on_focus_change()
{
    let mut cfg = Config::default();
    cfg.modes.get_mut("default").unwrap().binds.push(Keybind {
        chord: KeyChord::parse("Mod4+l").unwrap(),
        action: ShellAction::Core(CoreAction::Focus {
            direction: FocusDirection::East,
        }),
        allow_when_locked: false,
        allow_when_inhibited: false,
        repeat: false,
    });

    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("HEADLESS-1", (1280, 800), 1.0, (0, 0));

    let mut client_a = TestClient::connect(&mut comp);
    let (surf_a, _xdg_a, _top_a, _pool_a, _buf_a) = client_a.spawn_mapped_window(&mut comp, None);

    let mut client_b = TestClient::connect(&mut comp);
    let (_surf_b, _xdg_b, _top_b, _pool_b, _buf_b) = client_b.spawn_mapped_window(&mut comp, None);

    // Focus window A (left tile) and move pointer onto A.
    let layout = compute_layout(&comp.state().core, mid).expect("layout");
    assert_eq!(layout.leaves.len(), 2);
    let rect_a = layout.leaves[0].content_rect;
    let center_a = Point::from((
        f64::from(rect_a.x + rect_a.width / 2),
        f64::from(rect_a.y + rect_a.height / 2),
    ));

    handle_pointer_motion_at(comp.state_mut(), center_a, ts(10));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(15));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(20));
    client_a.roundtrip(&mut comp);

    let ptr_a = client_a.data.pointer.clone().expect("wl_pointer");
    let rel_mgr_a = client_a
        .data
        .relative_pointer_manager
        .clone()
        .expect("relative_pointer_manager");
    let constraints_a = client_a
        .data
        .pointer_constraints
        .clone()
        .expect("pointer_constraints");
    let _rel_a = rel_mgr_a.get_relative_pointer(&ptr_a, &client_a.qh, ());
    let locked_a = constraints_a.lock_pointer(
        &surf_a,
        &ptr_a,
        None,
        Lifetime::Persistent,
        &client_a.qh,
        (),
    );
    client_a.roundtrip(&mut comp);

    assert_eq!(client_a.data.locked_events, 1);
    assert_eq!(client_a.data.unlocked_events, 0);

    // Clear recorded events and inject large relative motions while locked.
    client_a.data.pointer_motion_coords.clear();
    client_a.data.relative_motions.clear();
    let pinned_pos = comp.state().pointer.location;

    handle_pointer_motion_relative(
        comp.state_mut(),
        Point::from((500.0, -300.0)),
        Point::from((520.0, -310.0)),
        ts(30),
    );
    handle_pointer_motion_at(comp.state_mut(), Point::from((1100.0, 700.0)), ts(40));
    handle_pointer_motion_at(comp.state_mut(), Point::from((1115.0, 690.0)), ts(45));
    client_a.roundtrip(&mut comp);

    // Logical pointer position MUST stay pinned; no wl_pointer.motion sent.
    assert_eq!(comp.state().pointer.location, pinned_pos);
    assert!(client_a.data.pointer_motion_coords.is_empty());
    // Relative motion MUST still be delivered, with frame-to-frame deltas for consecutive
    // absolute events (nested winit).
    assert_eq!(client_a.data.relative_motions.len(), 3);
    let (dx, dy, dx_unaccel, dy_unaccel) = client_a.data.relative_motions[0];
    assert!((dx - 500.0).abs() < 0.01);
    assert!((dy - (-300.0)).abs() < 0.01);
    assert!((dx_unaccel - 520.0).abs() < 0.01);
    assert!((dy_unaccel - (-310.0)).abs() < 0.01);
    let (abs_dx, abs_dy, _, _) = client_a.data.relative_motions[2];
    assert!((abs_dx - 15.0).abs() < 0.01);
    assert!((abs_dy - (-10.0)).abs() < 0.01);

    // Commit a cursor_position_hint while locked.
    locked_a.set_cursor_position_hint(120.0, 90.0);
    surf_a.commit();
    client_a.roundtrip(&mut comp);

    // Compositor keybinding (`Mod4+l`) MUST work while locked and release the lock!
    const KEY_L: u32 = 38 + 8;
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(50),
    );
    press_and_release(&mut comp, KEY_L, 55);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(65),
    );
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    assert_eq!(client_a.data.unlocked_events, 1);
    // Pointer should have warped to A's origin + cursor_position_hint (120, 90).
    let expected_warp_x = f64::from(rect_a.x) + 120.0;
    let expected_warp_y = f64::from(rect_a.y) + 90.0;
    assert!((comp.state().pointer.location.x - expected_warp_x).abs() < 0.01);
    assert!((comp.state().pointer.location.y - expected_warp_y).abs() < 0.01);

    // Re-focus A -> persistent lock re-activates, then destroying lock with an out-of-bounds
    // cursor_position_hint clamps the warp strictly inside A's surface bounds.
    let _ = comp.state_mut().apply_core_action(CoreAction::Focus {
        direction: FocusDirection::West,
    });
    client_a.roundtrip(&mut comp);
    assert_eq!(client_a.data.locked_events, 2);

    locked_a.set_cursor_position_hint(9999.0, -50.0);
    surf_a.commit();
    client_a.roundtrip(&mut comp);

    locked_a.destroy();
    client_a.roundtrip(&mut comp);
    let warped = comp.state().pointer.location;
    assert!(warped.x >= f64::from(rect_a.x) && warped.x < f64::from(rect_a.right()));
    assert!((warped.y - f64::from(rect_a.y)).abs() < 0.01);
}

#[test]
fn locked_pointer_releases_on_session_lock_and_window_unmap() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("HEADLESS-1", (1280, 800), 1.0, (0, 0));

    let mut game = TestClient::connect(&mut comp);
    let (surf, _xdg, top, _pool, _buf) = game.spawn_mapped_window(&mut comp, None);

    let layout = compute_layout(&comp.state().core, mid).expect("layout");
    let rect = layout.leaves[0].content_rect;
    let center = Point::from((
        f64::from(rect.x + rect.width / 2),
        f64::from(rect.y + rect.height / 2),
    ));

    handle_pointer_motion_at(comp.state_mut(), center, ts(10));
    game.roundtrip(&mut comp);

    let ptr = game.data.pointer.clone().expect("wl_pointer");
    let constraints = game
        .data
        .pointer_constraints
        .clone()
        .expect("pointer_constraints");
    let locked = constraints.lock_pointer(&surf, &ptr, None, Lifetime::Persistent, &game.qh, ());
    game.roundtrip(&mut comp);
    assert_eq!(game.data.locked_events, 1);

    // 1. Locking the session via ext-session-lock-v1 MUST immediately unlock the pointer constraint.
    let mut locker = TestClient::connect(&mut comp);
    let lock_mgr = locker
        .data
        .session_lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let session_lock = lock_mgr.lock(&locker.qh, ());
    locker.roundtrip(&mut comp);
    game.roundtrip(&mut comp);

    assert!(locker.data.session_locked);
    assert_eq!(game.data.unlocked_events, 1);

    // Pointer motion while session-locked moves freely (not pinned by the game's lock).
    handle_pointer_motion_at(comp.state_mut(), Point::from((50.0, 50.0)), ts(20));
    assert_eq!(comp.state().pointer.location, Point::from((50.0, 50.0)));

    // Unlock session and move pointer back into game -> persistent lock re-activates.
    session_lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);
    handle_pointer_motion_at(comp.state_mut(), center, ts(30));
    game.roundtrip(&mut comp);
    assert_eq!(game.data.locked_events, 2);

    // 2. Unmapping / destroying the window MUST deactivate the lock cleanly.
    top.destroy();
    game.roundtrip(&mut comp);

    // Pointer now moves freely without being pinned.
    handle_pointer_motion_at(comp.state_mut(), Point::from((900.0, 600.0)), ts(40));
    assert_eq!(comp.state().pointer.location, Point::from((900.0, 600.0)));
    drop(locked);
}

#[test]
fn confined_pointer_clamps_coordinates_to_region_and_releases_on_focus_change() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("HEADLESS-1", (1280, 800), 1.0, (0, 0));

    let mut client_a = TestClient::connect(&mut comp);
    let (surf_a, _xdg_a, _top_a, _pool_a, _buf_a) = client_a.spawn_mapped_window(&mut comp, None);

    let mut client_b = TestClient::connect(&mut comp);
    let (_surf_b, _xdg_b, _top_b, _pool_b, _buf_b) = client_b.spawn_mapped_window(&mut comp, None);

    let layout = compute_layout(&comp.state().core, mid).expect("layout");
    let rect_a = layout.leaves[0].content_rect;
    let rect_b = layout.leaves[1].content_rect;

    // Focus window A and position pointer inside the target confinement region [100, 300) x [80, 240).
    let start_global = Point::from((f64::from(rect_a.x) + 150.0, f64::from(rect_a.y) + 120.0));
    handle_pointer_motion_at(comp.state_mut(), start_global, ts(10));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(15));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(20));
    client_a.roundtrip(&mut comp);

    let wl_comp = client_a.data.compositor.clone().expect("wl_compositor");
    let initial_region = wl_comp.create_region(&client_a.qh, ());
    initial_region.add(0, 0, 10, 10);
    let region = wl_comp.create_region(&client_a.qh, ());
    region.add(100, 80, 200, 160);

    let ptr_a = client_a.data.pointer.clone().expect("wl_pointer");
    let rel_mgr_a = client_a
        .data
        .relative_pointer_manager
        .clone()
        .expect("relative_pointer_manager");
    let constraints_a = client_a
        .data
        .pointer_constraints
        .clone()
        .expect("pointer_constraints");
    let _rel_a = rel_mgr_a.get_relative_pointer(&ptr_a, &client_a.qh, ());
    let confined_a = constraints_a.confine_pointer(
        &surf_a,
        &ptr_a,
        Some(&initial_region),
        Lifetime::Persistent,
        &client_a.qh,
        (),
    );
    client_a.roundtrip(&mut comp);
    assert_eq!(client_a.data.confined_events, 0);

    // Expanding the region via `set_region` + `commit` activates immediately without pointer motion.
    confined_a.set_region(Some(&region));
    surf_a.commit();
    client_a.roundtrip(&mut comp);
    assert_eq!(client_a.data.confined_events, 1);

    client_a.data.pointer_motion_coords.clear();
    client_a.data.relative_motions.clear();

    // Push pointer far past the right/bottom boundary of the confined region.
    handle_pointer_motion_relative(
        comp.state_mut(),
        Point::from((500.0, 500.0)),
        Point::from((500.0, 500.0)),
        ts(30),
    );
    client_a.roundtrip(&mut comp);

    let local_x = comp.state().pointer.location.x - f64::from(rect_a.x);
    let local_y = comp.state().pointer.location.y - f64::from(rect_a.y);
    assert!(
        (100.0..300.0).contains(&local_x),
        "expected local_x in [100, 300), got {local_x}"
    );
    assert!(
        (80.0..240.0).contains(&local_y),
        "expected local_y in [80, 240), got {local_y}"
    );
    assert!((local_x - 300.0).abs() < 1.0);
    assert!((local_y - 240.0).abs() < 1.0);

    // Push pointer far past the left/top boundary of the confined region.
    handle_pointer_motion_relative(
        comp.state_mut(),
        Point::from((-900.0, -900.0)),
        Point::from((-900.0, -900.0)),
        ts(40),
    );
    client_a.roundtrip(&mut comp);

    let local_x = comp.state().pointer.location.x - f64::from(rect_a.x);
    let local_y = comp.state().pointer.location.y - f64::from(rect_a.y);
    assert!((local_x - 100.0).abs() < 0.01);
    assert!((local_y - 80.0).abs() < 0.01);

    // Relative motion still received raw unclamped deltas.
    assert_eq!(client_a.data.relative_motions.len(), 2);
    assert!((client_a.data.relative_motions[0].0 - 500.0).abs() < 0.01);
    assert!((client_a.data.relative_motions[1].0 - (-900.0)).abs() < 0.01);

    // Switching keyboard focus to B releases confinement and lets pointer move onto B.
    let _ = comp.state_mut().apply_core_action(CoreAction::Focus {
        direction: FocusDirection::East,
    });
    client_a.roundtrip(&mut comp);
    assert_eq!(client_a.data.unconfined_events, 1);

    let center_b = Point::from((
        f64::from(rect_b.x + rect_b.width / 2),
        f64::from(rect_b.y + rect_b.height / 2),
    ));
    handle_pointer_motion_at(comp.state_mut(), center_b, ts(50));
    assert_eq!(comp.state().pointer.location, center_b);
}

#[test]
fn cross_monitor_pointer_seam_clamping_across_mismatched_outputs() {
    let mut comp = HeadlessCompositor::new(Config::default());
    // DP-1: 4K @ 2.0x -> logical 1920x1080 at (0, 0)
    // eDP-1: 2256x1504 @ 1.5x -> logical 1504x1003 at (1920, 0)
    let dp1 = comp.add_output("DP-1", (3840, 2160), 2.0, (0, 0));
    let edp1 = comp.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));

    // Place pointer in the lower-right corner of DP-1 (below eDP-1's bottom edge y=1003).
    handle_pointer_motion_at(comp.state_mut(), Point::from((1915.0, 1050.0)), ts(10));
    assert_eq!(comp.state().pointer.location, Point::from((1915.0, 1050.0)));
    assert_eq!(
        monitor_at(comp.state(), comp.state().pointer.location),
        Some(dp1)
    );

    // Move right across the mismatched seam: pointer should smoothly project onto eDP-1's
    // bottom edge (1935, 1002) instead of catching on DP-1's corner or escaping into unmapped void.
    handle_pointer_motion_relative(
        comp.state_mut(),
        Point::from((20.0, 0.0)),
        Point::from((20.0, 0.0)),
        ts(20),
    );
    assert_eq!(comp.state().pointer.location, Point::from((1935.0, 1002.0)));
    assert_eq!(
        monitor_at(comp.state(), comp.state().pointer.location),
        Some(edp1)
    );

    // Moving straight down on eDP-1 clamps to eDP-1's bottom edge without teleporting to DP-1.
    handle_pointer_motion_relative(
        comp.state_mut(),
        Point::from((0.0, 50.0)),
        Point::from((0.0, 50.0)),
        ts(30),
    );
    assert_eq!(comp.state().pointer.location, Point::from((1935.0, 1002.0)));
    assert_eq!(
        monitor_at(comp.state(), comp.state().pointer.location),
        Some(edp1)
    );

    // Moving left crosses cleanly back onto DP-1.
    handle_pointer_motion_relative(
        comp.state_mut(),
        Point::from((-30.0, 0.0)),
        Point::from((-30.0, 0.0)),
        ts(40),
    );
    assert_eq!(comp.state().pointer.location, Point::from((1905.0, 1002.0)));
    assert_eq!(
        monitor_at(comp.state(), comp.state().pointer.location),
        Some(dp1)
    );
}

#[test]
fn mid_grab_secondary_button_does_not_overwrite_resize_or_leak_state() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1280, 800), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (_surface, _xdg, _top, _pool, _buf) = client.spawn_mapped_window(&mut comp, None);
    let win_id = comp
        .state()
        .core
        .derived_focused_window()
        .expect("focused window");

    // Make window floating at a known rect.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating { target: None })
        .expect("toggle floating");
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: Rect::new(200, 150, 400, 300),
        })
        .expect("set floating rect");
    client.roundtrip(&mut comp);
    client.data.pointer_buttons.clear();

    // Move pointer into the bottom-right quadrant of the floating window and hold Mod4.
    handle_pointer_motion_at(comp.state_mut(), Point::from((550.0, 400.0)), ts(10));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(15),
    );

    // Start `ResizeFloating` with `Mod4 + BTN_RIGHT`.
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Pressed, ts(20));
    assert!(comp.state().interactive_resize_active);
    assert!(matches!(
        comp.state().pointer.grab,
        Some(leaf::input::pointer::ActivePointerGrab {
            button: BTN_RIGHT,
            kind: leaf::input::pointer::PointerGrab::ResizeFloating { .. },
        })
    ));

    // Press `BTN_LEFT` while `BTN_RIGHT` resize grab is active: must be swallowed without
    // overwriting the grab or leaking to the client.
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(25));
    client.roundtrip(&mut comp);
    assert!(comp.state().interactive_resize_active);
    assert!(matches!(
        comp.state().pointer.grab,
        Some(leaf::input::pointer::ActivePointerGrab {
            button: BTN_RIGHT,
            kind: leaf::input::pointer::PointerGrab::ResizeFloating { .. },
        })
    ));
    assert!(
        client.data.pointer_buttons.is_empty(),
        "secondary press during active grab must not leak to client"
    );

    // Release `BTN_LEFT`: must NOT finish the `BTN_RIGHT` resize grab or leak to the client.
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(30));
    client.roundtrip(&mut comp);
    assert!(comp.state().interactive_resize_active);
    assert!(matches!(
        comp.state().pointer.grab,
        Some(leaf::input::pointer::ActivePointerGrab {
            button: BTN_RIGHT,
            kind: leaf::input::pointer::PointerGrab::ResizeFloating { .. },
        })
    ));
    assert!(
        client.data.pointer_buttons.is_empty(),
        "secondary release during active grab must not leak to client"
    );

    // Drag further and release the initiating `BTN_RIGHT`: resize completes and clears state.
    handle_pointer_motion_at(comp.state_mut(), Point::from((600.0, 440.0)), ts(35));
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Released, ts(40));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(45),
    );
    client.roundtrip(&mut comp);

    assert!(comp.state().pointer.grab.is_none());
    assert!(
        !comp.state().interactive_resize_active,
        "interactive_resize_active must be cleared when initiating button releases"
    );
    assert_eq!(
        comp.state().core.windows[win_id].floating_rect,
        Rect::new(200, 150, 450, 340)
    );
    assert!(client.data.pointer_buttons.is_empty());
}

#[test]
fn non_finite_pointer_motion_does_not_poison_location() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1280, 800), 1.0, (0, 0));

    let initial = Point::from((200.0, 150.0));
    handle_pointer_motion_at(comp.state_mut(), initial, ts(10));
    assert_eq!(comp.state().pointer.location, initial);

    // Non-finite relative deltas and unaccelerated deltas must be ignored.
    for (delta, unaccel) in [
        (Point::from((f64::NAN, 5.0)), Point::from((0.0, 5.0))),
        (Point::from((5.0, f64::INFINITY)), Point::from((5.0, 0.0))),
        (
            Point::from((5.0, 5.0)),
            Point::from((f64::NEG_INFINITY, 5.0)),
        ),
        (Point::from((5.0, 5.0)), Point::from((5.0, f64::NAN))),
    ] {
        handle_pointer_motion_relative(comp.state_mut(), delta, unaccel, ts(20));
        assert_eq!(comp.state().pointer.location, initial);
    }

    // Non-finite absolute locations must be ignored.
    for bad_loc in [
        Point::from((f64::NAN, 100.0)),
        Point::from((100.0, f64::INFINITY)),
        Point::from((f64::NEG_INFINITY, f64::NAN)),
    ] {
        handle_pointer_motion_at(comp.state_mut(), bad_loc, ts(30));
        assert_eq!(comp.state().pointer.location, initial);
    }

    // Subsequent valid relative motion must still work normally.
    handle_pointer_motion_relative(
        comp.state_mut(),
        Point::from((10.0, 5.0)),
        Point::from((10.0, 5.0)),
        ts(40),
    );
    assert_eq!(comp.state().pointer.location, Point::from((210.0, 155.0)));
}

#[test]
fn compiled_keymap_updates_cleanly_on_config_reload() {
    let initial_cfg = leaf_config::parse_and_validate(
        "initial.kdl",
        r#"
        general {
            quasi-modifier "none"
        }
        binds {
            Mod4+h { workspace "2"; }
        }
        "#,
    )
    .expect("valid initial config");

    let mut comp = HeadlessCompositor::new(initial_cfg);
    let mid = comp.add_output("HEADLESS-1", (1280, 800), 1.0, (0, 0));

    let active_ws_name = |comp: &HeadlessCompositor| {
        let ws_id = comp.state().core.monitors[mid].active_workspace;
        comp.state().core.workspaces[ws_id].name.clone()
    };
    assert_eq!(active_ws_name(&comp), "1");

    // Trigger initial `Mod4+h` binding -> switches to workspace "2".
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(10),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Pressed,
        ts(15),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Released,
        ts(20),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(25),
    );
    assert_eq!(active_ws_name(&comp), "2");

    // Reload config replacing `Mod4+h` with `Mod4+a` -> workspace "3".
    let reloaded_cfg = leaf_config::parse_and_validate(
        "reloaded.kdl",
        r#"
        general {
            quasi-modifier "none"
        }
        binds {
            Mod4+a { workspace "3"; }
        }
        "#,
    )
    .expect("valid reloaded config");
    config_reload::apply_config(comp.state_mut(), reloaded_cfg).expect("apply_config");

    // Old binding `Mod4+h` must no longer trigger after recompilation.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(30),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Pressed,
        ts(35),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Released,
        ts(40),
    );
    assert_eq!(active_ws_name(&comp), "2");

    // New binding `Mod4+a` must trigger immediately -> switches to workspace "3".
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_A),
        KeyState::Pressed,
        ts(45),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_A),
        KeyState::Released,
        ts(50),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(55),
    );
    assert_eq!(active_ws_name(&comp), "3");
}

#[test]
fn cached_layout_reuses_rc_and_invalidates_on_mutations() {
    use std::rc::Rc;

    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let l1 = comp.state().cached_layout(mid).expect("cached layout");
    let l2 = comp.state().cached_layout(mid).expect("cached layout");
    assert!(
        Rc::ptr_eq(&l1, &l2),
        "repeated cached_layout calls at the same generation must reuse the same Rc"
    );
    assert_eq!(*l1, compute_layout(&comp.state().core, mid).unwrap());

    let mut c1 = TestClient::connect(&mut comp);
    let _w1 = c1.spawn_mapped_window(&mut comp, None);
    let l3 = comp.state().cached_layout(mid).expect("cached layout");
    assert!(
        !Rc::ptr_eq(&l1, &l3),
        "window map must invalidate cached_layout"
    );
    assert_eq!(*l3, compute_layout(&comp.state().core, mid).unwrap());

    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);
    let l4 = comp.state().cached_layout(mid).expect("cached layout");
    assert_eq!(l4.leaves.len(), 2);
    assert_eq!(*l4, compute_layout(&comp.state().core, mid).unwrap());

    // Config reload invalidates cache.
    let mut updated_cfg = Config::default();
    updated_cfg.general.inner_gap = 16;
    config_reload::apply_config(comp.state_mut(), updated_cfg).expect("apply_config");
    let l5 = comp.state().cached_layout(mid).expect("cached layout");
    assert!(
        !Rc::ptr_eq(&l4, &l5),
        "config reload must invalidate cached_layout"
    );
    assert_eq!(*l5, compute_layout(&comp.state().core, mid).unwrap());
}

#[test]
fn tiled_resize_quantizes_subpixel_motion_and_combines_hv_dividers() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    // Build H([w1, V([w2, w3])]):
    let mut c1 = TestClient::connect(&mut comp);
    let _w1 = c1.spawn_mapped_window(&mut comp, None);
    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);
    comp.state_mut()
        .apply_core_action(CoreAction::OpenReceptacle {
            direction: Direction::South,
        })
        .unwrap();
    let mut c3 = TestClient::connect(&mut comp);
    let _w3 = c3.spawn_mapped_window(&mut comp, None);

    // Move pointer over w3 (bottom-right quadrant: x=750, y=600) and start Mod4+right-drag.
    handle_pointer_motion_at(comp.state_mut(), Point::from((750.0, 600.0)), ts(100));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(105),
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Pressed, ts(110));

    let gen_after_start = comp.state().core.layout_generation();

    // Sub-pixel motion (+0.1, +0.1) must be quantized away with zero core transitions.
    handle_pointer_motion_at(comp.state_mut(), Point::from((750.1, 600.1)), ts(115));
    assert_eq!(
        comp.state().core.layout_generation(),
        gen_after_start,
        "sub-pixel motion must not trigger SetSplitDividers"
    );

    // Diagonal motion (+50.0, +40.0) updates BOTH H and V splits in a single combined action
    // (exactly +1 layout_generation, not +2).
    handle_pointer_motion_at(comp.state_mut(), Point::from((800.0, 640.0)), ts(120));
    assert_eq!(
        comp.state().core.layout_generation(),
        gen_after_start + 1,
        "diagonal tiled resize must combine H+V divider updates into a single core action"
    );

    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Released, ts(130));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(135),
    );

    let layout = comp.state().cached_layout(mid).unwrap();
    assert_eq!(layout.leaves[0].raw_rect.width, 550);
    assert_eq!(layout.leaves[1].raw_rect.height, 440);
}

#[test]
fn multi_layout_xkb_switching_via_keybind_and_ipc_updates_keysyms_and_respects_lock() {
    let mut cfg = Config::default();
    cfg.input.keyboard.xkb_layout = Some("us,de".to_string());
    cfg.modes.get_mut("default").unwrap().binds.push(Keybind {
        chord: KeyChord::parse("Mod4+space").unwrap(),
        action: ShellAction::SwitchXkbLayout {
            target: XkbLayoutTarget::Next,
        },
        allow_when_locked: false,
        allow_when_inhibited: false,
        repeat: false,
    });

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let sock_path = unique_temp_path("xkb-switch", "sock");
    ipc::start_server(comp.state_mut(), sock_path.clone()).expect("start IPC server");

    let mut client = TestClient::connect(&mut comp);
    let _win = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);

    let active_z_keysym = |comp: &mut HeadlessCompositor| -> u32 {
        let kb = comp.state().seat.get_keyboard().expect("seat keyboard");
        kb.with_xkb_state(comp.state_mut(), |xkb_ctx| {
            let xkb = xkb_ctx.xkb().lock().unwrap();
            let layout = xkb.active_layout();
            xkb.raw_syms_for_key_in_layout(Keycode::new(KEY_Z), layout)[0].raw()
        })
    };

    // Initial state: layout 0 (US), KEY_Z -> 'z'.
    let resp = ipc_request(&mut comp, &sock_path, &Request::Query(Query::Inputs));
    assert!(resp.is_ok(), "Query::Inputs failed: {resp:?}");
    let Some(ResponseData::Inputs(inputs)) = resp.data else {
        panic!("expected ResponseData::Inputs");
    };
    assert_eq!(inputs.keyboard.active_layout_index, 0);
    assert_eq!(inputs.keyboard.layouts.len(), 2);
    assert!(!inputs.keyboard.active_layout_name.is_empty());
    assert_eq!(active_z_keysym(&mut comp), keysyms::KEY_z);

    // Trigger keybind `Mod4+space` -> cycles to layout 1 (DE), KEY_Z -> 'y'.
    client.data.received_modifier_groups.clear();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(10),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_SPACE),
        KeyState::Pressed,
        ts(20),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_SPACE),
        KeyState::Released,
        ts(30),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(40),
    );
    client.roundtrip(&mut comp);

    assert!(
        client.data.received_modifier_groups.contains(&1),
        "client wl_keyboard must receive modifiers group=1, got {:?}",
        client.data.received_modifier_groups
    );
    assert_eq!(active_z_keysym(&mut comp), keysyms::KEY_y);

    let resp = ipc_request(&mut comp, &sock_path, &Request::Query(Query::Inputs));
    let Some(ResponseData::Inputs(inputs)) = resp.data else {
        panic!("expected ResponseData::Inputs");
    };
    assert_eq!(inputs.keyboard.active_layout_index, 1);
    assert_eq!(
        inputs.keyboard.active_layout_name,
        inputs.keyboard.layouts[1]
    );

    // Switch back via IPC `prev` -> layout 0 (US), KEY_Z -> 'z'.
    client.data.received_modifier_groups.clear();
    let resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::Action(ShellAction::SwitchXkbLayout {
            target: XkbLayoutTarget::Prev,
        }),
    );
    assert!(resp.is_ok(), "IPC SwitchXkbLayout prev failed: {resp:?}");
    client.roundtrip(&mut comp);
    assert!(client.data.received_modifier_groups.contains(&0));
    assert_eq!(active_z_keysym(&mut comp), keysyms::KEY_z);

    // Explicit index selection via IPC.
    let resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::Action(ShellAction::SwitchXkbLayout {
            target: XkbLayoutTarget::Index(1),
        }),
    );
    assert!(resp.is_ok());
    assert_eq!(active_z_keysym(&mut comp), keysyms::KEY_y);

    // Out-of-range layout index returns a clear error.
    let bad_resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::Action(ShellAction::SwitchXkbLayout {
            target: XkbLayoutTarget::Index(5),
        }),
    );
    assert!(!bad_resp.is_ok());
    assert!(bad_resp.error.unwrap().contains("out of range"));

    // Session lock: Query::Inputs still succeeds, mutating SwitchXkbLayout is rejected.
    let lock_mgr = client
        .data
        .session_lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1 global")
        .clone();
    let lock = lock_mgr.lock(&client.qh, ());
    client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());

    let query_while_locked = ipc_request(&mut comp, &sock_path, &Request::Query(Query::Inputs));
    assert!(
        query_while_locked.is_ok(),
        "read-only Query::Inputs should work while locked"
    );

    let mutate_while_locked = ipc_request(
        &mut comp,
        &sock_path,
        &Request::Action(ShellAction::SwitchXkbLayout {
            target: XkbLayoutTarget::Next,
        }),
    );
    assert!(!mutate_while_locked.is_ok());
    assert!(
        mutate_while_locked
            .error
            .unwrap()
            .contains("session is locked")
    );
    assert_eq!(active_z_keysym(&mut comp), keysyms::KEY_y);

    lock.unlock_and_destroy();
    client.roundtrip(&mut comp);
    let _ = fs::remove_file(&sock_path);
}

#[test]
fn pointer_scroll_factor_scales_continuous_and_discrete_axis_events() {
    let mut cfg = Config::default();
    cfg.input.pointer.scroll_factor = Some(2.0);
    cfg.input.touchpad.scroll_factor = Some(0.5);

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);

    // Hover the window so `wl_pointer` has focus.
    handle_pointer_motion_at(comp.state_mut(), Point::from((400.0, 300.0)), ts(10));
    client.roundtrip(&mut comp);
    client.data.pointer_axes.clear();
    client.data.pointer_axis_v120.clear();

    // 1. Wheel scroll with pointer scroll_factor = 2.0: 120 v120 -> 240 v120, 15.0 -> 30.0.
    let ptr_factor = comp.state().config.input.pointer.scroll_factor.unwrap();
    handle_pointer_axis_raw(
        comp.state_mut(),
        AxisSource::Wheel,
        None,
        None,
        None,
        Some(120.0),
        AxisRelativeDirection::Identical,
        AxisRelativeDirection::Identical,
        ptr_factor,
        ts(20),
    );
    client.roundtrip(&mut comp);

    assert_eq!(client.data.pointer_axes.len(), 1);
    assert_eq!(
        client.data.pointer_axes[0].0,
        wl_pointer::Axis::VerticalScroll
    );
    assert!(
        (client.data.pointer_axes[0].1 - 30.0).abs() < 1e-3,
        "expected 30.0 scaled vertical scroll, got {}",
        client.data.pointer_axes[0].1
    );
    assert_eq!(
        client.data.pointer_axis_v120,
        vec![(wl_pointer::Axis::VerticalScroll, 240)]
    );

    // 2. Touchpad continuous scroll with touchpad scroll_factor = 0.5: (20.0, -10.0) -> (10.0, -5.0).
    client.data.pointer_axes.clear();
    client.data.pointer_axis_v120.clear();
    let tp_factor = comp.state().config.input.touchpad.scroll_factor.unwrap();
    handle_pointer_axis_raw(
        comp.state_mut(),
        AxisSource::Finger,
        Some(20.0),
        Some(-10.0),
        None,
        None,
        AxisRelativeDirection::Identical,
        AxisRelativeDirection::Identical,
        tp_factor,
        ts(30),
    );
    client.roundtrip(&mut comp);

    assert_eq!(client.data.pointer_axes.len(), 2);
    assert_eq!(
        client.data.pointer_axes[0].0,
        wl_pointer::Axis::HorizontalScroll
    );
    assert!((client.data.pointer_axes[0].1 - 10.0).abs() < 1e-3);
    assert_eq!(
        client.data.pointer_axes[1].0,
        wl_pointer::Axis::VerticalScroll
    );
    assert!((client.data.pointer_axes[1].1 - (-5.0)).abs() < 1e-3);
    assert!(client.data.pointer_axis_v120.is_empty());
}

#[test]
fn keyboard_shortcuts_inhibit_forwards_bound_keys_and_respects_focus_destroy_and_session_lock() {
    let mut cfg = Config::default();
    cfg.general.quasi_modifier = Some(Modifier::Super);
    cfg.general.quasi_mode = "layout".to_string();
    cfg.modes.insert(
        "default".to_string(),
        ModeConfig {
            name: "default".to_string(),
            one_shot: false,
            binds: vec![
                Keybind {
                    chord: KeyChord {
                        modifiers: vec![Modifier::Super],
                        key: "Return".to_string(),
                        raw: "Mod4+Return".to_string(),
                    },
                    action: ShellAction::Core(CoreAction::ToggleFullscreen { target: None }),
                    allow_when_locked: false,
                    allow_when_inhibited: false,
                    repeat: false,
                },
                Keybind {
                    chord: KeyChord {
                        modifiers: vec![Modifier::Super],
                        key: "x".to_string(),
                        raw: "Mod4+x".to_string(),
                    },
                    action: ShellAction::Core(CoreAction::Close { target: None }),
                    allow_when_locked: false,
                    allow_when_inhibited: false,
                    repeat: false,
                },
            ],
        },
    );
    cfg.modes.insert(
        "layout".to_string(),
        ModeConfig {
            name: "layout".to_string(),
            one_shot: false,
            binds: vec![
                Keybind {
                    chord: KeyChord {
                        modifiers: vec![],
                        key: "x".to_string(),
                        raw: "x".to_string(),
                    },
                    action: ShellAction::Core(CoreAction::Close { target: None }),
                    allow_when_locked: false,
                    allow_when_inhibited: false,
                    repeat: false,
                },
                Keybind {
                    chord: KeyChord {
                        modifiers: vec![],
                        key: "Return".to_string(),
                        raw: "Return".to_string(),
                    },
                    action: ShellAction::Core(CoreAction::ToggleFullscreen { target: None }),
                    allow_when_locked: false,
                    allow_when_inhibited: false,
                    repeat: false,
                },
            ],
        },
    );

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client_a = TestClient::connect(&mut comp);
    let mut client_b = TestClient::connect(&mut comp);

    let (surf_a, _xs_a, _tl_a, _pool_a, _buf_a) = client_a.spawn_mapped_window(&mut comp, None);
    let (_surf_b, _xs_b, _tl_b, _pool_b, _buf_b) = client_b.spawn_mapped_window(&mut comp, None);
    let win_ids: Vec<WindowId> = comp.state().core.windows.keys().collect();
    assert_eq!(win_ids.len(), 2);

    // Focus client_a's window.
    let win_a = win_ids[0];
    let win_b = win_ids[1];
    comp.state_mut()
        .apply_core_event(leaf_core::CoreEvent::PointerFocusWindow { window_id: win_a });
    comp.state_mut().reevaluate_focus();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    // 1. Client A creates a shortcuts inhibitor on its focused surface -> immediately active.
    let manager = client_a
        .data
        .shortcuts_inhibit_manager
        .as_ref()
        .expect("zwp_keyboard_shortcuts_inhibit_manager_v1 not advertised");
    let seat = client_a.data.seat.as_ref().expect("wl_seat");
    let inhibitor = manager.inhibit_shortcuts(&surf_a, seat, &client_a.qh, ());
    client_a.roundtrip(&mut comp);
    assert_eq!(client_a.data.shortcuts_inhibit_active_events, 1);
    assert_eq!(client_a.data.shortcuts_inhibit_inactive_events, 0);

    // 2. Compositor-bound keys (`Mod4+Return`, `Mod4+x`) forward directly to client_a;
    //    no quasi-mode entry, no fullscreen toggle, no close.
    client_a.data.received_keys.clear();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(10),
    );
    assert!(
        !comp.state().keybinds.quasi_active,
        "quasi-mode must not activate while shortcuts are inhibited"
    );
    assert_eq!(comp.state().keybinds.current_mode(), "default");
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_ENTER),
        KeyState::Pressed,
        ts(20),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_ENTER),
        KeyState::Released,
        ts(30),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_X),
        KeyState::Pressed,
        ts(40),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_X),
        KeyState::Released,
        ts(50),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(60),
    );
    client_a.roundtrip(&mut comp);

    assert_eq!(
        client_a.data.toplevel_close_count, 0,
        "Mod4+x must not close client_a while shortcuts are inhibited"
    );
    let ws_a = comp.state().core.windows[win_a].workspace.unwrap();
    assert_eq!(
        comp.state().core.workspaces[ws_a].fullscreen,
        None,
        "Mod4+Return must not fullscreen client_a while shortcuts are inhibited"
    );
    assert!(
        client_a
            .data
            .received_keys
            .contains(&(KEY_ENTER - 8, wl_keyboard::KeyState::Pressed)),
        "Return press must forward to inhibiting client"
    );
    assert!(
        client_a
            .data
            .received_keys
            .contains(&(KEY_X - 8, wl_keyboard::KeyState::Pressed)),
        "x press must forward to inhibiting client"
    );

    // 3. DRM VT switch (`Ctrl+Alt+F1`) is ALWAYS preserved even while shortcuts are inhibited.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTCTRL),
        KeyState::Pressed,
        ts(70),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTALT),
        KeyState::Pressed,
        ts(75),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_F1),
        KeyState::Pressed,
        ts(80),
    );
    assert_eq!(
        comp.state().pending_vt_switch,
        Some(1),
        "Ctrl+Alt+F1 VT switch must remain active even when shortcuts are inhibited"
    );
    comp.state_mut().pending_vt_switch = None;
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_F1),
        KeyState::Released,
        ts(85),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTALT),
        KeyState::Released,
        ts(90),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTCTRL),
        KeyState::Released,
        ts(95),
    );

    // 4. Focusing non-inhibiting client_b inactivates client_a's inhibitor and restores
    //    compositor binds on client_b.
    comp.state_mut()
        .apply_core_event(leaf_core::CoreEvent::PointerFocusWindow { window_id: win_b });
    comp.state_mut().reevaluate_focus();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert_eq!(client_a.data.shortcuts_inhibit_inactive_events, 1);

    client_b.data.received_keys.clear();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(100),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_X),
        KeyState::Pressed,
        ts(110),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_X),
        KeyState::Released,
        ts(120),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(130),
    );
    client_b.roundtrip(&mut comp);
    assert_eq!(
        client_b.data.toplevel_close_count, 1,
        "Mod4+x must trigger compositor Close on non-inhibiting client_b"
    );
    assert!(
        !client_b
            .data
            .received_keys
            .iter()
            .any(|&(k, _)| k == KEY_X - 8),
        "intercepted x key must not leak to non-inhibiting client_b"
    );

    // 5. Re-focusing client_a re-activates its inhibitor.
    comp.state_mut()
        .apply_core_event(leaf_core::CoreEvent::PointerFocusWindow { window_id: win_a });
    comp.state_mut().reevaluate_focus();
    client_a.roundtrip(&mut comp);
    assert_eq!(client_a.data.shortcuts_inhibit_active_events, 2);

    // 6. Session lock ALWAYS overrides inhibition: locking sends `inactive`, unlocking
    //    re-activates the inhibitor because client_a retains focus.
    let lock_mgr = client_b
        .data
        .session_lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1");
    let lock = lock_mgr.lock(&client_b.qh, ());
    client_b.roundtrip(&mut comp);
    client_a.roundtrip(&mut comp);
    assert!(client_b.data.session_locked);
    assert_eq!(
        client_a.data.shortcuts_inhibit_inactive_events, 2,
        "session lock must inactivate active shortcuts inhibitor"
    );

    lock.unlock_and_destroy();
    client_b.roundtrip(&mut comp);
    client_a.roundtrip(&mut comp);
    assert_eq!(
        client_a.data.shortcuts_inhibit_active_events, 3,
        "session unlock must re-activate shortcuts inhibitor when inhibiting surface retains focus"
    );

    // 7. Destroying the inhibitor restores compositor binds immediately.
    inhibitor.destroy();
    client_a.roundtrip(&mut comp);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(200),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_X),
        KeyState::Pressed,
        ts(210),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_X),
        KeyState::Released,
        ts(220),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(230),
    );
    client_a.roundtrip(&mut comp);
    assert_eq!(
        client_a.data.toplevel_close_count, 1,
        "destroying inhibitor must restore compositor Mod4+x bind"
    );
}

#[test]
fn keyboard_shortcuts_inhibit_mid_chord_drains_suppressed_releases_and_exits_quasi_mode() {
    let mut cfg = Config::default();
    cfg.general.quasi_modifier = Some(Modifier::Super);
    cfg.general.quasi_mode = "layout".to_string();
    cfg.modes.insert(
        "default".to_string(),
        ModeConfig {
            name: "default".to_string(),
            one_shot: false,
            binds: vec![],
        },
    );
    cfg.modes.insert(
        "layout".to_string(),
        ModeConfig {
            name: "layout".to_string(),
            one_shot: false,
            binds: vec![Keybind {
                chord: KeyChord {
                    modifiers: vec![],
                    key: "x".to_string(),
                    raw: "x".to_string(),
                },
                action: ShellAction::Core(CoreAction::Close { target: None }),
                allow_when_locked: false,
                allow_when_inhibited: false,
                repeat: false,
            }],
        },
    );

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (surf, _xs, _tl, _pool, _buf) = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);

    // Enter quasi-mode by holding Mod4, then press `r` (swallowed in layout mode -> suppressed).
    client.data.received_keys.clear();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(10),
    );
    assert!(comp.state().keybinds.quasi_active);
    assert_eq!(comp.state().keybinds.current_mode(), "layout");

    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_R),
        KeyState::Pressed,
        ts(20),
    );
    client.roundtrip(&mut comp);
    assert!(
        !client
            .data
            .received_keys
            .iter()
            .any(|&(k, _)| k == KEY_R - 8),
        "r press should have been swallowed by layout mode"
    );

    // Activate shortcuts inhibitor mid-chord while Mod4 and `r` are still held.
    let manager = client
        .data
        .shortcuts_inhibit_manager
        .as_ref()
        .expect("zwp_keyboard_shortcuts_inhibit_manager_v1");
    let seat = client.data.seat.as_ref().expect("wl_seat");
    let _inhibitor = manager.inhibit_shortcuts(&surf, seat, &client.qh, ());
    client.roundtrip(&mut comp);
    assert_eq!(client.data.shortcuts_inhibit_active_events, 1);

    // Releasing `r` must still be swallowed (draining suppressed_keycodes, no stray release).
    client.data.received_keys.clear();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_R),
        KeyState::Released,
        ts(30),
    );
    client.roundtrip(&mut comp);
    assert!(
        !client
            .data
            .received_keys
            .iter()
            .any(|&(k, _)| k == KEY_R - 8),
        "releasing an already-suppressed key after inhibitor activation must not leak release"
    );

    // Releasing Mod4 must still exit quasi_active and return to default mode.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(40),
    );
    assert!(
        !comp.state().keybinds.quasi_active,
        "releasing quasi_modifier after inhibitor activation must exit quasi_active"
    );
    assert_eq!(comp.state().keybinds.current_mode(), "default");
}

#[test]
fn wl_touch_delivers_events_focuses_window_and_respects_session_lock() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1200, 800), 1.0, (0, 0));

    let mut c1 = TestClient::connect(&mut comp);
    let mut c2 = TestClient::connect(&mut comp);
    assert!(
        c1.data.touch.is_some(),
        "wl_seat must advertise wl_seat::Capability::Touch"
    );
    assert!(c2.data.touch.is_some());

    let _w1 = c1.spawn_mapped_window(&mut comp, None);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);

    // Layout has w1 on the left [0..600, 0..800] and w2 on the right [600..1200, 0..800].
    let layout = compute_layout(&comp.state().core, mid).unwrap();
    let w1_rect = layout.leaves[0].content_rect;
    let w2_rect = layout.leaves[1].content_rect;
    let w1_id = match layout.leaves[0].content {
        LeafContent::Window(id) => id,
        LeafContent::Receptacle => panic!("expected window"),
    };
    let w2_id = match layout.leaves[1].content {
        LeafContent::Window(id) => id,
        LeafContent::Receptacle => panic!("expected window"),
    };

    // w2 is focused after mapping; tap inside w1 to focus it and deliver wl_touch events.
    assert_eq!(comp.state().core.derived_focused_window(), Some(w2_id));
    let slot0 = TouchSlot::from(Some(0));
    let down_pt =
        Point::<f64, Logical>::from((f64::from(w1_rect.x) + 50.0, f64::from(w1_rect.y) + 60.0));
    let move_pt =
        Point::<f64, Logical>::from((f64::from(w1_rect.x) + 85.0, f64::from(w1_rect.y) + 95.0));

    handle_touch_down_raw(comp.state_mut(), slot0, down_pt, ts(10));
    handle_touch_frame(comp.state_mut());
    handle_touch_motion_raw(comp.state_mut(), slot0, move_pt, ts(20));
    handle_touch_frame(comp.state_mut());
    handle_touch_up_raw(comp.state_mut(), slot0, ts(30));
    handle_touch_frame(comp.state_mut());
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);

    assert_eq!(
        comp.state().core.derived_focused_window(),
        Some(w1_id),
        "TouchDown on unfocused window must focus it"
    );
    assert_eq!(c1.data.touch_downs.len(), 1);
    assert_eq!(c1.data.touch_downs[0].0, 0);
    assert!((c1.data.touch_downs[0].1 - 50.0).abs() < 1e-3);
    assert!((c1.data.touch_downs[0].2 - 60.0).abs() < 1e-3);
    assert_eq!(c1.data.touch_motions.len(), 1);
    assert!((c1.data.touch_motions[0].1 - 85.0).abs() < 1e-3);
    assert!((c1.data.touch_motions[0].2 - 95.0).abs() < 1e-3);
    assert_eq!(c1.data.touch_ups, vec![0]);
    assert_eq!(c1.data.touch_frames, 3);
    assert!(c2.data.touch_downs.is_empty());

    // Verify TouchCancel delivery while a touch point is active.
    let w2_pt =
        Point::<f64, Logical>::from((f64::from(w2_rect.x) + 40.0, f64::from(w2_rect.y) + 40.0));
    handle_touch_down_raw(comp.state_mut(), slot0, w2_pt, ts(40));
    handle_touch_cancel(comp.state_mut());
    c2.roundtrip(&mut comp);
    assert_eq!(c2.data.touch_downs.len(), 1);
    assert_eq!(c2.data.touch_cancels, 1);

    // Lock the session with a lock client and verify desktop clients receive zero touch events
    // while the lock surface receives touch events.
    let mut locker = TestClient::connect(&mut comp);
    let lock_mgr = locker
        .data
        .session_lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .clone();
    let lock = lock_mgr.lock(&locker.qh, ());
    let output = locker.data.output.as_ref().expect("wl_output").clone();
    let lock_wl_surf = locker
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&locker.qh, ());
    let _lock_surf = lock.get_lock_surface(&lock_wl_surf, &output, &locker.qh, ());
    locker.roundtrip(&mut comp);
    assert!(locker.data.session_locked);
    let (_pool, buf) = create_shm_buffer(locker.data.shm.as_ref().unwrap(), &locker.qh, 1200, 800);
    lock_wl_surf.attach(Some(&buf), 0, 0);
    lock_wl_surf.commit();
    locker.roundtrip(&mut comp);

    c1.data.touch_downs.clear();
    c2.data.touch_downs.clear();
    locker.data.touch_downs.clear();

    let locked_pt = Point::<f64, Logical>::from((200.0, 250.0));
    handle_touch_down_raw(comp.state_mut(), slot0, locked_pt, ts(50));
    handle_touch_frame(comp.state_mut());
    handle_touch_up_raw(comp.state_mut(), slot0, ts(60));
    handle_touch_frame(comp.state_mut());
    c1.roundtrip(&mut comp);
    c2.roundtrip(&mut comp);
    locker.roundtrip(&mut comp);

    assert!(
        c1.data.touch_downs.is_empty() && c2.data.touch_downs.is_empty(),
        "desktop windows must never receive touch events while session is locked"
    );
    assert_eq!(locker.data.touch_downs.len(), 1);
    assert!((locker.data.touch_downs[0].1 - 200.0).abs() < 1e-3);
    assert!((locker.data.touch_downs[0].2 - 250.0).abs() < 1e-3);

    lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);
}

#[test]
fn pointer_gestures_forward_swipe_pinch_hold_and_suppress_when_locked() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);

    let gestures = client
        .data
        .pointer_gestures
        .as_ref()
        .expect("zwp_pointer_gestures_v1 global must be advertised")
        .clone();
    let pointer = client.data.pointer.as_ref().expect("wl_pointer").clone();
    let _swipe = gestures.get_swipe_gesture(&pointer, &client.qh, ());
    let _pinch = gestures.get_pinch_gesture(&pointer, &client.qh, ());
    let _hold = gestures.get_hold_gesture(&pointer, &client.qh, ());
    client.roundtrip(&mut comp);

    // Move pointer onto the mapped window so it has pointer focus.
    handle_pointer_motion_at(comp.state_mut(), Point::from((400.0, 300.0)), ts(10));
    client.roundtrip(&mut comp);

    // 1. Unbound swipe gesture forwards begin/update/end to client.
    handle_gesture_swipe_begin_raw(comp.state_mut(), 3, ts(20));
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((-25.5, 12.25)),
        Point::from((-25.5, 12.25)),
        ts(30),
    );
    handle_gesture_swipe_end_raw(comp.state_mut(), false, ts(40));

    // 2. Pinch gesture forwards begin/update/end to client.
    handle_gesture_pinch_begin_raw(comp.state_mut(), 2, ts(50));
    handle_gesture_pinch_update_raw(
        comp.state_mut(),
        Point::from((4.0, -2.0)),
        1.5,
        15.0,
        ts(60),
    );
    handle_gesture_pinch_end_raw(comp.state_mut(), true, ts(70));

    // 3. Hold gesture forwards begin/end to client.
    handle_gesture_hold_begin_raw(comp.state_mut(), 3, ts(80));
    handle_gesture_hold_end_raw(comp.state_mut(), false, ts(90));
    client.roundtrip(&mut comp);

    assert_eq!(client.data.swipe_begins, vec![3]);
    assert_eq!(client.data.swipe_updates.len(), 1);
    assert!((client.data.swipe_updates[0].0 - (-25.5)).abs() < 1e-2);
    assert!((client.data.swipe_updates[0].1 - 12.25).abs() < 1e-2);
    assert_eq!(client.data.swipe_ends, vec![false]);

    assert_eq!(client.data.pinch_begins, vec![2]);
    assert_eq!(client.data.pinch_updates.len(), 1);
    assert!((client.data.pinch_updates[0].2 - 1.5).abs() < 1e-2);
    assert!((client.data.pinch_updates[0].3 - 15.0).abs() < 1e-2);
    assert_eq!(client.data.pinch_ends, vec![true]);

    assert_eq!(client.data.hold_begins, vec![3]);
    assert_eq!(client.data.hold_ends, vec![false]);

    // 4. Session lock strictly suppresses all pointer gesture delivery.
    let lock_mgr = client
        .data
        .session_lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .clone();
    let lock = lock_mgr.lock(&client.qh, ());
    client.roundtrip(&mut comp);
    assert!(client.data.session_locked);

    client.data.swipe_begins.clear();
    client.data.pinch_begins.clear();
    client.data.hold_begins.clear();

    handle_gesture_swipe_begin_raw(comp.state_mut(), 3, ts(100));
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((50.0, 0.0)),
        Point::from((50.0, 0.0)),
        ts(110),
    );
    handle_gesture_swipe_end_raw(comp.state_mut(), false, ts(120));
    handle_gesture_pinch_begin_raw(comp.state_mut(), 2, ts(130));
    handle_gesture_pinch_end_raw(comp.state_mut(), false, ts(140));
    handle_gesture_hold_begin_raw(comp.state_mut(), 3, ts(150));
    handle_gesture_hold_end_raw(comp.state_mut(), false, ts(160));
    client.roundtrip(&mut comp);

    assert!(client.data.swipe_begins.is_empty());
    assert!(client.data.pinch_begins.is_empty());
    assert!(client.data.hold_begins.is_empty());

    lock.unlock_and_destroy();
    client.roundtrip(&mut comp);
}

#[test]
fn configured_three_finger_swipe_cycles_workspaces_and_suppresses_client_delivery() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    cfg.gestures.swipe_threshold = 100.0;
    cfg.gestures.swipes = vec![
        SwipeBinding {
            fingers: 3,
            direction: SwipeDirection::Left,
            action: ShellAction::Core(CoreAction::FocusWorkspaceNext),
        },
        SwipeBinding {
            fingers: 3,
            direction: SwipeDirection::Right,
            action: ShellAction::Core(CoreAction::FocusWorkspacePrev),
        },
    ];

    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);

    let gestures = client
        .data
        .pointer_gestures
        .as_ref()
        .expect("zwp_pointer_gestures_v1")
        .clone();
    let pointer = client.data.pointer.as_ref().expect("wl_pointer").clone();
    let _swipe = gestures.get_swipe_gesture(&pointer, &client.qh, ());
    client.roundtrip(&mut comp);

    handle_pointer_motion_at(comp.state_mut(), Point::from((400.0, 300.0)), ts(10));
    client.roundtrip(&mut comp);

    // Populate persistent workspaces "1", "2", "3" and start on "1".
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "3".to_string(),
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();

    let active_ws = |c: &HeadlessCompositor| -> String {
        let ws = c.state().core.monitors[mid].active_workspace;
        c.state().core.workspaces[ws].name.clone()
    };
    assert_eq!(active_ws(&comp), "1");

    // 1. 3-finger swipe left crossing threshold switches "1" -> "2" and suppresses client delivery.
    handle_gesture_swipe_begin_raw(comp.state_mut(), 3, ts(20));
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((-60.0, 10.0)),
        Point::from((-60.0, 10.0)),
        ts(30),
    );
    assert_eq!(
        active_ws(&comp),
        "1",
        "below threshold should not switch yet"
    );
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((-50.0, -5.0)),
        Point::from((-50.0, -5.0)),
        ts(40),
    );
    assert_eq!(
        active_ws(&comp),
        "2",
        "crossing threshold should switch to next workspace"
    );
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((-150.0, 0.0)),
        Point::from((-150.0, 0.0)),
        ts(50),
    );
    assert_eq!(
        active_ws(&comp),
        "2",
        "same gesture must trigger at most once"
    );
    handle_gesture_swipe_end_raw(comp.state_mut(), false, ts(60));
    client.roundtrip(&mut comp);
    assert!(
        client.data.swipe_begins.is_empty(),
        "compositor-bound 3-finger swipe must be suppressed from client"
    );

    // 2. Cancelled 3-finger swipe below threshold does not switch workspaces.
    handle_gesture_swipe_begin_raw(comp.state_mut(), 3, ts(70));
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((-80.0, 0.0)),
        Point::from((-80.0, 0.0)),
        ts(80),
    );
    handle_gesture_swipe_end_raw(comp.state_mut(), true, ts(90));
    assert_eq!(active_ws(&comp), "2");

    // 3. 3-finger swipe right switches back "2" -> "1".
    handle_gesture_swipe_begin_raw(comp.state_mut(), 3, ts(100));
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((120.0, 0.0)),
        Point::from((120.0, 0.0)),
        ts(110),
    );
    handle_gesture_swipe_end_raw(comp.state_mut(), false, ts(120));
    assert_eq!(active_ws(&comp), "1");

    // 4. Unbound 4-finger swipe forwards to the focused client surface.
    handle_pointer_motion_at(comp.state_mut(), Point::from((410.0, 310.0)), ts(125));
    client.roundtrip(&mut comp);
    handle_gesture_swipe_begin_raw(comp.state_mut(), 4, ts(130));
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((-140.0, 0.0)),
        Point::from((-140.0, 0.0)),
        ts(140),
    );
    handle_gesture_swipe_end_raw(comp.state_mut(), false, ts(150));
    client.roundtrip(&mut comp);
    assert_eq!(active_ws(&comp), "1");
    assert_eq!(client.data.swipe_begins, vec![4]);
    assert_eq!(client.data.swipe_ends, vec![false]);

    // 5. While session-locked, 3-finger swipe must NOT switch workspaces.
    let lock_mgr = client
        .data
        .session_lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .clone();
    let lock = lock_mgr.lock(&client.qh, ());
    client.roundtrip(&mut comp);
    assert!(client.data.session_locked);

    handle_gesture_swipe_begin_raw(comp.state_mut(), 3, ts(160));
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((-200.0, 0.0)),
        Point::from((-200.0, 0.0)),
        ts(170),
    );
    handle_gesture_swipe_end_raw(comp.state_mut(), false, ts(180));
    assert_eq!(
        active_ws(&comp),
        "1",
        "workspace swipe binding must be suppressed while session is locked"
    );

    lock.unlock_and_destroy();
    client.roundtrip(&mut comp);
}

fn sample_tablet_descriptor() -> TabletDescriptor {
    TabletDescriptor {
        name: "Wacom Intuos Pro".to_string(),
        usb_id: Some((0x056a, 0x0357)),
        syspath: Some(PathBuf::from("/sys/devices/virtual/input/input99")),
    }
}

fn sample_stylus_descriptor() -> TabletToolDescriptor {
    TabletToolDescriptor {
        tool_type: TabletToolType::Pen,
        hardware_serial: 0x1234_5678,
        hardware_id_wacom: 0x0822,
        capabilities: TabletToolCapabilities::PRESSURE
            | TabletToolCapabilities::DISTANCE
            | TabletToolCapabilities::TILT
            | TabletToolCapabilities::ROTATION
            | TabletToolCapabilities::SLIDER
            | TabletToolCapabilities::WHEEL,
    }
}

#[test]
fn tablet_v2_proximity_motion_pressure_tilt_tip_button_and_cursor_image() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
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

    // Bind `zwp_tablet_manager_v2` -> `zwp_tablet_seat_v2` on c1.
    let tablet_mgr = c1
        .data
        .tablet_manager
        .as_ref()
        .expect("zwp_tablet_manager_v2 global must be advertised")
        .clone();
    let seat = c1.data.seat.as_ref().expect("wl_seat").clone();
    c1.data.tablet_seat = Some(tablet_mgr.get_tablet_seat(&seat, &c1.qh, ()));
    c1.roundtrip(&mut comp);

    // Register tablet device on the seat and verify client receives `tablet_added` + metadata.
    let tablet_desc = sample_tablet_descriptor();
    let tool_desc = sample_stylus_descriptor();
    let dh = comp.state().display_handle.clone();
    comp.state()
        .seat
        .tablet_seat()
        .add_wp_tablet(&dh, &tablet_desc);
    c1.roundtrip(&mut comp);
    assert_eq!(c1.data.tablet_names, vec!["Wacom Intuos Pro"]);
    assert_eq!(c1.data.tablet_done_count, 1);

    // 1. ProximityIn over win1 at (r1.x + 20, r1.y + 30) with CSD offset (12, 16) -> local (32, 46).
    let p_in = Point::<f64, Logical>::from((f64::from(r1.x + 20), f64::from(r1.y + 30)));
    handle_tablet_tool_proximity_raw(
        comp.state_mut(),
        &tablet_desc,
        &tool_desc,
        ProximityState::In,
        p_in,
        Some(TabletAxisFrame::new().pressure(0.25).tilt(10.0, -5.0)),
        ts(100),
    );
    c1.roundtrip(&mut comp);

    assert_eq!(comp.state().pointer.location, p_in);
    assert_eq!(c1.data.tablet_tools.len(), 1);
    assert_eq!(c1.data.tablet_proximity_ins.len(), 1);
    assert_eq!(c1.data.tablet_motions.last().copied(), Some((32.0, 46.0)));
    assert_eq!(c1.data.tablet_tilts.last().copied(), Some((10.0, -5.0)));
    assert!(
        c1.data
            .tablet_pressures
            .last()
            .is_some_and(|&p| (16380..=16390).contains(&p)),
        "expected ~0.25 * 65535 pressure, got {:?}",
        c1.data.tablet_pressures
    );
    assert!(c1.data.tablet_frames >= 1);

    // 2. Client sets a custom cursor surface on the tablet tool -> `TabletSeatHandler::tablet_tool_image`.
    let prox_serial = c1.data.tablet_proximity_ins[0];
    let cursor_surface = c1
        .data
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&c1.qh, ());
    let (_cursor_pool, cursor_buf) = c1.create_shm_buffer(16, 16);
    cursor_surface.attach(Some(&cursor_buf), 0, 0);
    cursor_surface.commit();
    comp.state_mut().redraw_requested.clear();
    c1.data.tablet_tools[0].set_cursor(prox_serial, Some(&cursor_surface), 4, 6);
    c1.roundtrip(&mut comp);
    assert!(
        matches!(comp.state().cursor_status, CursorImageStatus::Surface(_)),
        "tablet_tool_image must update cursor_status to Surface, got {:?}",
        comp.state().cursor_status
    );
    assert!(
        comp.state().redraw_requested.contains(&mid),
        "tablet_tool_image must request cursor redraw on active monitor"
    );

    // 3. Axis update with all axes (pressure, distance, tilt, rotation, slider, wheel).
    let p_move = Point::<f64, Logical>::from((f64::from(r1.x + 50), f64::from(r1.y + 60)));
    handle_tablet_tool_axis_raw(
        comp.state_mut(),
        &tool_desc,
        p_move,
        Some(
            TabletAxisFrame::new()
                .pressure(0.5)
                .distance(0.1)
                .tilt(15.0, 20.0)
                .rotation(45.0)
                .slider(0.25)
                .wheel(15.0, 1),
        ),
        ts(110),
    );
    c1.roundtrip(&mut comp);
    assert_eq!(c1.data.tablet_motions.last().copied(), Some((62.0, 76.0)));
    assert!(
        c1.data
            .tablet_pressures
            .last()
            .is_some_and(|&p| (32765..=32770).contains(&p)),
        "expected ~0.5 * 65535 pressure, got {:?}",
        c1.data.tablet_pressures
    );
    assert!(
        c1.data
            .tablet_distances
            .last()
            .is_some_and(|&d| (6550..=6560).contains(&d)),
        "expected ~0.1 * 65535 distance, got {:?}",
        c1.data.tablet_distances
    );
    assert_eq!(c1.data.tablet_tilts.last().copied(), Some((15.0, 20.0)));
    assert_eq!(c1.data.tablet_rotations.last().copied(), Some(45.0));
    assert!(
        c1.data
            .tablet_sliders
            .last()
            .is_some_and(|&s| (16380..=16390).contains(&s)),
        "expected ~0.25 * 65535 slider, got {:?}",
        c1.data.tablet_sliders
    );
    assert_eq!(c1.data.tablet_wheels.last().copied(), Some((15.0, 1)));

    // 4. TipDown focuses win1 and delivers `down`.
    assert_eq!(comp.state().core.derived_focused_window(), Some(win2_id));
    handle_tablet_tool_tip_raw(
        comp.state_mut(),
        &tool_desc,
        TabletToolTipState::Down,
        p_move,
        Some(TabletAxisFrame::new().pressure(0.75)),
        ts(120),
    );
    c1.roundtrip(&mut comp);
    assert_eq!(
        comp.state().core.derived_focused_window(),
        Some(win1_id),
        "stylus TipDown must focus the target window"
    );
    assert_eq!(c1.data.tablet_downs.len(), 1);

    // 5. Stylus button press + release (`BTN_STYLUS = 0x14b`).
    const BTN_STYLUS: u32 = 0x14b;
    handle_tablet_tool_button_raw(
        comp.state_mut(),
        &tool_desc,
        BTN_STYLUS,
        ButtonState::Pressed,
        ts(130),
    );
    handle_tablet_tool_button_raw(
        comp.state_mut(),
        &tool_desc,
        BTN_STYLUS,
        ButtonState::Released,
        ts(140),
    );
    c1.roundtrip(&mut comp);
    assert_eq!(
        c1.data.tablet_buttons,
        vec![
            (BTN_STYLUS, zwp_tablet_tool_v2::ButtonState::Pressed),
            (BTN_STYLUS, zwp_tablet_tool_v2::ButtonState::Released),
        ]
    );

    // 6. TipUp and ProximityOut.
    handle_tablet_tool_tip_raw(
        comp.state_mut(),
        &tool_desc,
        TabletToolTipState::Up,
        p_move,
        None,
        ts(150),
    );
    handle_tablet_tool_proximity_raw(
        comp.state_mut(),
        &tablet_desc,
        &tool_desc,
        ProximityState::Out,
        Point::from((0.0, 0.0)),
        None,
        ts(160),
    );
    c1.roundtrip(&mut comp);
    assert_eq!(c1.data.tablet_ups, 1);
    assert_eq!(c1.data.tablet_proximity_outs, 1);
}

#[test]
fn tablet_v2_output_mapping_and_session_lock_suppression() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    cfg.input.tablet.output = Some("DP-2".to_string());
    let mut comp = HeadlessCompositor::new(cfg);
    let mid1 = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));
    let mid2 = comp.add_output("DP-2", (1200, 800), 1.0, (1000, 0));

    // Focus DP-1; `input.tablet.output = "DP-2"` must still map tablet coordinates onto DP-2.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: leaf_core::MonitorTarget::Name("DP-1".to_string()),
        })
        .unwrap();
    assert_eq!(comp.state().core.focused_monitor, Some(mid1));
    assert_eq!(resolve_tablet_monitor(comp.state(), None), Some(mid2));
    assert_eq!(
        map_tablet_normalized(comp.state(), 0.5, 0.5, None, None),
        Some(Point::from((1600.0, 400.0)))
    );

    // If `input.tablet.output` names a disconnected output, fall back to focused monitor (DP-1).
    comp.state_mut().config.input.tablet.output = Some("HDMI-DISCONNECTED".to_string());
    assert_eq!(resolve_tablet_monitor(comp.state(), None), Some(mid1));
    assert_eq!(
        map_tablet_normalized(comp.state(), 0.5, 0.5, None, None),
        Some(Point::from((500.0, 400.0)))
    );
    comp.state_mut().config.input.tablet.output = Some("DP-2".to_string());

    // Map a window on DP-2 (c2) and bind tablet seat on c2, then return focus to DP-1.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: leaf_core::MonitorTarget::Name("DP-2".to_string()),
        })
        .unwrap();
    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, None);
    let tablet_mgr = c2
        .data
        .tablet_manager
        .as_ref()
        .expect("zwp_tablet_manager_v2")
        .clone();
    let seat = c2.data.seat.as_ref().expect("wl_seat").clone();
    c2.data.tablet_seat = Some(tablet_mgr.get_tablet_seat(&seat, &c2.qh, ()));
    c2.roundtrip(&mut comp);

    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: leaf_core::MonitorTarget::Name("DP-1".to_string()),
        })
        .unwrap();
    assert_eq!(comp.state().core.focused_monitor, Some(mid1));

    let tablet_desc = sample_tablet_descriptor();
    let tool_desc = sample_stylus_descriptor();
    let p_dp2 = map_tablet_normalized(comp.state(), 0.5, 0.5, None, None).unwrap();
    handle_tablet_tool_proximity_raw(
        comp.state_mut(),
        &tablet_desc,
        &tool_desc,
        ProximityState::In,
        p_dp2,
        None,
        ts(200),
    );
    c2.roundtrip(&mut comp);
    assert_eq!(c2.data.tablet_proximity_ins.len(), 1);
    assert_eq!(c2.data.tablet_motions.last().copied(), Some((600.0, 400.0)));

    // Lock the session: active stylus must immediately receive `proximity_out`, and all
    // subsequent tablet events while locked must be suppressed.
    let lock_mgr = c2
        .data
        .session_lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .clone();
    let lock = lock_mgr.lock(&c2.qh, ());
    c2.roundtrip(&mut comp);
    assert!(c2.data.session_locked);
    assert_eq!(
        c2.data.tablet_proximity_outs, 1,
        "locking session must send proximity_out to active tablet tools"
    );

    c2.data.tablet_proximity_ins.clear();
    c2.data.tablet_motions.clear();
    c2.data.tablet_downs.clear();
    c2.data.tablet_buttons.clear();

    handle_tablet_tool_proximity_raw(
        comp.state_mut(),
        &tablet_desc,
        &tool_desc,
        ProximityState::In,
        p_dp2,
        Some(TabletAxisFrame::new().pressure(0.5)),
        ts(210),
    );
    handle_tablet_tool_axis_raw(
        comp.state_mut(),
        &tool_desc,
        p_dp2,
        Some(TabletAxisFrame::new().pressure(0.8)),
        ts(220),
    );
    handle_tablet_tool_tip_raw(
        comp.state_mut(),
        &tool_desc,
        TabletToolTipState::Down,
        p_dp2,
        None,
        ts(230),
    );
    handle_tablet_tool_button_raw(
        comp.state_mut(),
        &tool_desc,
        0x14b,
        ButtonState::Pressed,
        ts(240),
    );
    c2.roundtrip(&mut comp);
    assert!(
        c2.data.tablet_proximity_ins.is_empty()
            && c2.data.tablet_motions.is_empty()
            && c2.data.tablet_downs.is_empty()
            && c2.data.tablet_buttons.is_empty(),
        "desktop tablet events must be suppressed while session is locked"
    );
    assert_eq!(
        comp.state().core.focused_monitor,
        Some(mid1),
        "tablet TipDown must not change desktop focus while session is locked"
    );

    // Unlocking resumes normal tablet delivery.
    lock.unlock_and_destroy();
    c2.roundtrip(&mut comp);

    handle_tablet_tool_proximity_raw(
        comp.state_mut(),
        &tablet_desc,
        &tool_desc,
        ProximityState::In,
        p_dp2,
        None,
        ts(250),
    );
    c2.roundtrip(&mut comp);
    assert_eq!(c2.data.tablet_proximity_ins.len(), 1);
}

#[test]
fn shortcuts_inhibit_resets_modal_state_gates_pointer_gestures_and_honors_escape_chord() {
    let mut cfg = Config::default();
    cfg.general.quasi_modifier = Some(Modifier::Super);
    cfg.general.quasi_mode = "layout".to_string();
    cfg.modes.insert(
        "default".to_string(),
        ModeConfig {
            name: "default".to_string(),
            one_shot: false,
            binds: vec![Keybind {
                chord: KeyChord {
                    modifiers: vec![Modifier::Super],
                    key: "x".to_string(),
                    raw: "Mod4+x".to_string(),
                },
                action: ShellAction::Core(CoreAction::Close { target: None }),
                allow_when_locked: false,
                allow_when_inhibited: false,
                repeat: false,
            }],
        },
    );
    cfg.modes.insert(
        "layout".to_string(),
        ModeConfig {
            name: "layout".to_string(),
            one_shot: false,
            binds: vec![],
        },
    );

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (surf, _xs, _tl, _pool, _buf) = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);

    // Latch into `layout` mode before the client activates a shortcuts inhibitor.
    comp.state_mut().set_keybind_mode("layout".to_string());
    assert!(comp.state().keybinds.is_modal_active());

    let manager = client
        .data
        .shortcuts_inhibit_manager
        .as_ref()
        .expect("zwp_keyboard_shortcuts_inhibit_manager_v1");
    let seat = client.data.seat.as_ref().expect("wl_seat");
    let _inhibitor = manager.inhibit_shortcuts(&surf, seat, &client.qh, ());
    client.roundtrip(&mut comp);
    assert_eq!(client.data.shortcuts_inhibit_active_events, 1);

    // Activating an inhibitor must reset latched modal state back to `"default"`.
    assert!(
        !comp.state().keybinds.is_modal_active(),
        "activating shortcuts inhibitor must reset latched modal state"
    );
    assert_eq!(comp.state().keybinds.current_mode(), "default");

    // While inhibited, `Mod4 + click` must NOT be intercepted as a WM pointer gesture.
    handle_pointer_motion_at(comp.state_mut(), Point::from((400.0, 300.0)), ts(10));
    client.roundtrip(&mut comp);
    client.data.pointer_buttons.clear();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(15),
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(20));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(25));
    client.roundtrip(&mut comp);
    assert!(
        comp.state().pointer.grab.is_none(),
        "Mod4+click must not start a WM grab while shortcuts are inhibited"
    );
    assert_eq!(
        client.data.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ],
        "pointer click must forward to the inhibiting client even while Mod4 is held"
    );

    // Press the uninhibitable compositor escape chord (`Super+Shift+Escape`).
    // `KEY_LEFTMETA` is already held from above; add `Shift` then `Escape`.
    client.data.received_keys.clear();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTSHIFT),
        KeyState::Pressed,
        ts(30),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_ESC),
        KeyState::Pressed,
        ts(35),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_ESC),
        KeyState::Released,
        ts(40),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTSHIFT),
        KeyState::Released,
        ts(45),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(50),
    );
    client.roundtrip(&mut comp);

    assert_eq!(
        client.data.shortcuts_inhibit_inactive_events, 1,
        "Super+Shift+Escape must deactivate the active shortcuts inhibitor"
    );
    assert!(
        !leaf::handlers::shortcuts_inhibit::is_shortcuts_inhibited(comp.state()),
        "shortcuts must no longer be inhibited after escape chord"
    );
    assert!(
        !client
            .data
            .received_keys
            .iter()
            .any(|&(k, _)| k == KEY_ESC - 8),
        "Escape key of compositor escape chord must not leak to the client"
    );

    // Calling `reevaluate_focus()` while focus remains on the same surface must NOT re-activate
    // the escaped inhibitor.
    comp.state_mut().reevaluate_focus();
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.shortcuts_inhibit_active_events, 1,
        "escaped inhibitor must stay inactive until focus leaves and re-enters"
    );
    assert!(!leaf::handlers::shortcuts_inhibit::is_shortcuts_inhibited(
        comp.state()
    ));

    // Verify `--nested-mod alt` remaps the escape chord to `Alt+Shift+Escape`.
    comp.state_mut().nested_mod = Some(Modifier::Alt);
    // Destroy & recreate inhibitor so it activates again on the focused surface.
    _inhibitor.destroy();
    client.roundtrip(&mut comp);
    let manager = client
        .data
        .shortcuts_inhibit_manager
        .as_ref()
        .expect("zwp_keyboard_shortcuts_inhibit_manager_v1");
    let seat = client.data.seat.as_ref().expect("wl_seat");
    let _inhibitor2 = manager.inhibit_shortcuts(&surf, seat, &client.qh, ());
    client.roundtrip(&mut comp);
    assert!(leaf::handlers::shortcuts_inhibit::is_shortcuts_inhibited(
        comp.state()
    ));

    press_chord(&mut comp, &[KEY_LEFTALT, KEY_LEFTSHIFT], KEY_ESC, 100);
    client.roundtrip(&mut comp);
    assert!(
        !leaf::handlers::shortcuts_inhibit::is_shortcuts_inhibited(comp.state()),
        "Alt+Shift+Escape must escape shortcuts inhibitor when --nested-mod alt is active"
    );
}

#[test]
fn non_grab_button_release_during_active_grab_forwards_to_client() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1280, 800), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (_surface, _xdg, _top, _pool, _buf) = client.spawn_mapped_window(&mut comp, None);
    let win_id = comp
        .state()
        .core
        .derived_focused_window()
        .expect("focused window");

    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating { target: None })
        .expect("toggle floating");
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: Rect::new(200, 150, 400, 300),
        })
        .expect("set floating rect");
    client.roundtrip(&mut comp);

    handle_pointer_motion_at(comp.state_mut(), Point::from((350.0, 250.0)), ts(10));
    client.roundtrip(&mut comp);
    client.data.pointer_buttons.clear();

    // Press `BTN_RIGHT` BEFORE any compositor grab starts: forwarded to client.
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Pressed, ts(20));
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.pointer_buttons,
        vec![(BTN_RIGHT, wl_pointer::ButtonState::Pressed)]
    );
    client.data.pointer_buttons.clear();

    // Now start a `Mod4 + BTN_LEFT` MoveFloating grab while `BTN_RIGHT` is still held.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(25),
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(30));
    assert!(matches!(
        comp.state().pointer.grab,
        Some(leaf::input::pointer::ActivePointerGrab {
            button: BTN_LEFT,
            kind: leaf::input::pointer::PointerGrab::MoveFloating { .. },
        })
    ));

    // Releasing `BTN_RIGHT` (pressed before grab, not suppressed) must forward to client
    // while keeping the `BTN_LEFT` grab active.
    handle_pointer_button_raw(comp.state_mut(), BTN_RIGHT, ButtonState::Released, ts(35));
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.pointer_buttons,
        vec![(BTN_RIGHT, wl_pointer::ButtonState::Released)],
        "non-grab button pressed before grab must receive its Released event"
    );
    assert!(
        comp.state().pointer.grab.is_some(),
        "releasing non-grab button must not terminate the active BTN_LEFT grab"
    );

    // Clean up grab.
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(40));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(45),
    );
    assert!(comp.state().pointer.grab.is_none());
}

#[test]
fn cursor_hide_when_typing_unhides_on_pointer_and_preserves_client_hidden() {
    let mut cfg = Config::default();
    cfg.cursor.hide_when_typing = true;
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (800, 600), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.spawn_mapped_window(&mut comp, None);

    // Hover window so client receives wl_pointer.enter and we have a serial for set_cursor.
    handle_pointer_motion_at(comp.state_mut(), Point::from((400.0, 300.0)), ts(10));
    client.roundtrip(&mut comp);
    let enter_serial = client
        .data
        .pointer_enter_serial
        .expect("client must receive wl_pointer.enter");

    assert!(!comp.state().cursor_auto_hidden);
    assert!(!matches!(
        comp.state().effective_cursor_status(),
        CursorImageStatus::Hidden
    ));

    // 1. Pure modifier key press must NOT hide the cursor.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTSHIFT),
        KeyState::Pressed,
        ts(20),
    );
    assert!(
        !comp.state().cursor_auto_hidden,
        "pure modifier key must not trigger hide-when-typing"
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTSHIFT),
        KeyState::Released,
        ts(25),
    );

    // 2. Non-modifier key press hides the cursor without clobbering `cursor_status`.
    comp.state_mut().redraw_requested.clear();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_A),
        KeyState::Pressed,
        ts(30),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_A),
        KeyState::Released,
        ts(35),
    );
    assert!(comp.state().cursor_auto_hidden);
    assert!(matches!(
        comp.state().effective_cursor_status(),
        CursorImageStatus::Hidden
    ));
    assert!(
        !matches!(comp.state().cursor_status, CursorImageStatus::Hidden),
        "auto-hide must not clobber underlying cursor_status"
    );
    assert!(
        comp.state().redraw_requested.contains(&mid),
        "cursor hide transition must request cursor redraw"
    );

    // 3. Pointer motion unhides cleanly.
    comp.state_mut().redraw_requested.clear();
    handle_pointer_motion_at(comp.state_mut(), Point::from((410.0, 300.0)), ts(40));
    assert!(!comp.state().cursor_auto_hidden);
    assert!(!matches!(
        comp.state().effective_cursor_status(),
        CursorImageStatus::Hidden
    ));
    assert!(comp.state().redraw_requested.contains(&mid));

    // 4. Typing hides again; pointer button unhides.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_A),
        KeyState::Pressed,
        ts(50),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_A),
        KeyState::Released,
        ts(55),
    );
    assert!(comp.state().cursor_auto_hidden);
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(60));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(65));
    assert!(
        !comp.state().cursor_auto_hidden,
        "pointer button must unhide cursor"
    );

    // 5. Typing hides again; pointer scroll axis unhides.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_A),
        KeyState::Pressed,
        ts(70),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_A),
        KeyState::Released,
        ts(75),
    );
    assert!(comp.state().cursor_auto_hidden);
    handle_pointer_axis_raw(
        comp.state_mut(),
        AxisSource::Wheel,
        None,
        Some(10.0),
        None,
        Some(120.0),
        AxisRelativeDirection::Identical,
        AxisRelativeDirection::Identical,
        1.0,
        ts(80),
    );
    assert!(
        !comp.state().cursor_auto_hidden,
        "pointer axis must unhide cursor"
    );

    // 6. Client explicitly requests `CursorImageStatus::Hidden`; typing + pointer unhide
    //    must preserve the client's hidden cursor instead of restoring a default cursor.
    client
        .data
        .pointer
        .as_ref()
        .expect("wl_pointer")
        .set_cursor(enter_serial, None, 0, 0);
    client.roundtrip(&mut comp);
    assert!(matches!(
        comp.state().cursor_status,
        CursorImageStatus::Hidden
    ));

    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_A),
        KeyState::Pressed,
        ts(90),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_A),
        KeyState::Released,
        ts(95),
    );
    assert!(comp.state().cursor_auto_hidden);

    handle_pointer_motion_at(comp.state_mut(), Point::from((420.0, 300.0)), ts(100));
    assert!(!comp.state().cursor_auto_hidden);
    assert!(
        matches!(comp.state().cursor_status, CursorImageStatus::Hidden),
        "client-requested Hidden cursor must survive auto-hide/unhide cycle"
    );
    assert!(
        matches!(
            comp.state().effective_cursor_status(),
            CursorImageStatus::Hidden
        ),
        "effective cursor status must remain Hidden when client requested Hidden"
    );
}

#[test]
fn cursor_hide_after_inactive_ms_timer_expiry_reset_and_reload() {
    let mut cfg = Config::default();
    cfg.cursor.hide_after_inactive_ms = Some(200);
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (800, 600), 1.0, (0, 0));

    // Armed at startup; not hidden yet.
    assert!(!comp.state().cursor_auto_hidden);
    assert!(comp.state().cursor_inactivity_timer.is_some());

    // Pointer activity before expiry resets the timer and keeps cursor visible.
    std::thread::sleep(Duration::from_millis(20));
    comp.dispatch();
    handle_pointer_motion_at(comp.state_mut(), Point::from((200.0, 200.0)), ts(20));
    assert!(!comp.state().cursor_auto_hidden);

    // Wait for inactivity timer to fire on calloop.
    comp.state_mut().redraw_requested.clear();
    let hidden = poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
        comp.dispatch();
        comp.state().cursor_auto_hidden
    });
    assert!(
        hidden,
        "cursor must auto-hide after hide_after_inactive_ms elapses"
    );
    assert!(matches!(
        comp.state().effective_cursor_status(),
        CursorImageStatus::Hidden
    ));
    assert!(comp.state().redraw_requested.contains(&mid));

    // Pointer motion unhides and re-arms the inactivity timer.
    handle_pointer_motion_at(comp.state_mut(), Point::from((210.0, 200.0)), ts(100));
    assert!(!comp.state().cursor_auto_hidden);
    assert!(comp.state().cursor_inactivity_timer.is_some());

    // Wait for timer to hide again, then reload config disabling inactivity auto-hide.
    let hidden_again = poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
        comp.dispatch();
        comp.state().cursor_auto_hidden
    });
    assert!(hidden_again);

    let mut disabled_cfg = comp.state().config.clone();
    disabled_cfg.cursor.hide_after_inactive_ms = None;
    config_reload::apply_config(comp.state_mut(), disabled_cfg)
        .expect("config reload disabling cursor auto-hide must succeed");
    assert!(
        !comp.state().cursor_auto_hidden,
        "disabling auto-hide on config reload must immediately unhide cursor"
    );
    assert!(
        comp.state().cursor_inactivity_timer.is_none(),
        "disabling hide_after_inactive_ms must cancel active timer"
    );
}

#[test]
fn cursor_inactivity_timer_reschedules_in_place_without_token_churn() {
    let mut cfg = Config::default();
    cfg.cursor.hide_after_inactive_ms = Some(150);
    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (800, 600), 1.0, (0, 0));

    let initial_token = comp
        .state()
        .cursor_inactivity_timer
        .expect("cursor inactivity timer must be armed at startup");

    // Repeated pointer motion events (spanning past the initial 150ms deadline) must keep the
    // exact same calloop `RegistrationToken` (no source removal/re-insertion churn) and
    // reschedule in-place via `TimeoutAction::ToDuration`.
    for step in 1..=5 {
        std::thread::sleep(Duration::from_millis(40));
        handle_pointer_motion_at(
            comp.state_mut(),
            Point::from((100.0 + f64::from(step) * 10.0, 200.0)),
            ts(step * 40),
        );
        comp.dispatch();
        assert_eq!(
            comp.state().cursor_inactivity_timer,
            Some(initial_token),
            "pointer motion step {step} must preserve the exact same RegistrationToken"
        );
        assert!(
            !comp.state().cursor_auto_hidden,
            "cursor must remain visible during continuous pointer activity (step {step})"
        );
    }

    // Once pointer activity stops, the in-place rescheduled timer fires and hides the cursor.
    let hidden = poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
        comp.dispatch();
        comp.state().cursor_auto_hidden
    });
    assert!(
        hidden,
        "in-place rescheduled timer must still hide cursor after inactivity elapses"
    );
    assert!(
        comp.state().cursor_inactivity_timer.is_none(),
        "timer token must clear once inactivity timer fires and drops"
    );

    // Subsequent pointer motion unhides and arms a fresh timer.
    handle_pointer_motion_at(comp.state_mut(), Point::from((250.0, 250.0)), ts(500));
    assert!(!comp.state().cursor_auto_hidden);
    assert!(comp.state().cursor_inactivity_timer.is_some());
}

#[test]
fn focus_follows_mouse_focuses_empty_monitor_debounced() {
    let mut cfg = Config::default();
    cfg.general.focus_follows_mouse = true;
    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (800, 600), 1.0, (0, 0));
    let dp2 = comp.add_output("DP-2", (800, 600), 1.0, (800, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.spawn_mapped_window(&mut comp, None);
    let win1 = comp
        .state()
        .core
        .derived_focused_window()
        .expect("win1 focused on DP-1");
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));

    // Hover win1 on DP-1 first.
    handle_pointer_motion_at(comp.state_mut(), Point::from((400.0, 300.0)), ts(10));
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));
    assert_eq!(comp.state().core.derived_focused_window(), Some(win1));
    assert_eq!(comp.state().pointer.last_hovered_monitor, Some(dp1));

    // Move pointer onto empty second monitor DP-2 -> focuses DP-2.
    handle_pointer_motion_at(comp.state_mut(), Point::from((1200.0, 300.0)), ts(20));
    assert_eq!(
        comp.state().core.focused_monitor,
        Some(dp2),
        "focus-follows-mouse must focus empty monitor DP-2"
    );
    assert_eq!(comp.state().core.derived_focused_window(), None);
    assert_eq!(comp.state().pointer.last_hovered_monitor, Some(dp2));

    // Switch focus back to DP-1 via keyboard/IPC while pointer remains on DP-2.
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Core(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-1".to_string()),
        }),
    )
    .expect("focus DP-1");
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));

    // Small motion within DP-2 must be debounced (last_hovered_monitor == Some(dp2))
    // so it does NOT steal focus back to DP-2.
    handle_pointer_motion_at(comp.state_mut(), Point::from((1210.0, 300.0)), ts(30));
    assert_eq!(
        comp.state().core.focused_monitor,
        Some(dp1),
        "motion within already-hovered empty monitor must be debounced"
    );

    // Move back to DP-1 onto win1, then back onto DP-2 -> focuses DP-2 again.
    handle_pointer_motion_at(comp.state_mut(), Point::from((400.0, 300.0)), ts(40));
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));
    assert_eq!(comp.state().core.derived_focused_window(), Some(win1));

    handle_pointer_motion_at(comp.state_mut(), Point::from((1200.0, 300.0)), ts(50));
    assert_eq!(comp.state().core.focused_monitor, Some(dp2));
}

#[test]
fn warp_cursor_on_keyboard_ipc_focus_and_suppressions() {
    let mut cfg = Config::default();
    cfg.general.focus_follows_mouse = true;
    cfg.general.warp_cursor = WarpCursorMode::Monitor;
    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (800, 600), 1.0, (0, 0));
    let dp2 = comp.add_output("DP-2", (800, 600), 1.0, (800, 0));

    let mut client = TestClient::connect(&mut comp);
    let (win1_surface, _xs1, _xt1, _p1, _b1) = client.spawn_mapped_window(&mut comp, None);
    let win1 = comp.state().core.derived_focused_window().expect("win1");
    let _win2_handle = client.spawn_mapped_window(&mut comp, None);
    let win2 = comp.state().core.derived_focused_window().expect("win2");
    assert_ne!(win1, win2);

    let layout = compute_layout(&comp.state().core, dp1).expect("dp1 layout");
    let rect_for = |wid: WindowId| -> Rect {
        layout
            .leaves
            .iter()
            .find(|l| matches!(l.content, LeafContent::Window(w) if w == wid))
            .expect("window leaf")
            .content_rect
    };
    let r1 = rect_for(win1);
    let r2 = rect_for(win2);

    // Place pointer at an off-center spot inside win2 on DP-1.
    let initial_pos = Point::from((f64::from(r2.x) + 25.0, f64::from(r2.y) + 25.0));
    handle_pointer_motion_at(comp.state_mut(), initial_pos, ts(10));
    client.roundtrip(&mut comp);

    // 1. `warp-cursor "monitor"`: switching window on the SAME monitor must NOT warp.
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Core(CoreAction::Focus {
            direction: FocusDirection::West,
        }),
    )
    .expect("focus west to win1");
    assert_eq!(comp.state().core.derived_focused_window(), Some(win1));
    assert_eq!(
        comp.state().pointer.location,
        initial_pos,
        "warp-cursor=monitor must not warp on same-monitor window focus switch"
    );

    // 2. `warp-cursor "monitor"`: switching to empty monitor DP-2 warps to DP-2 workarea center.
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Core(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-2".to_string()),
        }),
    )
    .expect("focus DP-2");
    assert_eq!(comp.state().core.focused_monitor, Some(dp2));
    assert_eq!(
        comp.state().pointer.location,
        Point::from((1200.0, 300.0)),
        "warp-cursor=monitor must warp to empty monitor workarea center"
    );
    assert_eq!(comp.state().pointer.last_hovered_monitor, Some(dp2));

    // 3. `warp-cursor "window"`: switching back to DP-1 warps to win1 center, and switching
    //    between win1 and win2 warps to win2 center without focus-follows-mouse bounce.
    comp.state_mut().config.general.warp_cursor = WarpCursorMode::Window;
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Core(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-1".to_string()),
        }),
    )
    .expect("focus DP-1");
    let expected_r1_center = Point::from((
        f64::from(r1.x) + f64::from(r1.width) / 2.0,
        f64::from(r1.y) + f64::from(r1.height) / 2.0,
    ));
    assert_eq!(comp.state().pointer.location, expected_r1_center);
    assert_eq!(
        comp.state().pointer.last_hovered_target,
        Some(PointerLeafTarget::Window(win1))
    );

    client.data.pointer_enter_coords.clear();
    client.data.pointer_motion_coords.clear();
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Core(CoreAction::Focus {
            direction: FocusDirection::East,
        }),
    )
    .expect("focus east to win2");
    client.roundtrip(&mut comp);
    let expected_r2_center = Point::from((
        f64::from(r2.x) + f64::from(r2.width) / 2.0,
        f64::from(r2.y) + f64::from(r2.height) / 2.0,
    ));
    assert_eq!(comp.state().core.derived_focused_window(), Some(win2));
    assert_eq!(comp.state().pointer.location, expected_r2_center);
    assert_eq!(
        comp.state().pointer.last_hovered_target,
        Some(PointerLeafTarget::Window(win2))
    );
    assert!(
        !client.data.pointer_enter_coords.is_empty()
            || !client.data.pointer_motion_coords.is_empty(),
        "pointer warp must deliver updated wl_pointer.enter/motion"
    );

    // 4. Non-warping on pointer, touch, and tablet focus events.
    let off_center_w1 = Point::from((f64::from(r1.x) + 15.0, f64::from(r1.y) + 15.0));
    handle_pointer_motion_at(comp.state_mut(), off_center_w1, ts(20));
    assert_eq!(comp.state().core.derived_focused_window(), Some(win1));
    assert_eq!(
        comp.state().pointer.location,
        off_center_w1,
        "pointer focus-follows-mouse must never warp cursor to window center"
    );

    let touch_pos_w2 = Point::from((f64::from(r2.x) + 30.0, f64::from(r2.y) + 30.0));
    handle_touch_down_raw(
        comp.state_mut(),
        TouchSlot::from(Some(1)),
        touch_pos_w2,
        ts(30),
    );
    handle_touch_frame(comp.state_mut());
    handle_touch_up_raw(comp.state_mut(), TouchSlot::from(Some(1)), ts(35));
    handle_touch_frame(comp.state_mut());
    assert_eq!(comp.state().core.derived_focused_window(), Some(win2));
    assert_eq!(
        comp.state().pointer.location,
        off_center_w1,
        "touch focus must never warp the pointer cursor"
    );

    let tablet_desc = sample_tablet_descriptor();
    let tool_desc = TabletToolDescriptor {
        tool_type: TabletToolType::Pen,
        hardware_serial: 0x42,
        hardware_id_wacom: 0,
        capabilities: TabletToolCapabilities::empty(),
    };
    let tablet_pos_w1 = Point::from((f64::from(r1.x) + 40.0, f64::from(r1.y) + 40.0));
    handle_tablet_tool_proximity_raw(
        comp.state_mut(),
        &tablet_desc,
        &tool_desc,
        ProximityState::In,
        tablet_pos_w1,
        None,
        ts(40),
    );
    handle_tablet_tool_tip_raw(
        comp.state_mut(),
        &tool_desc,
        TabletToolTipState::Down,
        tablet_pos_w1,
        None,
        ts(45),
    );
    handle_tablet_tool_tip_raw(
        comp.state_mut(),
        &tool_desc,
        TabletToolTipState::Up,
        tablet_pos_w1,
        None,
        ts(50),
    );
    assert_eq!(comp.state().core.derived_focused_window(), Some(win1));
    assert_eq!(
        comp.state().pointer.location,
        tablet_pos_w1,
        "tablet stylus focus must stay at stylus position and never warp to window center"
    );

    // 5. Suppression during active pointer constraint (`zwp_locked_pointer_v1`).
    let constraints = client
        .data
        .pointer_constraints
        .clone()
        .expect("zwp_pointer_constraints_v1");
    let ptr = client.data.pointer.clone().expect("wl_pointer");
    let locked = constraints.lock_pointer(
        &win1_surface,
        &ptr,
        None,
        Lifetime::Persistent,
        &client.qh,
        (),
    );
    client.roundtrip(&mut comp);
    assert!(
        leaf::handlers::pointer_constraints::has_active_constraint(comp.state()),
        "pointer lock must be active on win1"
    );
    let pos_before_locked_focus = comp.state().pointer.location;
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Core(CoreAction::Focus {
            direction: FocusDirection::East,
        }),
    )
    .expect("focus east while pointer locked");
    assert_eq!(comp.state().core.derived_focused_window(), Some(win2));
    assert_eq!(
        comp.state().pointer.location,
        pos_before_locked_focus,
        "pointer warp must be suppressed when a pointer constraint is active"
    );
    locked.destroy();
    client.roundtrip(&mut comp);

    // 6. Suppression during active compositor pointer grab.
    handle_pointer_motion_at(comp.state_mut(), off_center_w1, ts(60));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(65),
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(70));
    assert!(comp.state().pointer.grab.is_some());
    let pos_during_grab = comp.state().pointer.location;
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Core(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-2".to_string()),
        }),
    )
    .expect("focus DP-2 during grab");
    assert_eq!(
        comp.state().pointer.location,
        pos_during_grab,
        "pointer warp must be suppressed during an active pointer grab"
    );
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(75));
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(80),
    );
    assert!(comp.state().pointer.grab.is_none());

    // 7. Suppression during session lock.
    let lock_mgr = client
        .data
        .session_lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let lock = lock_mgr.lock(&client.qh, ());
    client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());
    let pos_while_locked = comp.state().pointer.location;
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Core(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-1".to_string()),
        }),
    )
    .expect("focus DP-1 while locked");
    assert_eq!(
        comp.state().pointer.location,
        pos_while_locked,
        "pointer warp must be suppressed while session-locked"
    );
    lock.unlock_and_destroy();
    client.roundtrip(&mut comp);
}

#[test]
fn keybind_allow_when_inhibited_bypasses_shortcuts_inhibitor() {
    let cfg = leaf_config::parse_and_validate(
        "<test>",
        r#"
        binds {
            Mod4+h { workspace "2" }
            Mod4+r allow-when-inhibited=#true { workspace "3" }
        }
        "#,
    )
    .expect("inhibit test config should parse");

    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (surf, _xs, _tl, _pool, _buf) = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);

    let manager = client
        .data
        .shortcuts_inhibit_manager
        .as_ref()
        .expect("zwp_keyboard_shortcuts_inhibit_manager_v1");
    let seat = client.data.seat.as_ref().expect("wl_seat");
    let _inhibitor = manager.inhibit_shortcuts(&surf, seat, &client.qh, ());
    client.roundtrip(&mut comp);
    assert_eq!(client.data.shortcuts_inhibit_active_events, 1);

    let active_ws_name = |comp: &HeadlessCompositor| -> String {
        let ws_id = comp
            .state()
            .core
            .monitors
            .get(mid)
            .unwrap()
            .active_workspace;
        comp.state()
            .core
            .workspaces
            .get(ws_id)
            .unwrap()
            .name
            .clone()
    };
    assert_eq!(active_ws_name(&comp), "1");

    // 1. Regular bind (`Mod4+h`, allow-when-inhibited=#false) must forward to the client.
    client.data.received_keys.clear();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(10),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Pressed,
        ts(12),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Released,
        ts(14),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(16),
    );
    client.roundtrip(&mut comp);

    assert_eq!(
        active_ws_name(&comp),
        "1",
        "regular keybind must remain inhibited while shortcuts inhibitor is active"
    );
    let h_evdev = KEY_H - 8;
    assert!(
        client
            .data
            .received_keys
            .iter()
            .any(|&(k, s)| k == h_evdev && s == wl_keyboard::KeyState::Pressed),
        "regular keybind key must forward to inhibiting client, got {:?}",
        client.data.received_keys
    );

    // 2. Opt-in bind (`Mod4+r`, allow-when-inhibited=#true) must execute and not leak to client.
    client.data.received_keys.clear();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(20),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_R),
        KeyState::Pressed,
        ts(22),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_R),
        KeyState::Released,
        ts(24),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(26),
    );
    client.roundtrip(&mut comp);

    assert_eq!(
        active_ws_name(&comp),
        "3",
        "allow-when-inhibited=#true keybind must execute even while shortcuts are inhibited"
    );
    let r_evdev = KEY_R - 8;
    assert!(
        !client.data.received_keys.iter().any(|&(k, _)| k == r_evdev),
        "intercepted allow-when-inhibited key must not leak to inhibiting client, got {:?}",
        client.data.received_keys
    );
}

#[test]
fn keybind_repeat_fires_and_cancels_on_release_modifier_mode_lock_and_reload() {
    let base_kdl = r#"
        input {
            keyboard {
                repeat-delay 30
                repeat-rate 50
            }
        }
        window-rule {
            match window-type="normal"
            floating #true
            floating-rect x=100 y=100 width=400 height=300
        }
        binds {
            Mod4+h repeat=#true { resize "east" 20 }
            Mod4+r { resize "east" 20 }
        }
        mode "other" {
            Escape { enter-mode "default" }
        }
    "#;
    let cfg = leaf_config::parse_and_validate("<test>", base_kdl)
        .expect("repeat test config should parse");

    let mut comp = HeadlessCompositor::new(cfg.clone());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (_surf, _xs, _tl, _pool, _buf) = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);

    let wid = comp
        .state()
        .core
        .derived_focused_window()
        .expect("floating window should be focused");
    let floating_width = |comp: &HeadlessCompositor| -> i32 {
        comp.state()
            .core
            .windows
            .get(wid)
            .expect("window")
            .floating_rect
            .width
    };
    assert_eq!(floating_width(&comp), 400);

    // 1. `repeat=#true` fires immediately on press, repeats after delay, and stops on Keycode release.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(10),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Pressed,
        ts(12),
    );
    assert_eq!(floating_width(&comp), 420);
    assert!(comp.state().keybinds.has_active_repeat());

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while floating_width(&comp) < 460 && std::time::Instant::now() < deadline {
        comp.dispatch();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        floating_width(&comp) >= 460,
        "repeat=#true bind should fire multiple times while held (width={})",
        floating_width(&comp)
    );

    // Release hardware Keycode `KEY_H` while `Mod4` stays held -> repeat stops immediately.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Released,
        ts(20),
    );
    assert!(!comp.state().keybinds.has_active_repeat());
    let width_after_release = floating_width(&comp);
    std::thread::sleep(std::time::Duration::from_millis(70));
    comp.dispatch();
    assert_eq!(
        floating_width(&comp),
        width_after_release,
        "repeat must stop immediately after matching Keycode release"
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(22),
    );

    // 2. Modifier-first release cancels repeat even while the main key stays held.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(30),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Pressed,
        ts(32),
    );
    assert!(comp.state().keybinds.has_active_repeat());
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(34),
    );
    assert!(
        !comp.state().keybinds.has_active_repeat(),
        "releasing required modifier must cancel repeat even while main key is held"
    );
    let width_after_mod_release = floating_width(&comp);
    std::thread::sleep(std::time::Duration::from_millis(70));
    comp.dispatch();
    assert_eq!(floating_width(&comp), width_after_mod_release);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Released,
        ts(36),
    );

    // 3. Mode switch cancels repeat.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(40),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Pressed,
        ts(42),
    );
    assert!(comp.state().keybinds.has_active_repeat());
    comp.state_mut().set_keybind_mode("other".to_string());
    assert!(
        !comp.state().keybinds.has_active_repeat(),
        "mode change must cancel active repeat"
    );
    let width_after_mode = floating_width(&comp);
    std::thread::sleep(std::time::Duration::from_millis(70));
    comp.dispatch();
    assert_eq!(floating_width(&comp), width_after_mode);
    comp.state_mut().reset_interaction_mode();
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Released,
        ts(44),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(46),
    );

    // 4. Session lock cancels repeat.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(50),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Pressed,
        ts(52),
    );
    assert!(comp.state().keybinds.has_active_repeat());
    let lock_mgr = client
        .data
        .session_lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let lock = lock_mgr.lock(&client.qh, ());
    client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());
    assert!(
        !comp.state().keybinds.has_active_repeat(),
        "session lock must cancel active repeat"
    );
    let width_after_lock = floating_width(&comp);
    std::thread::sleep(std::time::Duration::from_millis(70));
    comp.dispatch();
    assert_eq!(floating_width(&comp), width_after_lock);
    lock.unlock_and_destroy();
    client.roundtrip(&mut comp);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Released,
        ts(54),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(56),
    );

    // 5. Config reload cancels repeat.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(60),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Pressed,
        ts(62),
    );
    assert!(comp.state().keybinds.has_active_repeat());
    leaf::config_reload::apply_config(comp.state_mut(), cfg.clone())
        .expect("reload should succeed");
    assert!(
        !comp.state().keybinds.has_active_repeat(),
        "config reload must cancel active repeat"
    );
    let width_after_reload = floating_width(&comp);
    std::thread::sleep(std::time::Duration::from_millis(70));
    comp.dispatch();
    assert_eq!(floating_width(&comp), width_after_reload);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Released,
        ts(64),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(66),
    );

    // 6. `repeat=#false` never auto-repeats.
    let width_before_no_repeat = floating_width(&comp);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(70),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_R),
        KeyState::Pressed,
        ts(72),
    );
    assert_eq!(floating_width(&comp), width_before_no_repeat + 20);
    assert!(!comp.state().keybinds.has_active_repeat());
    std::thread::sleep(std::time::Duration::from_millis(70));
    comp.dispatch();
    assert_eq!(floating_width(&comp), width_before_no_repeat + 20);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_R),
        KeyState::Released,
        ts(74),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(76),
    );

    // 7. `repeat_rate == 0` disables repeat even on `repeat=#true` binds.
    let mut zero_rate_cfg = cfg;
    zero_rate_cfg.input.keyboard.repeat_rate = 0;
    leaf::config_reload::apply_config(comp.state_mut(), zero_rate_cfg)
        .expect("zero-rate reload should succeed");
    let width_before_zero_rate = floating_width(&comp);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(80),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Pressed,
        ts(82),
    );
    assert_eq!(floating_width(&comp), width_before_zero_rate + 20);
    assert!(!comp.state().keybinds.has_active_repeat());
    std::thread::sleep(std::time::Duration::from_millis(70));
    comp.dispatch();
    assert_eq!(floating_width(&comp), width_before_zero_rate + 20);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Released,
        ts(84),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(86),
    );
}

#[test]
fn wl_touch_multi_monitor_routing_per_device_override_fallback_and_reload() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    cfg.input.touch.output = Some("eDP-1".to_string());
    cfg.input.devices.push(DeviceInputRule {
        matcher: DeviceInputMatcher {
            name: Some("ELAN.*Touchscreen".to_string()),
            device_type: Some(InputDeviceType::Touch),
        },
        overrides: DeviceInputOverrides {
            map_to_output: Some("HDMI-A-1".to_string()),
            ..DeviceInputOverrides::default()
        },
    });

    let mut comp = HeadlessCompositor::new(cfg.clone());
    // Three monitors side by side: DP-1 (focused), eDP-1 (global touch target), HDMI-A-1 (per-device target).
    let m_dp1 = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));
    let m_edp1 = comp.add_output("eDP-1", (1200, 800), 1.0, (1000, 0));
    let m_hdmi = comp.add_output("HDMI-A-1", (800, 600), 1.0, (2200, 0));

    // Spawn a client window on each monitor.
    let mut c_dp1 = TestClient::connect(&mut comp);
    let mut c_edp1 = TestClient::connect(&mut comp);
    let mut c_hdmi = TestClient::connect(&mut comp);

    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-1".to_string()),
        })
        .unwrap();
    let _w_dp1 = c_dp1.spawn_mapped_window(&mut comp, None);
    c_dp1.roundtrip(&mut comp);

    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("eDP-1".to_string()),
        })
        .unwrap();
    let _w_edp1 = c_edp1.spawn_mapped_window(&mut comp, None);
    c_edp1.roundtrip(&mut comp);

    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("HDMI-A-1".to_string()),
        })
        .unwrap();
    let _w_hdmi = c_hdmi.spawn_mapped_window(&mut comp, None);
    c_hdmi.roundtrip(&mut comp);

    // Focus DP-1 so neither eDP-1 nor HDMI-A-1 is currently focused.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-1".to_string()),
        })
        .unwrap();
    assert_eq!(comp.state().core.focused_monitor, Some(m_dp1));

    // 1. Global `input.touch.output` routes a generic touch device onto non-focused `eDP-1`.
    assert_eq!(
        resolve_touch_monitor(
            comp.state(),
            Some("event1"),
            Some("Generic HID Touch"),
            Some(m_dp1),
        ),
        Some(m_edp1)
    );
    let edp_pt = map_touch_normalized(
        comp.state(),
        0.25,
        0.5,
        Some("event1"),
        Some("Generic HID Touch"),
        Some(m_dp1),
    )
    .expect("mapped onto eDP-1");
    assert!((edp_pt.x - 1300.0).abs() < 1e-3);
    assert!((edp_pt.y - 400.0).abs() < 1e-3);

    let slot0 = TouchSlot::from(Some(0));
    handle_touch_down_raw(comp.state_mut(), slot0, edp_pt, ts(10));
    handle_touch_frame(comp.state_mut());
    handle_touch_up_raw(comp.state_mut(), slot0, ts(20));
    handle_touch_frame(comp.state_mut());
    c_dp1.roundtrip(&mut comp);
    c_edp1.roundtrip(&mut comp);
    c_hdmi.roundtrip(&mut comp);
    assert_eq!(c_edp1.data.touch_downs.len(), 1);
    assert!((c_edp1.data.touch_downs[0].1 - 300.0).abs() < 1e-3);
    assert!((c_edp1.data.touch_downs[0].2 - 400.0).abs() < 1e-3);
    assert!(c_dp1.data.touch_downs.is_empty());
    assert!(c_hdmi.data.touch_downs.is_empty());

    // 2a. Per-device `map-to-output` via `resolve_device` name fallback (when uncached in
    //     `touch_output_map`) overrides `input.touch.output` and targets `HDMI-A-1`.
    assert_eq!(
        resolve_touch_monitor(
            comp.state(),
            Some("event7"),
            Some("ELAN9008:00 Touchscreen"),
            Some(m_dp1),
        ),
        Some(m_hdmi)
    );
    let hdmi_pt = map_touch_normalized(
        comp.state(),
        0.5,
        0.25,
        Some("event7"),
        Some("ELAN9008:00 Touchscreen"),
        Some(m_dp1),
    )
    .expect("mapped onto HDMI-A-1");
    assert!((hdmi_pt.x - 2600.0).abs() < 1e-3);
    assert!((hdmi_pt.y - 150.0).abs() < 1e-3);

    handle_touch_down_raw(comp.state_mut(), slot0, hdmi_pt, ts(30));
    handle_touch_frame(comp.state_mut());
    handle_touch_up_raw(comp.state_mut(), slot0, ts(40));
    handle_touch_frame(comp.state_mut());
    c_hdmi.roundtrip(&mut comp);
    assert_eq!(c_hdmi.data.touch_downs.len(), 1);
    assert!((c_hdmi.data.touch_downs[0].1 - 400.0).abs() < 1e-3);
    assert!((c_hdmi.data.touch_downs[0].2 - 150.0).abs() < 1e-3);

    // 2b. Cached sysname entry in `state.touch_output_map` takes precedence even without a name.
    comp.state_mut()
        .touch_output_map
        .insert("event9".to_string(), Some("HDMI-A-1".to_string()));
    assert_eq!(
        resolve_touch_monitor(comp.state(), Some("event9"), None, Some(m_dp1)),
        Some(m_hdmi)
    );

    // 2c. Negative cache entry (`None`) in `state.touch_output_map` short-circuits
    //     `resolve_device` even if the device name would otherwise match a `device` rule.
    comp.state_mut()
        .touch_output_map
        .insert("event10".to_string(), None);
    assert_eq!(
        resolve_touch_monitor(
            comp.state(),
            Some("event10"),
            Some("ELAN9008:00 Touchscreen"),
            Some(m_dp1),
        ),
        Some(m_edp1),
        "negative cache entry must skip resolve_device and fall through to global input.touch.output"
    );

    // 3. Disconnecting the per-device target (`HDMI-A-1`) falls back cleanly to `input.touch.output`
    //    (`eDP-1`), and disconnecting `eDP-1` falls back to `output_monitor` / `focused_monitor` (`DP-1`).
    comp.remove_output(m_hdmi);
    assert_eq!(
        resolve_touch_monitor(
            comp.state(),
            Some("event7"),
            Some("ELAN9008:00 Touchscreen"),
            Some(m_dp1),
        ),
        Some(m_edp1),
        "disconnected per-device output must fall back to global input.touch.output"
    );

    comp.remove_output(m_edp1);
    assert_eq!(
        resolve_touch_monitor(
            comp.state(),
            Some("event7"),
            Some("ELAN9008:00 Touchscreen"),
            None,
        ),
        Some(m_dp1),
        "disconnected global and per-device outputs must fall back to focused/first monitor"
    );

    // Hotplugging `HDMI-A-1` back automatically resumes targeting it.
    let m_hdmi_reconnected = comp.add_output("HDMI-A-1", (800, 600), 1.0, (1000, 0));
    assert_eq!(
        resolve_touch_monitor(
            comp.state(),
            Some("event7"),
            Some("ELAN9008:00 Touchscreen"),
            None,
        ),
        Some(m_hdmi_reconnected)
    );

    // 4. Live config reload clears stale `touch_output_map` entries and applies updated routing.
    let mut reloaded_cfg = cfg;
    reloaded_cfg.input.touch.output = Some("DP-1".to_string());
    reloaded_cfg.input.devices.clear();
    config_reload::apply_config(comp.state_mut(), reloaded_cfg)
        .expect("reloaded config should apply cleanly");
    assert!(
        comp.state().touch_output_map.is_empty(),
        "apply_config must clear cached touch_output_map"
    );
    assert_eq!(
        resolve_touch_monitor(
            comp.state(),
            Some("event9"),
            Some("ELAN9008:00 Touchscreen"),
            Some(m_hdmi_reconnected),
        ),
        Some(m_dp1),
        "reloaded input.touch.output must take effect immediately"
    );
}

#[test]
fn cancel_all_input_grabs_unsets_grabs_before_releasing_held_buttons() {
    use std::sync::{Arc, Mutex};

    use leaf::state::{DndIcon, LeafState, PointerFocusTarget};
    use smithay::input::pointer::{
        AxisFrame, ButtonEvent, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
        GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
        GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    };
    use smithay::utils::{SERIAL_COUNTER, Serial};

    #[derive(Default)]
    struct GrabLog {
        unset_called: bool,
        button_called: bool,
    }

    struct RecordingDndGrab {
        start_data: GrabStartData<LeafState>,
        log: Arc<Mutex<GrabLog>>,
    }

    impl PointerGrab<LeafState> for RecordingDndGrab {
        fn motion(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
            _event: &MotionEvent,
        ) {
        }

        fn relative_motion(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
            _event: &RelativeMotionEvent,
        ) {
        }

        fn button(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _event: &ButtonEvent,
        ) {
            self.log.lock().unwrap().button_called = true;
        }

        fn axis(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _details: AxisFrame,
        ) {
        }

        fn frame(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
        ) {
        }

        fn gesture_swipe_begin(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _event: &GestureSwipeBeginEvent,
        ) {
        }

        fn gesture_swipe_update(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _event: &GestureSwipeUpdateEvent,
        ) {
        }

        fn gesture_swipe_end(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _event: &GestureSwipeEndEvent,
        ) {
        }

        fn gesture_pinch_begin(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _event: &GesturePinchBeginEvent,
        ) {
        }

        fn gesture_pinch_update(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _event: &GesturePinchUpdateEvent,
        ) {
        }

        fn gesture_pinch_end(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _event: &GesturePinchEndEvent,
        ) {
        }

        fn gesture_hold_begin(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _event: &GestureHoldBeginEvent,
        ) {
        }

        fn gesture_hold_end(
            &mut self,
            _data: &mut LeafState,
            _handle: &mut PointerInnerHandle<'_, LeafState>,
            _event: &GestureHoldEndEvent,
        ) {
        }

        fn start_data(&self) -> &GrabStartData<LeafState> {
            &self.start_data
        }

        fn unset(&mut self, _data: &mut LeafState) {
            self.log.lock().unwrap().unset_called = true;
        }
    }

    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.spawn_mapped_window(&mut comp, None);

    // Hover the mapped window so the client holds pointer focus.
    handle_pointer_motion_at(comp.state_mut(), Point::from((500.0, 400.0)), ts(10));
    client.roundtrip(&mut comp);
    client.data.pointer_buttons.clear();

    // Press BTN_LEFT (delivered to client), and also mark BTN_RIGHT as suppressed.
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(20));
    comp.state_mut().pointer.pressed_buttons.insert(BTN_RIGHT);
    comp.state_mut()
        .pointer
        .suppressed_buttons
        .insert(BTN_RIGHT);
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.pointer_buttons,
        vec![(BTN_LEFT, wl_pointer::ButtonState::Pressed)]
    );
    client.data.pointer_buttons.clear();

    // Install a recording seat pointer grab (simulating an active DnD grab) and set DnD state.
    let log = Arc::new(Mutex::new(GrabLog::default()));
    let grab = RecordingDndGrab {
        start_data: GrabStartData {
            focus: None,
            button: BTN_LEFT,
            location: Point::from((500.0, 400.0)),
        },
        log: Arc::clone(&log),
    };
    let pointer = comp.state().seat.get_pointer().expect("seat pointer");
    let serial: Serial = SERIAL_COUNTER.next_serial();
    pointer.set_grab(comp.state_mut(), grab, serial, Focus::Keep);
    comp.state_mut().dnd_grab_active = true;
    let icon_surf = comp
        .state()
        .mapped_windows
        .values()
        .next()
        .and_then(|w| w.wl_surface())
        .expect("mapped window surface");
    comp.state_mut().dnd_icon = Some(DndIcon {
        surface: icon_surf,
        offset: Point::from((0, 0)),
    });

    // Tear down all input grabs.
    comp.state_mut().cancel_all_input_grabs();
    client.roundtrip(&mut comp);

    let guard = log.lock().unwrap();
    assert!(
        guard.unset_called,
        "cancel_all_input_grabs must unset active seat pointer grab"
    );
    assert!(
        !guard.button_called,
        "seat pointer grab must be unset BEFORE synthetic button releases (prevents unintended DnD drop)"
    );
    drop(guard);

    assert_eq!(
        client.data.pointer_buttons,
        vec![(BTN_LEFT, wl_pointer::ButtonState::Released)],
        "held non-suppressed button must receive synthetic Released; suppressed button must not"
    );
    assert!(comp.state().pointer.pressed_buttons.is_empty());
    assert!(comp.state().pointer.suppressed_buttons.is_empty());
    assert!(!comp.state().dnd_grab_active);
    assert!(comp.state().dnd_icon.is_none());
    assert!(
        comp.state()
            .toplevel_drag_state
            .active_dragged_toplevel_window(comp.state())
            .is_none()
    );
}

#[test]
fn touch_empty_config_fast_path_maps_without_device_rules() {
    let mut cfg = Config::default();
    cfg.input.devices.clear();
    cfg.input.touch.output = Some("eDP-1".to_string());

    let mut comp = HeadlessCompositor::new(cfg);
    let m_dp1 = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));
    let m_edp1 = comp.add_output("eDP-1", (800, 600), 1.0, (1000, 0));

    assert!(comp.state().touch_output_map.is_empty());
    assert!(comp.state().config.input.devices.is_empty());
    assert_eq!(
        resolve_touch_monitor(comp.state(), None, None, Some(m_dp1)),
        Some(m_edp1),
        "empty device config fast path must still honor global input.touch.output"
    );

    // Without global `input.touch.output`, falls back to backend output / focused monitor.
    comp.state_mut().config.input.touch.output = None;
    assert_eq!(
        resolve_touch_monitor(comp.state(), None, None, Some(m_dp1)),
        Some(m_dp1)
    );
    let pt = map_touch_normalized(comp.state(), 0.5, 0.25, None, None, Some(m_dp1))
        .expect("mapped onto DP-1");
    assert!((pt.x - 500.0).abs() < 1e-3);
    assert!((pt.y - 200.0).abs() < 1e-3);
}

#[test]
fn non_latin_layout_keybinding_fallback_matches_mod4_h() {
    let mut cfg = Config::default();
    cfg.input.keyboard.xkb_layout = Some("us,ru".to_string());
    cfg.modes.insert(
        "default".to_string(),
        ModeConfig {
            name: "default".to_string(),
            one_shot: false,
            binds: vec![Keybind {
                chord: KeyChord::parse("Mod4+h").unwrap(),
                action: ShellAction::Core(CoreAction::Focus {
                    direction: FocusDirection::West,
                }),
                allow_when_locked: false,
                allow_when_inhibited: false,
                repeat: false,
            }],
        },
    );
    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _s1 = client.spawn_mapped_window(&mut comp, None);
    let w1 = comp.state().core.derived_focused_window().unwrap();
    let _s2 = client.spawn_mapped_window(&mut comp, None);
    let w2 = comp.state().core.derived_focused_window().unwrap();
    assert_ne!(w1, w2);

    // Switch active XKB layout to index 1 ("ru", Cyrillic).
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::SwitchXkbLayout {
            target: XkbLayoutTarget::Index(1),
        },
    )
    .expect("switching to Russian layout should succeed");

    // Hold Mod4 (Super) and press physical `h` key (Cyrillic `р` in Russian layout):
    // `raw_latin_sym_or_raw_current_sym()` must still match `h` -> focus left -> w1.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(10),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Pressed,
        ts(20),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_H),
        KeyState::Released,
        ts(30),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(40),
    );

    assert_eq!(
        comp.state().core.derived_focused_window(),
        Some(w1),
        "Mod4+h must focus left even when Russian (non-Latin) XKB layout is active"
    );
}

#[test]
fn modal_hires_v120_scroll_accumulates_and_resets_on_mode_exit_and_modifier_release() {
    let mut cfg = Config::default();
    cfg.modes.insert(
        "layout".to_string(),
        ModeConfig {
            name: "layout".to_string(),
            one_shot: false,
            binds: Vec::new(),
        },
    );
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _s1 = client.spawn_mapped_window(&mut comp, None);
    let _s2 = client.spawn_mapped_window(&mut comp, None);
    let ws_id = comp.state().core.monitors[mid].active_workspace;
    let root = comp.state().core.workspaces[ws_id].root.unwrap();
    let w2_target = comp.state().core.workspaces[ws_id].focused_target.unwrap();
    assert_ne!(w2_target, FocusTarget::TiledNode(root));
    let w2_leaf = match w2_target {
        FocusTarget::TiledNode(node) => node,
        other => panic!("expected TiledNode focus target, got {other:?}"),
    };

    // Latch Normal (`layout`) mode so modal scroll is active.
    dispatch_shell_action(comp.state_mut(), ShellAction::LatchNormal).unwrap();

    // 1. Hi-res wheel steps of -15 v120: first 7 steps accumulate (-105) without firing.
    for i in 0..7 {
        handle_pointer_axis_raw(
            comp.state_mut(),
            AxisSource::Wheel,
            None,
            None,
            None,
            Some(-15.0),
            AxisRelativeDirection::Identical,
            AxisRelativeDirection::Identical,
            1.0,
            ts(10 + i * 5),
        );
        assert_eq!(
            comp.state().core.workspaces[ws_id].focused_target,
            Some(FocusTarget::TiledNode(w2_leaf)),
            "sub-detent hi-res wheel step {} must not trigger FocusParent early",
            i + 1
        );
    }

    // 8th step reaches -120 -> fires FocusParent once -> selects root.
    handle_pointer_axis_raw(
        comp.state_mut(),
        AxisSource::Wheel,
        None,
        None,
        None,
        Some(-15.0),
        AxisRelativeDirection::Identical,
        AxisRelativeDirection::Identical,
        1.0,
        ts(60),
    );
    assert_eq!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(root)),
        "8th -15 v120 step (= -120) must trigger FocusParent once"
    );

    // 2. Partial downward remainder (+90) is cleared on mode exit.
    handle_pointer_axis_raw(
        comp.state_mut(),
        AxisSource::Wheel,
        None,
        None,
        None,
        Some(90.0),
        AxisRelativeDirection::Identical,
        AxisRelativeDirection::Identical,
        1.0,
        ts(70),
    );
    assert_eq!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(root))
    );
    comp.state_mut().reset_interaction_mode();
    assert_eq!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(w2_leaf))
    );

    // 3. Partial remainder while holding `floating_modifier` (Mod4) is cleared on Mod4 release.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(80),
    );
    handle_pointer_axis_raw(
        comp.state_mut(),
        AxisSource::Wheel,
        None,
        None,
        None,
        Some(-90.0),
        AxisRelativeDirection::Identical,
        AxisRelativeDirection::Identical,
        1.0,
        ts(85),
    );
    assert_eq!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(w2_leaf))
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(90),
    );

    // Re-holding Mod4 and sending -45 must NOT combine with stale -90 (total would be -135).
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(100),
    );
    handle_pointer_axis_raw(
        comp.state_mut(),
        AxisSource::Wheel,
        None,
        None,
        None,
        Some(-45.0),
        AxisRelativeDirection::Identical,
        AxisRelativeDirection::Identical,
        1.0,
        ts(105),
    );
    assert_eq!(
        comp.state().core.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(w2_leaf)),
        "stale v120 remainder must have been reset when floating_modifier was released"
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(110),
    );
}

#[test]
fn touch_and_tablet_coordinate_mapping_respects_all_transforms_and_tablet_aspect_ratio() {
    use smithay::output::{PhysicalProperties, Subpixel};
    use smithay::utils::{Size, Transform};

    let phys_size = (1000, 500);
    let (nx, ny) = (0.25, 0.2);

    let all_transforms = [
        Transform::Normal,
        Transform::_90,
        Transform::_180,
        Transform::_270,
        Transform::Flipped,
        Transform::Flipped90,
        Transform::Flipped180,
        Transform::Flipped270,
    ];

    for transform in all_transforms {
        let mut comp = HeadlessCompositor::new(Config::default());
        let mid = comp.state_mut().add_output(
            "DP-1".to_string(),
            phys_size,
            60_000,
            1.0,
            (100, 50),
            transform,
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "leaf".into(),
                model: "test".into(),
                serial_number: "0".into(),
            },
        );

        let g = comp.state().core.monitors[mid].geometry;
        let raw_size = transform
            .invert()
            .transform_size(Size::<f64, Logical>::from((
                f64::from(g.width),
                f64::from(g.height),
            )));
        let raw_pt = Point::<f64, Logical>::from((nx * raw_size.w, ny * raw_size.h));
        let expected_local = transform.transform_point_in(raw_pt, &raw_size);
        let expected = Point::<f64, Logical>::from((
            f64::from(g.x) + expected_local.x,
            f64::from(g.y) + expected_local.y,
        ));

        let touch_pt = map_touch_normalized(comp.state(), nx, ny, None, None, Some(mid))
            .expect("touch mapped");
        assert!(
            (touch_pt.x - expected.x).abs() < 1e-6 && (touch_pt.y - expected.y).abs() < 1e-6,
            "touch transform {transform:?}: expected {expected:?}, got {touch_pt:?}"
        );

        let tablet_pt =
            map_tablet_normalized(comp.state(), nx, ny, None, Some(mid)).expect("tablet mapped");
        assert!(
            (tablet_pt.x - expected.x).abs() < 1e-6 && (tablet_pt.y - expected.y).abs() < 1e-6,
            "tablet transform {transform:?}: expected {expected:?}, got {tablet_pt:?}"
        );
    }

    // Tablet physical aspect-ratio preservation on Normal 1920x1080 and rotated _90 1080x1920:
    // 1. Wide tablet (200x100 mm, aspect 2.0) on 1920x1080 (aspect 16/9):
    //    a 100x100 mm physical square (norm 0.5 x 1.0) must map to a 1080x1080 logical square.
    for transform in [Transform::Normal, Transform::_90] {
        let mut comp = HeadlessCompositor::new(Config::default());
        let mid = comp.state_mut().add_output(
            "DP-1".to_string(),
            (1920, 1080),
            60_000,
            1.0,
            (0, 0),
            transform,
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "leaf".into(),
                model: "test".into(),
                serial_number: "0".into(),
            },
        );
        comp.state_mut()
            .tablet_sizes
            .insert("event7".to_string(), (200.0, 100.0));

        let p0 = map_tablet_normalized(comp.state(), 0.0, 0.0, Some("event7"), Some(mid)).unwrap();
        let p1 = map_tablet_normalized(comp.state(), 0.5, 1.0, Some("event7"), Some(mid)).unwrap();
        let dx = (p1.x - p0.x).abs();
        let dy = (p1.y - p0.y).abs();
        assert!(
            (dx - 1080.0).abs() < 1e-3 && (dy - 1080.0).abs() < 1e-3,
            "wide tablet 100x100mm square on {transform:?} must map to 1080x1080, got {dx}x{dy}"
        );

        // 2. Square tablet (100x100 mm, aspect 1.0) on 1920x1080:
        //    a 50x50 mm square (norm 0.5 x 0.5) must map to a 960x960 logical square.
        comp.state_mut()
            .tablet_sizes
            .insert("event8".to_string(), (100.0, 100.0));
        let q0 = map_tablet_normalized(comp.state(), 0.0, 0.0, Some("event8"), Some(mid)).unwrap();
        let q1 = map_tablet_normalized(comp.state(), 0.5, 0.5, Some("event8"), Some(mid)).unwrap();
        let qdx = (q1.x - q0.x).abs();
        let qdy = (q1.y - q0.y).abs();
        assert!(
            (qdx - 960.0).abs() < 1e-3 && (qdy - 960.0).abs() < 1e-3,
            "square tablet 50x50mm square on {transform:?} must map to 960x960, got {qdx}x{qdy}"
        );
    }
}

#[test]
fn capslock_updates_current_led_state_and_pending_led_sync() {
    const KEY_CAPSLOCK: u32 = 58 + 8;

    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));
    assert!(!comp.state().pending_led_sync);
    assert_ne!(comp.state().current_led_state.caps, Some(true));

    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_CAPSLOCK),
        KeyState::Pressed,
        ts(10),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_CAPSLOCK),
        KeyState::Released,
        ts(20),
    );

    assert!(
        comp.state().pending_led_sync,
        "SeatHandler::led_state_changed must set pending_led_sync"
    );
    assert_eq!(
        comp.state().current_led_state.caps,
        Some(true),
        "pressing CapsLock must set current_led_state.caps = Some(true)"
    );
}

#[test]
fn dnd_drop_focuses_validated_target_window_or_output_and_noops_when_locked() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));
    let dp2 = comp.add_output("DP-2", (1280, 720), 1.0, (1280, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win_a = client.spawn_mapped_window(&mut comp, None);
    let wid_a = comp
        .state()
        .core
        .derived_focused_window()
        .expect("win_a mapped");
    let _win_b = client.spawn_mapped_window(&mut comp, None);
    let wid_b = comp
        .state()
        .core
        .derived_focused_window()
        .expect("win_b mapped");
    assert_ne!(wid_a, wid_b);

    let surf_a = comp
        .state()
        .mapped_windows
        .get(&wid_a)
        .and_then(|w| w.wl_surface())
        .expect("win_a wl_surface");
    let seat = comp.state().seat.clone();

    // 1. Validated drop on unfocused window `win_a` focuses `win_a`.
    let focus_a = PointerFocusTarget::Wayland(surf_a.clone());
    DndGrabHandler::dropped(
        comp.state_mut(),
        Some(DndTarget::Pointer(&focus_a)),
        true,
        seat.clone(),
        Point::from((200.0, 200.0)),
    );
    assert_eq!(
        comp.state().core.derived_focused_window(),
        Some(wid_a),
        "validated DnD drop on a window surface must focus that window"
    );

    // 2. Unvalidated drop (e.g. browser tab tear-off) onto DP-2 focuses DP-2.
    DndGrabHandler::dropped(
        comp.state_mut(),
        Some(DndTarget::Pointer(&focus_a)),
        false,
        seat.clone(),
        Point::from((1600.0, 300.0)),
    );
    assert_eq!(
        comp.state().core.focused_monitor,
        Some(dp2),
        "unvalidated DnD drop onto another monitor must focus that monitor"
    );

    // 3. Validated drop with no target surface focuses the monitor under drop location.
    DndGrabHandler::dropped(
        comp.state_mut(),
        None,
        true,
        seat.clone(),
        Point::from((300.0, 300.0)),
    );
    assert_eq!(
        comp.state().core.focused_monitor,
        Some(dp1),
        "DnD drop without target surface must focus the monitor at drop location"
    );

    // 4. While session-locked, DnD drop must NOT mutate focus or monitor.
    let lock_mgr = client
        .data
        .session_lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .clone();
    let lock = lock_mgr.lock(&client.qh, ());
    client.roundtrip(&mut comp);
    assert!(client.data.session_locked);

    let surf_b = comp
        .state()
        .mapped_windows
        .get(&wid_b)
        .and_then(|w| w.wl_surface())
        .expect("win_b wl_surface");
    let focus_b = PointerFocusTarget::Wayland(surf_b);
    DndGrabHandler::dropped(
        comp.state_mut(),
        Some(DndTarget::Pointer(&focus_b)),
        true,
        seat.clone(),
        Point::from((1600.0, 300.0)),
    );
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));
    assert_eq!(comp.state().core.derived_focused_window(), Some(wid_a));

    lock.unlock_and_destroy();
    client.roundtrip(&mut comp);
}

#[test]
fn swipe_uses_unaccelerated_delta_for_binding_threshold_and_accelerated_for_client() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 0;
    cfg.gestures.swipe_threshold = 100.0;
    cfg.gestures.swipes = vec![SwipeBinding {
        fingers: 3,
        direction: SwipeDirection::Left,
        action: ShellAction::Core(CoreAction::FocusWorkspaceNext),
    }];

    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);

    let gestures = client
        .data
        .pointer_gestures
        .as_ref()
        .expect("zwp_pointer_gestures_v1")
        .clone();
    let pointer = client.data.pointer.as_ref().expect("wl_pointer").clone();
    let _swipe = gestures.get_swipe_gesture(&pointer, &client.qh, ());
    client.roundtrip(&mut comp);

    handle_pointer_motion_at(comp.state_mut(), Point::from((400.0, 300.0)), ts(10));
    client.roundtrip(&mut comp);

    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();

    let active_ws = |c: &HeadlessCompositor| -> String {
        let ws = c.state().core.monitors[mid].active_workspace;
        c.state().core.workspaces[ws].name.clone()
    };
    assert_eq!(active_ws(&comp), "1");

    // 1. Compositor-bound 3-finger swipe: accelerated delta exceeds threshold (-150),
    //    but unaccelerated delta (-40) is below 100 -> must NOT trigger yet.
    handle_gesture_swipe_begin_raw(comp.state_mut(), 3, ts(20));
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((-150.0, 0.0)),
        Point::from((-40.0, 0.0)),
        ts(30),
    );
    assert_eq!(
        active_ws(&comp),
        "1",
        "binding threshold must use unaccelerated delta, not accelerated delta"
    );

    // Next update pushes unaccelerated sum to -110 (>= 100) even though accelerated is tiny.
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((-5.0, 0.0)),
        Point::from((-70.0, 0.0)),
        ts(40),
    );
    assert_eq!(
        active_ws(&comp),
        "2",
        "crossing threshold in unaccelerated deltas must trigger swipe binding"
    );
    handle_gesture_swipe_end_raw(comp.state_mut(), false, ts(50));

    // 2. Unbound 4-finger swipe: Wayland client must receive the accelerated delta.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    handle_pointer_motion_at(comp.state_mut(), Point::from((410.0, 310.0)), ts(60));
    client.roundtrip(&mut comp);

    handle_gesture_swipe_begin_raw(comp.state_mut(), 4, ts(70));
    handle_gesture_swipe_update_raw(
        comp.state_mut(),
        Point::from((-32.5, 14.0)),
        Point::from((-10.0, 4.0)),
        ts(80),
    );
    handle_gesture_swipe_end_raw(comp.state_mut(), false, ts(90));
    client.roundtrip(&mut comp);

    assert_eq!(client.data.swipe_begins, vec![4]);
    assert_eq!(client.data.swipe_updates.len(), 1);
    assert!(
        (client.data.swipe_updates[0].0 - (-32.5)).abs() < 1e-2
            && (client.data.swipe_updates[0].1 - 14.0).abs() < 1e-2,
        "client must receive accelerated swipe delta, got {:?}",
        client.data.swipe_updates[0]
    );
}

#[test]
fn suspend_keyboard_focus_for_modeset_sends_leave_only_when_keys_are_held() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("eDP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (_surf, _xs, _tl, _pool, _buf) = client.spawn_mapped_window(&mut comp, None);
    client.roundtrip(&mut comp);

    assert!(client.data.keyboard_enters >= 1);
    let leaves_before = client.data.keyboard_leaves;
    let enters_before = client.data.keyboard_enters;

    // 1. With no keys held, suspending keyboard focus for a modeset is a no-op.
    assert!(!comp.state_mut().suspend_keyboard_focus_for_modeset());
    client.roundtrip(&mut comp);
    assert_eq!(client.data.keyboard_leaves, leaves_before);

    // 2. Press Return (simulating a terminal running `leafctl output toggle` on key-down).
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_ENTER),
        KeyState::Pressed,
        ts(10),
    );
    client.roundtrip(&mut comp);
    assert!(
        client
            .data
            .received_keys
            .contains(&(KEY_ENTER - 8, wl_keyboard::KeyState::Pressed))
    );

    // 3. Suspending before a blocking DRM modeset clears focus and delivers `wl_keyboard::leave`
    //    so client-side key repeat is cancelled before the ioctl stalls the event loop.
    assert!(comp.state_mut().suspend_keyboard_focus_for_modeset());
    client.roundtrip(&mut comp);
    assert_eq!(client.data.keyboard_leaves, leaves_before + 1);
    assert!(
        comp.state()
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .is_none()
    );

    // 4. Restoring focus after the modeset delivers `wl_keyboard::enter`.
    comp.state_mut().reevaluate_focus();
    client.roundtrip(&mut comp);
    assert_eq!(client.data.keyboard_enters, enters_before + 1);
    assert!(
        comp.state()
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .is_some()
    );

    // Release Return cleanly.
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_ENTER),
        KeyState::Released,
        ts(20),
    );
    client.roundtrip(&mut comp);
}

#[test]
fn receptacle_warp_cursor_ffm_and_bare_click() {
    let mut cfg = Config::default();
    cfg.general.focus_follows_mouse = true;
    cfg.general.warp_cursor = WarpCursorMode::Window;

    let mut comp = HeadlessCompositor::new(cfg);
    let mon = comp.add_output("DP-1", (1000, 600), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _w1_handle = client.spawn_mapped_window(&mut comp, None);
    let win1 = comp.state().core.derived_focused_window().expect("win1");

    // 1. Open a receptacle west of win1 -> cursor must warp to the receptacle's center,
    //    not the monitor/parent split center, and debounce state tracks the receptacle.
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Core(CoreAction::OpenReceptacle {
            direction: Direction::West,
        }),
    )
    .expect("open receptacle west");
    let rec1 = comp
        .state()
        .core
        .focused_receptacle()
        .expect("new receptacle should be focused");
    let layout = compute_layout(&comp.state().core, mon).unwrap();
    let rec1_rect = layout
        .leaves
        .iter()
        .find(|l| l.node_id == rec1)
        .unwrap()
        .content_rect;
    let win1_rect = layout
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(win1))
        .unwrap()
        .content_rect;
    let expected_rec1_center = Point::from((
        f64::from(rec1_rect.x) + f64::from(rec1_rect.width) / 2.0,
        f64::from(rec1_rect.y) + f64::from(rec1_rect.height) / 2.0,
    ));
    assert_eq!(comp.state().pointer.location, expected_rec1_center);
    assert_eq!(
        comp.state().pointer.last_hovered_target,
        Some(PointerLeafTarget::Receptacle(rec1))
    );

    // Nudging the mouse slightly inside the receptacle must keep focus on the receptacle.
    handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((expected_rec1_center.x + 5.0, expected_rec1_center.y)),
        ts(10),
    );
    assert_eq!(comp.state().core.focused_receptacle(), Some(rec1));
    assert_eq!(comp.state().core.derived_focused_window(), None);

    // 2. Focus-follows-mouse: moving into win1 focuses win1, and moving back into rec1
    //    focuses rec1 again.
    let win1_pos = Point::from((
        f64::from(win1_rect.x) + f64::from(win1_rect.width) / 2.0,
        f64::from(win1_rect.y) + f64::from(win1_rect.height) / 2.0,
    ));
    handle_pointer_motion_at(comp.state_mut(), win1_pos, ts(20));
    assert_eq!(comp.state().core.derived_focused_window(), Some(win1));
    assert_eq!(comp.state().core.focused_receptacle(), None);

    handle_pointer_motion_at(comp.state_mut(), expected_rec1_center, ts(30));
    assert_eq!(comp.state().core.focused_receptacle(), Some(rec1));
    assert_eq!(comp.state().core.derived_focused_window(), None);

    // 3. Opening a second receptacle south of rec1 (receptacle -> receptacle transition)
    //    must warp the cursor to rec2's center.
    dispatch_shell_action(
        comp.state_mut(),
        ShellAction::Core(CoreAction::OpenReceptacle {
            direction: Direction::South,
        }),
    )
    .expect("open second receptacle south");
    let rec2 = comp
        .state()
        .core
        .focused_receptacle()
        .expect("rec2 should be focused");
    assert_ne!(rec1, rec2);
    let layout2 = compute_layout(&comp.state().core, mon).unwrap();
    let rec1_rect2 = layout2
        .leaves
        .iter()
        .find(|l| l.node_id == rec1)
        .unwrap()
        .content_rect;
    let rec2_rect = layout2
        .leaves
        .iter()
        .find(|l| l.node_id == rec2)
        .unwrap()
        .content_rect;
    let expected_rec2_center = Point::from((
        f64::from(rec2_rect.x) + f64::from(rec2_rect.width) / 2.0,
        f64::from(rec2_rect.y) + f64::from(rec2_rect.height) / 2.0,
    ));
    assert_eq!(comp.state().pointer.location, expected_rec2_center);
    assert_eq!(
        comp.state().pointer.last_hovered_target,
        Some(PointerLeafTarget::Receptacle(rec2))
    );

    // 4. Bare left-click in Passthrough (with FFM disabled) focuses a receptacle directly.
    comp.state_mut().config.general.focus_follows_mouse = false;
    let rec1_center2 = Point::from((
        f64::from(rec1_rect2.x) + f64::from(rec1_rect2.width) / 2.0,
        f64::from(rec1_rect2.y) + f64::from(rec1_rect2.height) / 2.0,
    ));
    handle_pointer_motion_at(comp.state_mut(), rec1_center2, ts(40));
    assert_eq!(comp.state().core.focused_receptacle(), Some(rec2));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Pressed, ts(45));
    handle_pointer_button_raw(comp.state_mut(), BTN_LEFT, ButtonState::Released, ts(50));
    assert_eq!(comp.state().core.focused_receptacle(), Some(rec1));
}
