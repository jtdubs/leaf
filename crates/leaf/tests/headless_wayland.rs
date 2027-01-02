//! Headless `wayland-client` protocol integration tests for `leaf`.

mod common;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::thread;
use std::time::Duration;

use common::{create_shm_buffer, ipc_roundtrip, poll_until, roundtrip_client, unique_temp_path};
use leaf::backend::headless::DEFAULT_HEADLESS_GAMMA_SIZE;
use leaf::handlers::gamma_control::GammaLut;
use leaf::input::{keybinds, pointer};
use leaf::render::{self, cursor};
use leaf::{HeadlessCompositor, SessionLockState};
use leaf_config::{Config, KeyChord, Keybind, Modifier};
use leaf_core::{
    CoreAction, LayoutSelection, MonitorTarget, WindowLifecycle, WindowType, compute_layout,
};
use leaf_ipc::{EventKind, Query, Request, ShellAction};
use smithay::backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState};
use smithay::backend::renderer::element::RenderElementStates;
use smithay::input::keyboard::Keycode;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::output::{Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback as server_presentation_feedback;
use smithay::utils::{Point, Transform};
use smithay::wayland::input_method::InputMethodSeat;
use smithay::wayland::presentation::Refresh;
use smithay::wayland::text_input::TextInputSeat;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_device_v1::{
    self, ExtDataControlDeviceV1,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1;
use wayland_protocols::ext::data_control::v1::client::ext_data_control_offer_v1::{
    self, ExtDataControlOfferV1,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_source_v1::{
    self, ExtDataControlSourceV1,
};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{
    self, ExtIdleNotificationV1,
};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::ExtIdleNotifierV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
    self, ExtSessionLockSurfaceV1,
};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use wayland_protocols::ext::workspace::v1::client::ext_workspace_group_handle_v1::{
    self, ExtWorkspaceGroupHandleV1,
};
use wayland_protocols::ext::workspace::v1::client::ext_workspace_handle_v1::{
    self, ExtWorkspaceHandleV1, State as ExtWorkspaceState,
};
use wayland_protocols::ext::workspace::v1::client::ext_workspace_manager_v1::{
    self, ExtWorkspaceManagerV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    self, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{
    self, WpFractionalScaleV1,
};
use wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1;
use wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_confined_pointer_v1::{
    self, ZwpConfinedPointerV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_locked_pointer_v1::{
    self, ZwpLockedPointerV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::{
    Lifetime as ConstraintLifetime, ZwpPointerConstraintsV1,
};
use wayland_protocols::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
use wayland_protocols::wp::presentation_time::client::wp_presentation::{self, WpPresentation};
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::{
    self, WpPresentationFeedback,
};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1;
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_v1::{
    self, ZwpPrimarySelectionDeviceV1,
};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::{
    self, ZwpPrimarySelectionOfferV1,
};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_source_v1::{
    self, ZwpPrimarySelectionSourceV1,
};
use wayland_protocols::wp::security_context::v1::client::wp_security_context_manager_v1::WpSecurityContextManagerV1;
use wayland_protocols::wp::security_context::v1::client::wp_security_context_v1::WpSecurityContextV1;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{self, ZwpTextInputV3};
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{
    self, ZxdgToplevelDecorationV1,
};
use wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1;
use wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1;
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exported_v2::{self, ZxdgExportedV2};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2;
use wayland_protocols::xdg::foreign::zv2::client::zxdg_imported_v2::{self, ZxdgImportedV2};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2;
use wayland_protocols::xdg::shell::client::xdg_popup::{self, XdgPopup};
use wayland_protocols::xdg::shell::client::xdg_positioner::{
    Anchor, ConstraintAdjustment, Gravity, XdgPositioner,
};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols::xdg::toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_keyboard_grab_v2::{
    self, ZwpInputMethodKeyboardGrabV2,
};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_manager_v2::ZwpInputMethodManagerV2;
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::{
    self, ZwpInputMethodV2,
};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_popup_surface_v2::{
    self, ZwpInputPopupSurfaceV2,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_device_v1::{
    self, ZwlrDataControlDeviceV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::{
    self, ZwlrDataControlOfferV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_source_v1::{
    self, ZwlrDataControlSourceV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer as ClientLayer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor as LayerAnchor, KeyboardInteractivity as ClientKeyboardInteractivity,
    ZwlrLayerSurfaceV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1;
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_v1::{
    self, ZwlrOutputConfigurationV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_head_v1::{
    self, AdaptiveSyncState as ClientAdaptiveSyncState, ZwlrOutputHeadV1,
};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::{
    self, ZwlrScreencopyFrameV1,
};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_manager_v1::{
    self, ZwlrOutputManagerV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_mode_v1::{
    self, ZwlrOutputModeV1,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::{
    self, ExtForeignToplevelHandleV1,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::{
    self, ExtForeignToplevelListV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::{
    self, State as WlrForeignState, ZwlrForeignToplevelHandleV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::{
    self, ZwlrForeignToplevelManagerV1,
};
use wayland_protocols_wlr::gamma_control::v1::client::zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1;
use wayland_protocols_wlr::gamma_control::v1::client::zwlr_gamma_control_v1::{
    self, ZwlrGammaControlV1,
};
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1;
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_v1::{
    self, Mode as ClientPowerMode, ZwlrOutputPowerV1,
};

#[derive(Debug, Clone, Default)]
struct ToplevelConfigure {
    width: i32,
    height: i32,
    states: Vec<xdg_toplevel::State>,
    bounds: Option<(i32, i32)>,
    decoration_mode: Option<zxdg_toplevel_decoration_v1::Mode>,
    serial: Option<u32>,
}

#[derive(Debug, Clone, Default)]
struct PopupConfigure {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    serial: Option<u32>,
}

#[derive(Debug, Clone, Default)]
struct XdgOutputInfo {
    name: Option<String>,
    logical_position: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
}

#[derive(Debug, Clone)]
struct ExtForeignToplevelRecord {
    handle: ExtForeignToplevelHandleV1,
    identifier: String,
    title: String,
    app_id: String,
    done_count: usize,
    closed: bool,
}

#[derive(Debug, Clone)]
struct WlrForeignToplevelRecord {
    handle: ZwlrForeignToplevelHandleV1,
    title: String,
    app_id: String,
    states: Vec<WlrForeignState>,
    outputs: HashSet<u32>,
    output_enter_count: usize,
    output_leave_count: usize,
    done_count: usize,
    closed: bool,
}

#[derive(Default)]
struct ClientData {
    globals: HashSet<String>,
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    wm_base: Option<XdgWmBase>,
    layer_shell: Option<ZwlrLayerShellV1>,
    session_lock_manager: Option<ExtSessionLockManagerV1>,
    decoration_manager: Option<ZxdgDecorationManagerV1>,
    fractional_scale_manager: Option<WpFractionalScaleManagerV1>,
    viewporter: Option<WpViewporter>,
    cursor_shape_manager: Option<WpCursorShapeManagerV1>,
    data_device_manager: Option<WlDataDeviceManager>,
    xdg_output_manager: Option<ZxdgOutputManagerV1>,
    data_control_manager: Option<ZwlrDataControlManagerV1>,
    ext_data_control_manager: Option<ExtDataControlManagerV1>,
    primary_selection_manager: Option<ZwpPrimarySelectionDeviceManagerV1>,
    security_context_manager: Option<WpSecurityContextManagerV1>,
    xdg_wm_dialog: Option<XdgWmDialogV1>,
    xdg_toplevel_tag_manager: Option<XdgToplevelTagManagerV1>,
    xdg_exporter: Option<ZxdgExporterV2>,
    xdg_importer: Option<ZxdgImporterV2>,
    xdg_activation: Option<XdgActivationV1>,
    idle_notifier: Option<ExtIdleNotifierV1>,
    idle_inhibit_manager: Option<ZwpIdleInhibitManagerV1>,
    ext_workspace_manager: Option<ExtWorkspaceManagerV1>,
    ext_foreign_toplevel_list: Option<ExtForeignToplevelListV1>,
    wlr_foreign_toplevel_manager: Option<ZwlrForeignToplevelManagerV1>,
    screencopy_manager: Option<ZwlrScreencopyManagerV1>,
    pointer_constraints: Option<ZwpPointerConstraintsV1>,
    pointer_warp: Option<WpPointerWarpV1>,
    presentation: Option<WpPresentation>,
    text_input_manager: Option<ZwpTextInputManagerV3>,
    input_method_manager: Option<ZwpInputMethodManagerV2>,
    outputs: Vec<WlOutput>,

    // Recorded protocol events
    compositor_version: u32,
    presentation_clock_id: Option<u32>,
    presentation_sync_outputs: usize,
    presentation_presented: Vec<(u32, u64, wp_presentation_feedback::Kind)>,
    presentation_discarded: usize,
    frame_done_count: usize,
    wm_capabilities: Vec<xdg_toplevel::WmCapabilities>,
    xdg_wm_base_max_version: Option<u32>,
    last_toplevel_configure: ToplevelConfigure,
    toplevel_configures: Vec<ToplevelConfigure>,
    toplevel_close_count: usize,
    ext_foreign_toplevels: HashMap<u32, ExtForeignToplevelRecord>,
    ext_foreign_toplevel_finished: bool,
    wlr_foreign_toplevels: HashMap<u32, WlrForeignToplevelRecord>,
    wlr_foreign_toplevel_finished: bool,
    last_popup_configure: PopupConfigure,
    popup_configures: Vec<PopupConfigure>,
    popup_done_count: usize,
    popup_done_order: Vec<u32>,
    screencopy_buffer: Option<(wl_shm::Format, u32, u32, u32)>,
    screencopy_failed: bool,
    layer_configures: Vec<(u32, u32, u32)>,
    lock_locked: bool,
    lock_finished: bool,
    lock_surface_configures: Vec<(u32, u32, u32)>,
    preferred_scales: Vec<u32>,
    preferred_scales_by_fs: HashMap<u32, Vec<u32>>,
    keyboard_focus: Option<WlSurface>,
    last_keyboard_key_serial: Option<u32>,
    keyboard_keys: Vec<(u32, wl_keyboard::KeyState)>,
    text_input_entered: Option<WlSurface>,
    text_input_enter_count: usize,
    text_input_leave_count: usize,
    text_input_preedits: Vec<(Option<String>, i32, i32)>,
    text_input_commits: Vec<Option<String>>,
    text_input_done_serials: Vec<u32>,
    ime_activate_count: usize,
    ime_deactivate_count: usize,
    ime_surrounding_texts: Vec<(String, u32, u32)>,
    ime_done_count: u32,
    ime_popup_rects: Vec<(i32, i32, i32, i32)>,
    ime_grab_keymap_count: usize,
    ime_grab_repeat_info: Option<(i32, i32)>,
    ime_grab_keys: Vec<(u32, wl_keyboard::KeyState)>,
    pointer_focus: Option<WlSurface>,
    pointer_enter_serial: Option<u32>,
    last_pointer_button_serial: Option<u32>,
    pointer_motion_coords: Vec<(f64, f64)>,
    pointer_confined_count: usize,
    pointer_locked_count: usize,
    pointer_axis_values: Vec<(wl_pointer::Axis, f64)>,
    pointer_axis_stops: Vec<wl_pointer::Axis>,
    surface_outputs: HashMap<u32, HashSet<u32>>,
    surface_preferred_scales: HashMap<u32, Vec<i32>>,
    surface_preferred_transforms: HashMap<u32, Vec<wl_output::Transform>>,
    xdg_outputs: HashMap<u32, XdgOutputInfo>,
    data_control_offer: Option<ZwlrDataControlOfferV1>,
    data_control_offer_mimes: Vec<String>,
    data_control_payload: Vec<u8>,
    ext_data_control_offer: Option<ExtDataControlOfferV1>,
    ext_data_control_offer_mimes: Vec<String>,
    ext_data_control_payload: Vec<u8>,
    exported_handles: Vec<String>,
    imported_destroyed_count: usize,
    primary_offer: Option<ZwpPrimarySelectionOfferV1>,
    primary_offer_mimes: Vec<String>,
    primary_payload: Vec<u8>,
    activation_tokens: Vec<String>,
    idle_events: Vec<&'static str>,
    ext_workspace_groups: Vec<ExtWorkspaceGroupHandleV1>,
    ext_workspace_group_outputs: usize,
    ext_workspace_group_members: HashMap<u32, Vec<u32>>,
    ext_workspace_group_removed: HashSet<u32>,
    ext_workspaces: HashMap<u32, (ExtWorkspaceHandleV1, String, ExtWorkspaceState, bool)>,
    ext_workspace_ids: HashMap<u32, String>,
    ext_workspace_done_count: usize,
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
            state.globals.insert(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor_version = version;
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_subcompositor" => {
                    state.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "wl_output" => {
                    state
                        .outputs
                        .push(registry.bind(name, version.min(4), qh, ()));
                }
                "xdg_wm_base" => {
                    let cap = state.xdg_wm_base_max_version.unwrap_or(6);
                    state.wm_base = Some(registry.bind(name, version.min(cap), qh, ()));
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    state.session_lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zxdg_decoration_manager_v1" => {
                    state.decoration_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    state.fractional_scale_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_viewporter" => {
                    state.viewporter = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_cursor_shape_manager_v1" => {
                    state.cursor_shape_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_data_device_manager" => {
                    state.data_device_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zxdg_output_manager_v1" => {
                    state.xdg_output_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zwlr_data_control_manager_v1" => {
                    state.data_control_manager = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "ext_data_control_manager_v1" => {
                    state.ext_data_control_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_security_context_manager_v1" => {
                    state.security_context_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_dialog_v1" => {
                    state.xdg_wm_dialog = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_toplevel_tag_manager_v1" => {
                    state.xdg_toplevel_tag_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zxdg_exporter_v2" => {
                    state.xdg_exporter = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zxdg_importer_v2" => {
                    state.xdg_importer = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_primary_selection_device_manager_v1" => {
                    state.primary_selection_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_activation_v1" => {
                    state.xdg_activation = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "ext_idle_notifier_v1" => {
                    state.idle_notifier = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "zwp_idle_inhibit_manager_v1" => {
                    state.idle_inhibit_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "ext_workspace_manager_v1" => {
                    state.ext_workspace_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "ext_foreign_toplevel_list_v1" => {
                    state.ext_foreign_toplevel_list =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwlr_foreign_toplevel_manager_v1" => {
                    state.wlr_foreign_toplevel_manager =
                        Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zwlr_screencopy_manager_v1" => {
                    state.screencopy_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zwp_pointer_constraints_v1" => {
                    state.pointer_constraints = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_pointer_warp_v1" => {
                    state.pointer_warp = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_presentation" => {
                    state.presentation = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "zwp_text_input_manager_v3" => {
                    state.text_input_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_input_method_manager_v2" => {
                    state.input_method_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WpPresentation, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.presentation_clock_id = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_presentation_feedback::Event::SyncOutput { .. } => {
                state.presentation_sync_outputs += 1;
            }
            wp_presentation_feedback::Event::Presented {
                refresh,
                seq_hi,
                seq_lo,
                flags,
                ..
            } => {
                let seq = (u64::from(seq_hi) << 32) | u64::from(seq_lo);
                if let WEnum::Value(kind) = flags {
                    state.presentation_presented.push((refresh, seq, kind));
                }
            }
            wp_presentation_feedback::Event::Discarded => {
                state.presentation_discarded += 1;
            }
            _ => {}
        }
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
            wl_pointer::Event::Enter {
                serial, surface, ..
            } => {
                state.pointer_enter_serial = Some(serial);
                state.pointer_focus = Some(surface);
            }
            wl_pointer::Event::Leave { .. } => {
                state.pointer_focus = None;
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_motion_coords.push((surface_x, surface_y));
            }
            wl_pointer::Event::Button { serial, .. } => {
                state.last_pointer_button_serial = Some(serial);
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                state.pointer_axis_values.push((axis, value));
            }
            wl_pointer::Event::AxisStop {
                axis: WEnum::Value(axis),
                ..
            } => {
                state.pointer_axis_stops.push(axis);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } => {
                state.keyboard_focus = Some(surface);
            }
            wl_keyboard::Event::Leave { .. } => {
                state.keyboard_focus = None;
            }
            wl_keyboard::Event::Key {
                serial,
                key,
                state: key_state,
                ..
            } => {
                state.last_keyboard_key_serial = Some(serial);
                if let WEnum::Value(ks) = key_state {
                    state.keyboard_keys.push((key, ks));
                }
            }
            _ => {}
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

impl Dispatch<XdgSurface, bool> for ClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        is_popup: &bool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            if *is_popup {
                state.last_popup_configure.serial = Some(serial);
                state
                    .popup_configures
                    .push(state.last_popup_configure.clone());
            } else {
                state.last_toplevel_configure.serial = Some(serial);
                state
                    .toplevel_configures
                    .push(state.last_toplevel_configure.clone());
            }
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
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let parsed: Vec<xdg_toplevel::State> = states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .filter_map(|chunk| {
                        xdg_toplevel::State::try_from(u32::from_ne_bytes(chunk)).ok()
                    })
                    .collect();
                state.last_toplevel_configure.width = width;
                state.last_toplevel_configure.height = height;
                state.last_toplevel_configure.states = parsed;
            }
            xdg_toplevel::Event::ConfigureBounds { width, height } => {
                state.last_toplevel_configure.bounds = Some((width, height));
            }
            xdg_toplevel::Event::WmCapabilities { capabilities } => {
                state.wm_capabilities = capabilities
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .filter_map(|chunk| {
                        xdg_toplevel::WmCapabilities::try_from(u32::from_ne_bytes(chunk)).ok()
                    })
                    .collect();
            }
            xdg_toplevel::Event::Close => {
                state.toplevel_close_count += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure {
            mode: WEnum::Value(mode),
        } = event
        {
            state.last_toplevel_configure.decoration_mode = Some(mode);
        }
    }
}

impl Dispatch<XdgPopup, ()> for ClientData {
    fn event(
        state: &mut Self,
        popup: &XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => {
                state.last_popup_configure.x = x;
                state.last_popup_configure.y = y;
                state.last_popup_configure.width = width;
                state.last_popup_configure.height = height;
            }
            xdg_popup::Event::PopupDone => {
                state.popup_done_count += 1;
                state.popup_done_order.push(popup.id().protocol_id());
            }
            _ => {}
        }
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        fs: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.preferred_scales.push(scale);
            state
                .preferred_scales_by_fs
                .entry(fs.id().protocol_id())
                .or_default()
                .push(scale);
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            layer_surface.ack_configure(serial);
            state.layer_configures.push((width, height, serial));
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
        match event {
            ext_session_lock_v1::Event::Locked => state.lock_locked = true,
            ext_session_lock_v1::Event::Finished => state.lock_finished = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for ClientData {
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
            state.lock_surface_configures.push((width, height, serial));
        }
    }
}

impl Dispatch<ZxdgOutputV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        xdg_output: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let entry = state
            .xdg_outputs
            .entry(xdg_output.id().protocol_id())
            .or_default();
        match event {
            zxdg_output_v1::Event::Name { name } => entry.name = Some(name),
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                entry.logical_position = Some((x, y));
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                entry.logical_size = Some((width, height));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::Selection { id } => {
                state.data_control_offer = id;
            }
            zwlr_data_control_device_v1::Event::DataOffer { .. } => {
                state.data_control_offer_mimes.clear();
            }
            _ => {}
        }
    }

    event_created_child!(ClientData, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.data_control_offer_mimes.push(mime_type);
        }
    }
}

impl Dispatch<ZwlrDataControlSourceV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_source_v1::Event::Send { fd, .. } = event {
            let mut file = File::from(fd);
            let _ = file.write_all(&state.data_control_payload);
        }
    }
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_device_v1::Event::Selection { id } => {
                state.primary_offer = id;
            }
            zwp_primary_selection_device_v1::Event::DataOffer { .. } => {
                state.primary_offer_mimes.clear();
            }
            _ => {}
        }
    }

    event_created_child!(ClientData, ZwpPrimarySelectionDeviceV1, [
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (ZwpPrimarySelectionOfferV1, ()),
    ]);
}

impl Dispatch<ZwpPrimarySelectionOfferV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwpPrimarySelectionOfferV1,
        event: zwp_primary_selection_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event {
            state.primary_offer_mimes.push(mime_type);
        }
    }
}

impl Dispatch<ZwpPrimarySelectionSourceV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_source_v1::Event::Send { fd, .. } = event {
            let mut file = File::from(fd);
            let _ = file.write_all(&state.primary_payload);
        }
    }
}

impl Dispatch<XdgActivationTokenV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            state.activation_tokens.push(token);
        }
    }
}

impl Dispatch<ExtIdleNotificationV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => state.idle_events.push("idled"),
            ext_idle_notification_v1::Event::Resumed => state.idle_events.push("resumed"),
            _ => {}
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
                format: WEnum::Value(fmt),
                width,
                height,
                stride,
            } => {
                state.screencopy_buffer = Some((fmt, width, height, stride));
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                state.screencopy_failed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSurface, ()> for ClientData {
    fn event(
        state: &mut Self,
        surface: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let sid = surface.id().protocol_id();
        match event {
            wl_surface::Event::Enter { output } => {
                state
                    .surface_outputs
                    .entry(sid)
                    .or_default()
                    .insert(output.id().protocol_id());
            }
            wl_surface::Event::Leave { output } => {
                if let Some(set) = state.surface_outputs.get_mut(&sid) {
                    set.remove(&output.id().protocol_id());
                }
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                state
                    .surface_preferred_scales
                    .entry(sid)
                    .or_default()
                    .push(factor);
            }
            wl_surface::Event::PreferredBufferTransform {
                transform: WEnum::Value(transform),
            } => {
                state
                    .surface_preferred_transforms
                    .entry(sid)
                    .or_default()
                    .push(transform);
            }
            _ => {}
        }
    }
}

delegate_noop!(ClientData: ignore WlCompositor);
delegate_noop!(ClientData: ignore WlSubcompositor);
delegate_noop!(ClientData: ignore WlSubsurface);
delegate_noop!(ClientData: ignore ZwlrScreencopyManagerV1);
delegate_noop!(ClientData: ignore WlRegion);
delegate_noop!(ClientData: ignore WlShm);
delegate_noop!(ClientData: ignore WlShmPool);
delegate_noop!(ClientData: ignore WlBuffer);
delegate_noop!(ClientData: ignore WlOutput);
delegate_noop!(ClientData: ignore ZwlrLayerShellV1);
delegate_noop!(ClientData: ignore ExtSessionLockManagerV1);
delegate_noop!(ClientData: ignore ZxdgDecorationManagerV1);
delegate_noop!(ClientData: ignore WpFractionalScaleManagerV1);
delegate_noop!(ClientData: ignore WpViewporter);
delegate_noop!(ClientData: ignore WpCursorShapeManagerV1);
delegate_noop!(ClientData: ignore WpCursorShapeDeviceV1);
delegate_noop!(ClientData: ignore WlDataDeviceManager);
delegate_noop!(ClientData: ignore XdgPositioner);
delegate_noop!(ClientData: ignore ZxdgOutputManagerV1);
delegate_noop!(ClientData: ignore ZwlrDataControlManagerV1);
delegate_noop!(ClientData: ignore ExtDataControlManagerV1);
delegate_noop!(ClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(ClientData: ignore WpSecurityContextV1);
delegate_noop!(ClientData: ignore XdgWmDialogV1);
delegate_noop!(ClientData: ignore XdgToplevelTagManagerV1);
delegate_noop!(ClientData: ignore XdgDialogV1);
delegate_noop!(ClientData: ignore ZxdgExporterV2);
delegate_noop!(ClientData: ignore ZxdgImporterV2);
delegate_noop!(ClientData: ignore ZwpPrimarySelectionDeviceManagerV1);
delegate_noop!(ClientData: ignore XdgActivationV1);
delegate_noop!(ClientData: ignore ExtIdleNotifierV1);
delegate_noop!(ClientData: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(ClientData: ignore ZwpIdleInhibitorV1);
delegate_noop!(ClientData: ignore ZwpTextInputManagerV3);
delegate_noop!(ClientData: ignore ZwpInputMethodManagerV2);

impl Dispatch<ZwpTextInputV3, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                state.text_input_entered = Some(surface);
                state.text_input_enter_count += 1;
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                state.text_input_entered = None;
                state.text_input_leave_count += 1;
            }
            zwp_text_input_v3::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                state
                    .text_input_preedits
                    .push((text, cursor_begin, cursor_end));
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                state.text_input_commits.push(text);
            }
            zwp_text_input_v3::Event::Done { serial } => {
                state.text_input_done_serials.push(serial);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_v2::Event::Activate => {
                state.ime_activate_count += 1;
            }
            zwp_input_method_v2::Event::Deactivate => {
                state.ime_deactivate_count += 1;
            }
            zwp_input_method_v2::Event::SurroundingText {
                text,
                cursor,
                anchor,
            } => {
                state.ime_surrounding_texts.push((text, cursor, anchor));
            }
            zwp_input_method_v2::Event::Done => {
                state.ime_done_count += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputPopupSurfaceV2, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwpInputPopupSurfaceV2,
        event: zwp_input_popup_surface_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_input_popup_surface_v2::Event::TextInputRectangle {
            x,
            y,
            width,
            height,
        } = event
        {
            state.ime_popup_rects.push((x, y, width, height));
        }
    }
}

impl Dispatch<ZwpInputMethodKeyboardGrabV2, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodKeyboardGrabV2,
        event: zwp_input_method_keyboard_grab_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_keyboard_grab_v2::Event::Keymap { .. } => {
                state.ime_grab_keymap_count += 1;
            }
            zwp_input_method_keyboard_grab_v2::Event::RepeatInfo { rate, delay } => {
                state.ime_grab_repeat_info = Some((rate, delay));
            }
            zwp_input_method_keyboard_grab_v2::Event::Key {
                key,
                state: WEnum::Value(ks),
                ..
            } => {
                state.ime_grab_keys.push((key, ks));
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::Selection { id } => {
                state.ext_data_control_offer = id;
            }
            ext_data_control_device_v1::Event::DataOffer { .. } => {
                state.ext_data_control_offer_mimes.clear();
            }
            _ => {}
        }
    }

    event_created_child!(ClientData, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.ext_data_control_offer_mimes.push(mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_source_v1::Event::Send { fd, .. } = event {
            let mut file = File::from(fd);
            let _ = file.write_all(&state.ext_data_control_payload);
        }
    }
}

impl Dispatch<ZxdgExportedV2, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZxdgExportedV2,
        event: zxdg_exported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_exported_v2::Event::Handle { handle } = event {
            state.exported_handles.push(handle);
        }
    }
}

impl Dispatch<ZxdgImportedV2, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZxdgImportedV2,
        event: zxdg_imported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_imported_v2::Event::Destroyed = event {
            state.imported_destroyed_count += 1;
        }
    }
}

struct TestClient {
    conn: Connection,
    queue: EventQueue<ClientData>,
    data: ClientData,
}

impl TestClient {
    fn connect(compositor: &mut HeadlessCompositor) -> Self {
        let stream = compositor
            .connect_client()
            .expect("failed to connect headless Wayland client");
        Self::from_stream(stream, compositor)
    }

    fn connect_with_xdg_version(compositor: &mut HeadlessCompositor, max_version: u32) -> Self {
        let stream = compositor
            .connect_client()
            .expect("failed to connect headless Wayland client");
        let conn = Connection::from_socket(stream).expect("failed to wrap UnixStream");
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            data: ClientData {
                xdg_wm_base_max_version: Some(max_version),
                ..ClientData::default()
            },
        };
        client.roundtrip(compositor);
        client.roundtrip(compositor);
        client
    }

    fn from_stream(stream: UnixStream, compositor: &mut HeadlessCompositor) -> Self {
        let conn = Connection::from_socket(stream).expect("failed to wrap UnixStream");
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            data: ClientData::default(),
        };
        client.roundtrip(compositor);
        client.roundtrip(compositor);
        client
    }

    fn qh(&self) -> QueueHandle<ClientData> {
        self.queue.handle()
    }

    /// Drive bidirectional client <-> server message exchange until quiescent.
    fn roundtrip(&mut self, compositor: &mut HeadlessCompositor) {
        roundtrip_client(&self.conn, &mut self.queue, &mut self.data, compositor, 4);
    }

    /// Allocate a tiny `wl_shm` ARGB8888 buffer backed by an unlinked temporary file.
    fn create_shm_buffer(&self, width: i32, height: i32) -> (WlShmPool, WlBuffer) {
        let shm = self.data.shm.as_ref().expect("wl_shm not bound");
        create_shm_buffer(shm, &self.qh(), width, height)
    }

    /// Create and map a full `xdg_toplevel` (initial empty commit -> wait configure -> attach buffer -> commit).
    fn create_mapped_toplevel(
        &mut self,
        compositor: &mut HeadlessCompositor,
        app_id: &str,
        title: &str,
    ) -> (
        WlSurface,
        XdgSurface,
        XdgToplevel,
        ZxdgToplevelDecorationV1,
        WpFractionalScaleV1,
        WlShmPool,
        WlBuffer,
    ) {
        let qh = self.qh();
        let wl_surface = self
            .data
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let xdg_surface =
            self.data
                .wm_base
                .as_ref()
                .unwrap()
                .get_xdg_surface(&wl_surface, &qh, false);
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_string());
        toplevel.set_title(title.to_string());

        let decoration = self
            .data
            .decoration_manager
            .as_ref()
            .unwrap()
            .get_toplevel_decoration(&toplevel, &qh, ());
        let frac_scale = self
            .data
            .fractional_scale_manager
            .as_ref()
            .unwrap()
            .get_fractional_scale(&wl_surface, &qh, ());

        // Stage 1: initial empty commit
        wl_surface.commit();
        self.roundtrip(compositor);

        let w = self.data.last_toplevel_configure.width.max(1);
        let h = self.data.last_toplevel_configure.height.max(1);
        let (pool, buffer) = self.create_shm_buffer(w, h);

        // Stage 2: first non-null buffer commit
        wl_surface.attach(Some(&buffer), 0, 0);
        wl_surface.commit();
        self.roundtrip(compositor);

        (
            wl_surface,
            xdg_surface,
            toplevel,
            decoration,
            frac_scale,
            pool,
            buffer,
        )
    }
}

#[test]
fn protocol_globals_and_two_stage_initial_configure() {
    let mut cfg = Config::default();
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 2;

    let mut comp = HeadlessCompositor::new(cfg);
    // 2256x1504 @ 1.5x -> logical 1504x1003
    let mid = comp.add_output("eDP-1", (2256, 1504), 1.5, (0, 0));

    let mut client = TestClient::connect(&mut comp);

    // Verify all Phase 1 core globals are advertised.
    for required in [
        "wl_compositor",
        "wl_shm",
        "wl_seat",
        "wl_output",
        "xdg_wm_base",
        "zxdg_decoration_manager_v1",
        "wl_data_device_manager",
        "wp_fractional_scale_manager_v1",
        "wp_viewporter",
        "wp_cursor_shape_manager_v1",
    ] {
        assert!(
            client.data.globals.contains(required),
            "missing required Wayland global: {required}"
        );
    }

    let qh = client.qh();
    let wl_surface = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let xdg_surface =
        client
            .data
            .wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&wl_surface, &qh, false);
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_app_id("alacritty".into());
    toplevel.set_title("Terminal".into());
    let _decoration = client
        .data
        .decoration_manager
        .as_ref()
        .unwrap()
        .get_toplevel_decoration(&toplevel, &qh, ());
    let _frac_scale = client
        .data
        .fractional_scale_manager
        .as_ref()
        .unwrap()
        .get_fractional_scale(&wl_surface, &qh, ());

    // Before initial commit: leaf-core has zero windows, shell tracks pending_toplevel.
    client.roundtrip(&mut comp);
    assert!(comp.state().core.windows.is_empty());
    assert_eq!(comp.state().pending_toplevels.len(), 1);

    // Stage 1: initial empty commit.
    wl_surface.commit();
    client.roundtrip(&mut comp);

    assert_eq!(comp.state().core.windows.len(), 1);
    let win = comp.state().core.windows.values().next().unwrap();
    assert_eq!(win.lifecycle, WindowLifecycle::Pending);
    assert_eq!(win.meta.app_id.as_deref(), Some("alacritty"));
    assert_eq!(win.meta.title.as_deref(), Some("Terminal"));
    // Pending window MUST NOT steal Wayland keyboard focus yet.
    assert!(client.data.keyboard_focus.is_none());

    // Initial configure must carry exact target content_rect (1504 - 4, 1003 - 4),
    // all four Tiled* states, ServerSide decoration, bounds, and fractional scale 180 (1.5 * 120).
    let layout = compute_layout(&comp.state().core, mid).unwrap();
    let expected = layout.leaves[0].content_rect;
    assert_eq!(expected.width, 1500);
    assert_eq!(expected.height, 999);

    let cfg_event = client
        .data
        .toplevel_configures
        .last()
        .expect("initial configure not received");
    assert_eq!(cfg_event.width, expected.width);
    assert_eq!(cfg_event.height, expected.height);
    assert_eq!(cfg_event.bounds, Some((1504, 1003)));
    assert_eq!(
        cfg_event.decoration_mode,
        Some(zxdg_toplevel_decoration_v1::Mode::ServerSide)
    );
    for tiled_state in [
        xdg_toplevel::State::TiledLeft,
        xdg_toplevel::State::TiledRight,
        xdg_toplevel::State::TiledTop,
        xdg_toplevel::State::TiledBottom,
    ] {
        assert!(
            cfg_event.states.contains(&tiled_state),
            "initial configure missing {tiled_state:?}"
        );
    }
    assert!(
        client.data.preferred_scales.contains(&180),
        "expected wp_fractional_scale_v1 scale 180 (1.5 * 120), got {:?}",
        client.data.preferred_scales
    );

    // Stage 2: attach buffer and commit -> promotes to Active & receives keyboard focus.
    let (_pool, buffer) = client.create_shm_buffer(expected.width, expected.height);
    wl_surface.attach(Some(&buffer), 0, 0);
    wl_surface.commit();
    client.roundtrip(&mut comp);

    let win = comp.state().core.windows.values().next().unwrap();
    assert_eq!(win.lifecycle, WindowLifecycle::Active);
    assert!(comp.state().pending_toplevels.is_empty());
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&wl_surface));
    assert!(
        client
            .data
            .last_toplevel_configure
            .states
            .contains(&xdg_toplevel::State::Activated)
    );
}

#[test]
fn pending_toplevel_destroyed_before_buffer_leaves_zero_ghost_nodes() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let qh = client.qh();

    // Case A: destroyed BEFORE initial empty commit.
    let s1 = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x1 = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s1, &qh, false);
    let t1 = x1.get_toplevel(&qh, ());
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().pending_toplevels.len(), 1);

    t1.destroy();
    x1.destroy();
    s1.destroy();
    client.roundtrip(&mut comp);

    assert!(comp.state().pending_toplevels.is_empty());
    assert!(comp.state().core.windows.is_empty());
    assert!(comp.state().core.nodes.is_empty());
    assert!(comp.state().core.check_invariants().is_ok());

    // Case B: destroyed AFTER initial empty commit (initial configure sent) but BEFORE buffer commit.
    let s2 = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x2 = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s2, &qh, false);
    let t2 = x2.get_toplevel(&qh, ());
    s2.commit();
    client.roundtrip(&mut comp);

    assert_eq!(comp.state().pending_toplevels.len(), 1);
    assert_eq!(comp.state().core.windows.len(), 1);
    assert_eq!(comp.state().core.nodes.len(), 1);

    t2.destroy();
    x2.destroy();
    s2.destroy();
    client.roundtrip(&mut comp);

    assert!(comp.state().pending_toplevels.is_empty());
    assert!(comp.state().mapped_windows.is_empty());
    assert!(comp.state().surface_to_window.is_empty());
    assert!(comp.state().core.windows.is_empty());
    assert!(comp.state().core.nodes.is_empty());
    assert!(comp.state().core.check_invariants().is_ok());
}

#[test]
fn dialog_window_type_synthesized_for_parent_or_fixed_size() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (_s_parent, _x_parent, t_parent, _d, _fs, _p, _b) =
        client.create_mapped_toplevel(&mut comp, "app", "Main");
    let parent_wid = comp.state().core.windows.keys().next().unwrap();

    // 1) Transient child (`set_parent`) -> WindowType::Dialog + floating + transient_for.
    let qh = client.qh();
    let s_child = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x_child = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_child, &qh, false);
    let t_child = x_child.get_toplevel(&qh, ());
    t_child.set_parent(Some(&t_parent));
    s_child.commit();
    client.roundtrip(&mut comp);

    let child_win = comp
        .state()
        .core
        .windows
        .values()
        .find(|w| w.id != parent_wid)
        .expect("child window registered");
    assert_eq!(child_win.meta.window_type, WindowType::Dialog);
    assert_eq!(child_win.meta.transient_for, Some(parent_wid));
    assert!(child_win.floating);

    // 2) Fixed-size (`min_size == max_size > 0`) without parent -> WindowType::Dialog + floating.
    let s_fixed = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x_fixed = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_fixed, &qh, false);
    let t_fixed = x_fixed.get_toplevel(&qh, ());
    t_fixed.set_app_id("fixed-dialog".into());
    t_fixed.set_min_size(400, 300);
    t_fixed.set_max_size(400, 300);
    s_fixed.commit();
    client.roundtrip(&mut comp);

    let fixed_win = comp
        .state()
        .core
        .windows
        .values()
        .find(|w| w.meta.app_id.as_deref() == Some("fixed-dialog"))
        .expect("fixed-size dialog registered");
    assert_eq!(fixed_win.meta.window_type, WindowType::Dialog);
    assert!(fixed_win.floating);
}

#[test]
fn xdg_popup_constrained_against_full_monitor_geometry_not_parent_slot() {
    let mut cfg = Config::default();
    cfg.general.smart_borders = true;
    cfg.general.smart_gaps = true;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    // Tile two windows side-by-side: left = [0..960], right = [960..1920].
    let (s_left, x_left, _t_left, _d1, _fs1, _p1, _b1) =
        client.create_mapped_toplevel(&mut comp, "left", "Left");
    let (_s_right, x_right, _t_right, _d2, _fs2, _p2, _b2) =
        client.create_mapped_toplevel(&mut comp, "right", "Right");

    // 1) Popup anchored near the right edge of the LEFT window (x = 850, width = 300).
    // Its right edge is 1150 > 960 (parent tiled slot), but 1150 < 1920 (full monitor geometry).
    // It MUST NOT be slid/flipped back inside the 960-wide parent slot!
    let qh = client.qh();
    let positioner = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .create_positioner(&qh, ());
    positioner.set_size(300, 200);
    positioner.set_anchor_rect(850, 100, 10, 10);
    positioner.set_anchor(Anchor::TopLeft);
    positioner.set_gravity(Gravity::BottomRight);
    positioner
        .set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::FlipX);

    // Deliver a key event so the client receives a valid input serial for `xdg_popup.grab`.
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(38),
        KeyState::Pressed,
        InputTime::from_millis(10),
    );
    client.roundtrip(&mut comp);
    let grab_serial = client
        .data
        .last_keyboard_key_serial
        .expect("focused client must receive a keyboard key serial");

    let s_popup = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x_popup = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_popup, &qh, true);
    let popup = x_popup.get_popup(Some(&x_left), &positioner, &qh, ());
    if let Some(seat) = client.data.seat.as_ref() {
        popup.grab(seat, grab_serial);
    }
    s_popup.commit();
    client.roundtrip(&mut comp);

    let popup_cfg = client
        .data
        .popup_configures
        .last()
        .expect("popup configure not received");
    assert_eq!(
        popup_cfg.x, 850,
        "popup should extend past parent 960px slot"
    );
    assert_eq!(popup_cfg.y, 100);
    assert_eq!(popup_cfg.width, 300);
    assert_eq!(popup_cfg.height, 200);

    // Grabbing popup must take keyboard focus via ShellFocusArbiter, then return focus on destroy.
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&s_popup));
    popup.destroy();
    x_popup.destroy();
    s_popup.destroy();
    client.roundtrip(&mut comp);
    assert_ne!(client.data.keyboard_focus.as_ref(), Some(&s_popup));

    // 2) Popup near the RIGHT monitor edge (x = 840 relative to right window at x = 960,
    // so global x = 1800, width = 300 -> 2100 > 1920) MUST be constrained inside the monitor.
    let edge_pos = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .create_positioner(&qh, ());
    edge_pos.set_size(300, 200);
    edge_pos.set_anchor_rect(840, 100, 10, 10);
    edge_pos.set_anchor(Anchor::TopLeft);
    edge_pos.set_gravity(Gravity::BottomRight);
    edge_pos.set_constraint_adjustment(ConstraintAdjustment::SlideX);

    let s_edge = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x_edge = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_edge, &qh, true);
    let _edge_popup = x_edge.get_popup(Some(&x_right), &edge_pos, &qh, ());
    s_edge.commit();
    client.roundtrip(&mut comp);

    let edge_cfg = client
        .data
        .popup_configures
        .last()
        .expect("edge popup configure not received");
    assert!(
        960 + edge_cfg.x + edge_cfg.width <= 1920,
        "popup overflowing monitor right edge should be constrained inside 1920px monitor, got x={} w={}",
        edge_cfg.x,
        edge_cfg.width
    );
    let _ = s_left;
}

#[test]
fn multi_output_and_live_hotplug_preserves_bijection_and_reconfigures() {
    let mut cfg = Config::default();
    cfg.general.smart_borders = true;
    cfg.general.smart_gaps = true;
    cfg.theme.border_width = 2;

    let mut comp = HeadlessCompositor::new(cfg);
    // Output 1: 4K @ 2.0x -> logical 1920x1080
    let dp1 = comp.add_output("DP-1", (3840, 2160), 2.0, (0, 0));
    // Output 2: HiDPI laptop @ 1.5x -> logical 1504x1003
    let edp1 = comp.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));

    let mut client1 = TestClient::connect(&mut comp);
    let mut client2 = TestClient::connect(&mut comp);

    assert_eq!(client1.data.outputs.len(), 2);

    // Map window 1 on focused output DP-1 (1920x1080).
    let _w1 = client1.create_mapped_toplevel(&mut comp, "term-1", "DP-1 Term");
    assert_eq!(client1.data.last_toplevel_configure.width, 1920);
    assert_eq!(client1.data.last_toplevel_configure.height, 1080);

    // Focus eDP-1 and map window 2 (1504x1003).
    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("eDP-1".into()),
        })
        .unwrap();
    let _w2 = client2.create_mapped_toplevel(&mut comp, "term-2", "eDP-1 Term");
    assert_eq!(client2.data.last_toplevel_configure.width, 1504);
    assert_eq!(client2.data.last_toplevel_configure.height, 1003);
    assert!(comp.state().core.check_invariants().is_ok());

    let edp_ws_name = comp.state().core.workspaces
        [comp.state().core.monitors[edp1].active_workspace]
        .name
        .clone();

    // Hot-unplug eDP-1: bijection must hold and workspace remains in global pool.
    assert!(comp.remove_output(edp1));
    assert_eq!(comp.state().core.monitors.len(), 1);
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));
    assert!(comp.state().core.check_invariants().is_ok());

    // Switch DP-1 to eDP-1's former workspace -> window 2 must re-configure to DP-1's 1920x1080!
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace { name: edp_ws_name })
        .unwrap();
    client2.roundtrip(&mut comp);
    assert_eq!(client2.data.last_toplevel_configure.width, 1920);
    assert_eq!(client2.data.last_toplevel_configure.height, 1080);

    // Hot-reattach eDP-1 -> bijection holds across both outputs.
    let edp1_reattached = comp.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));
    assert_eq!(comp.state().core.monitors.len(), 2);
    assert_ne!(
        comp.state().core.monitors[dp1].active_workspace,
        comp.state().core.monitors[edp1_reattached].active_workspace
    );
    assert!(comp.state().core.check_invariants().is_ok());
}

#[test]
fn cursor_shape_and_surface_transitions_schedule_redraws() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let edp1 = comp.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.create_mapped_toplevel(&mut comp, "cursor-app", "Cursor App");

    // Move pointer into the mapped window on DP-1 so client receives `wl_pointer.enter`.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((200.0, 200.0)),
        InputTime::from_millis(1),
    );
    comp.flush();
    client.roundtrip(&mut comp);

    let enter_serial = client
        .data
        .pointer_enter_serial
        .expect("client must receive wl_pointer.enter serial");
    let wl_pointer = client
        .data
        .pointer
        .as_ref()
        .expect("wl_pointer not bound")
        .clone();
    let shape_mgr = client
        .data
        .cursor_shape_manager
        .as_ref()
        .expect("wp_cursor_shape_manager_v1 not bound")
        .clone();

    // 1. `wp_cursor_shape_manager_v1` sets a named cursor shape -> updates status + schedules redraw.
    comp.state_mut().redraw_requested.clear();
    let qh = client.queue.handle();
    let shape_device = shape_mgr.get_pointer(&wl_pointer, &qh, ());
    shape_device.set_shape(enter_serial, wp_cursor_shape_device_v1::Shape::Text);
    client.roundtrip(&mut comp);

    assert!(matches!(
        comp.state().cursor_status,
        CursorImageStatus::Named(CursorIcon::Text)
    ));
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "wp_cursor_shape set_shape must schedule redraw on cursor monitor"
    );

    // 2. `wl_pointer.set_cursor` with a client surface + hotspot -> updates status + schedules redraw.
    comp.state_mut().redraw_requested.clear();
    let cursor_surface = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let (_pool, cursor_buf) = client.create_shm_buffer(16, 16);
    cursor_surface.attach(Some(&cursor_buf), 0, 0);
    cursor_surface.damage_buffer(0, 0, 16, 16);
    cursor_surface.commit();
    wl_pointer.set_cursor(enter_serial, Some(&cursor_surface), 5, 7);
    client.roundtrip(&mut comp);

    match &comp.state().cursor_status {
        CursorImageStatus::Surface(surf) => {
            assert_eq!(cursor::surface_cursor_hotspot(surf), Point::from((5, 7)));
        }
        other => panic!("expected CursorImageStatus::Surface, got {other:?}"),
    }
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "wl_pointer.set_cursor(surface) must schedule redraw on cursor monitor"
    );

    // 3. `wl_pointer.set_cursor(None)` hides cursor -> updates status + schedules redraw.
    comp.state_mut().redraw_requested.clear();
    wl_pointer.set_cursor(enter_serial, None, 0, 0);
    client.roundtrip(&mut comp);

    assert!(matches!(
        comp.state().cursor_status,
        CursorImageStatus::Hidden
    ));
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "wl_pointer.set_cursor(None) must schedule redraw on cursor monitor"
    );

    // 4. Moving pointer across monitor boundary (DP-1 -> eDP-1) schedules redraw on BOTH
    // outputs so the old output clears the cursor (no ghost cursor) and the new output paints it.
    comp.state_mut().redraw_requested.clear();
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((2000.0, 200.0)),
        InputTime::from_millis(2),
    );
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "cross-monitor pointer motion must schedule redraw on previous monitor to clear cursor"
    );
    assert!(
        comp.state().redraw_requested.contains(&edp1),
        "cross-monitor pointer motion must schedule redraw on destination monitor"
    );
}

#[test]
fn layer_shell_exclusive_zone_shrinks_and_restores_workarea() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut app_client = TestClient::connect(&mut comp);
    let mut bar_client = TestClient::connect(&mut comp);

    assert!(
        bar_client.data.globals.contains("zwlr_layer_shell_v1"),
        "zwlr_layer_shell_v1 global must be advertised"
    );

    // 1. Map a tiled window on DP-1 -> fills full 1920x1080.
    let (_app_surface, _app_xdg, _app_toplevel, _app_dec, _app_fs, _app_pool, _app_buf) =
        app_client.create_mapped_toplevel(&mut comp, "foot", "term");
    let initial_cfg = app_client.data.toplevel_configures.last().unwrap().clone();
    assert_eq!((initial_cfg.width, initial_cfg.height), (1920, 1080));

    // 2. Map a `Top` layer surface anchored TOP|LEFT|RIGHT with height=32 and exclusive_zone=32 (`waybar`).
    let qh = bar_client.queue.handle();
    let bar_wl = bar_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let bar_layer = bar_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &bar_wl,
            None,
            ClientLayer::Top,
            "waybar".to_string(),
            &qh,
            (),
        );
    bar_layer.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    bar_layer.set_size(0, 32);
    bar_layer.set_exclusive_zone(32);
    bar_wl.commit();
    bar_client.roundtrip(&mut comp);

    assert_eq!(
        bar_client
            .data
            .layer_configures
            .last()
            .map(|&(w, h, _)| (w, h)),
        Some((1920, 32)),
        "waybar layer surface must receive configure(1920, 32)"
    );

    // Attach buffer and commit.
    let (_bar_pool, bar_buf) = bar_client.create_shm_buffer(1920, 32);
    bar_wl.attach(Some(&bar_buf), 0, 0);
    bar_wl.damage_buffer(0, 0, 1920, 32);
    bar_wl.commit();
    bar_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    let workarea = comp.state().core.monitors[dp1].workarea;
    assert_eq!(
        (workarea.x, workarea.y, workarea.width, workarea.height),
        (0, 32, 1920, 1048),
        "monitor workarea must shrink by 32 logical px at top"
    );
    let shrunk_cfg = app_client.data.toplevel_configures.last().unwrap().clone();
    assert_eq!(
        (shrunk_cfg.width, shrunk_cfg.height),
        (1920, 1048),
        "tiled window configure rect must shrink by 32 logical px"
    );

    // 3. Destroy the `Top` layer surface -> workarea and tiled window restore to 1920x1080.
    bar_layer.destroy();
    bar_wl.destroy();
    bar_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    let restored_workarea = comp.state().core.monitors[dp1].workarea;
    assert_eq!(
        (
            restored_workarea.x,
            restored_workarea.y,
            restored_workarea.width,
            restored_workarea.height
        ),
        (0, 0, 1920, 1080),
        "destroying exclusive layer surface must restore full workarea"
    );
    let restored_cfg = app_client.data.toplevel_configures.last().unwrap().clone();
    assert_eq!(
        (restored_cfg.width, restored_cfg.height),
        (1920, 1080),
        "destroying exclusive layer surface must restore tiled window configure rect"
    );
}

#[test]
fn layer_shell_overlay_exclusive_grabs_and_restores_keyboard_focus() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut app_client = TestClient::connect(&mut comp);
    let mut launcher_client = TestClient::connect(&mut comp);

    // 1. Map a tiled window and verify it owns keyboard focus.
    let (app_surface, _app_xdg, _app_toplevel, _app_dec, _app_fs, _app_pool, _app_buf) =
        app_client.create_mapped_toplevel(&mut comp, "foot", "term");
    assert_eq!(
        app_client.data.keyboard_focus.as_ref(),
        Some(&app_surface),
        "tiled window must initially own keyboard focus"
    );

    // 2. Map an `Overlay` layer surface with `KeyboardInteractivity::Exclusive` (`tofi`).
    let qh = launcher_client.queue.handle();
    let tofi_wl = launcher_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let tofi_layer = launcher_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &tofi_wl,
            None,
            ClientLayer::Overlay,
            "launcher".to_string(),
            &qh,
            (),
        );
    tofi_layer.set_size(600, 400);
    tofi_layer.set_keyboard_interactivity(ClientKeyboardInteractivity::Exclusive);
    tofi_wl.commit();
    launcher_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    assert_eq!(
        launcher_client.data.keyboard_focus.as_ref(),
        Some(&tofi_wl),
        "Overlay + Exclusive layer surface must immediately take keyboard focus"
    );
    assert_eq!(
        app_client.data.keyboard_focus, None,
        "tiled window must lose keyboard focus while Exclusive Overlay is mapped"
    );

    // 3. Destroy the Overlay layer surface -> keyboard focus restores cleanly to tiled window.
    tofi_layer.destroy();
    tofi_wl.destroy();
    launcher_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    assert_eq!(
        launcher_client.data.keyboard_focus, None,
        "destroyed Overlay layer surface must not hold keyboard focus"
    );
    assert_eq!(
        app_client.data.keyboard_focus.as_ref(),
        Some(&app_surface),
        "tiled window must cleanly regain keyboard focus after Overlay is destroyed"
    );
}

#[test]
fn layer_shell_on_demand_click_focus_and_input_region_passthrough() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut app_client = TestClient::connect(&mut comp);
    let mut panel_client = TestClient::connect(&mut comp);
    let mut osd_client = TestClient::connect(&mut comp);

    // 1. Map a full-screen-sized tiled window.
    let (app_surface, _app_xdg, _app_toplevel, _app_dec, _app_fs, _app_pool, _app_buf) =
        app_client.create_mapped_toplevel(&mut comp, "foot", "term");
    assert_eq!(app_client.data.keyboard_focus.as_ref(), Some(&app_surface));

    // 2. Map a `Top` layer surface with `KeyboardInteractivity::OnDemand` at top-left (200x60).
    let qh_panel = panel_client.queue.handle();
    let panel_wl = panel_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_panel, ());
    let panel_layer = panel_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &panel_wl,
            None,
            ClientLayer::Top,
            "panel".to_string(),
            &qh_panel,
            (),
        );
    panel_layer.set_anchor(LayerAnchor::Top | LayerAnchor::Left);
    panel_layer.set_size(200, 60);
    panel_layer.set_keyboard_interactivity(ClientKeyboardInteractivity::OnDemand);
    panel_wl.commit();
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);
    // Before committing a buffer, the `OnDemand` surface must not take keyboard focus yet.
    assert_eq!(app_client.data.keyboard_focus.as_ref(), Some(&app_surface));
    assert_eq!(panel_client.data.keyboard_focus, None);

    let (_panel_pool, panel_buf) = panel_client.create_shm_buffer(200, 60);
    panel_wl.attach(Some(&panel_buf), 0, 0);
    panel_wl.damage_buffer(0, 0, 200, 60);
    panel_wl.commit();
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    // Newly mapped `OnDemand` layer surface receives initial keyboard focus on first buffer commit.
    assert_eq!(panel_client.data.keyboard_focus.as_ref(), Some(&panel_wl));
    assert_eq!(app_client.data.keyboard_focus, None);

    // Click outside on the tiled window at (500, 500) -> tiled window regains keyboard focus.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((500.0, 500.0)),
        InputTime::from_millis(1),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(2),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(3),
    );
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);
    assert_eq!(app_client.data.keyboard_focus.as_ref(), Some(&app_surface));
    assert_eq!(panel_client.data.keyboard_focus, None);

    // Click inside the `OnDemand` panel at (50, 30) -> panel regains keyboard focus.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((50.0, 30.0)),
        InputTime::from_millis(4),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(5),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(6),
    );
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    assert_eq!(
        panel_client.data.keyboard_focus.as_ref(),
        Some(&panel_wl),
        "clicking inside OnDemand layer surface must grant it keyboard focus"
    );
    assert_eq!(app_client.data.keyboard_focus, None);

    // Click outside on the tiled window at (500, 500) -> tiled window regains keyboard focus.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((500.0, 500.0)),
        InputTime::from_millis(4),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(5),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(6),
    );
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    assert_eq!(
        app_client.data.keyboard_focus.as_ref(),
        Some(&app_surface),
        "clicking outside OnDemand layer surface must restore focus to tiled window"
    );
    assert_eq!(panel_client.data.keyboard_focus, None);

    // 3. Map a click-through `Top` layer surface (`wob`-style empty `input_region`) at top-right.
    let qh_osd = osd_client.queue.handle();
    let osd_wl = osd_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_osd, ());
    let empty_region = osd_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&qh_osd, ());
    osd_wl.set_input_region(Some(&empty_region));
    let osd_layer = osd_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &osd_wl,
            None,
            ClientLayer::Top,
            "wob".to_string(),
            &qh_osd,
            (),
        );
    osd_layer.set_anchor(LayerAnchor::Top | LayerAnchor::Right);
    osd_layer.set_size(200, 60);
    osd_wl.commit();
    osd_client.roundtrip(&mut comp);
    let (_osd_pool, osd_buf) = osd_client.create_shm_buffer(200, 60);
    osd_wl.attach(Some(&osd_buf), 0, 0);
    osd_wl.damage_buffer(0, 0, 200, 60);
    osd_wl.commit();
    osd_client.roundtrip(&mut comp);

    // Move pointer over the `wob` rect (x=1800, y=30): empty input region must pass through
    // to the tiled window underneath rather than entering `osd_wl`.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((1800.0, 30.0)),
        InputTime::from_millis(7),
    );
    osd_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    assert_eq!(
        osd_client.data.pointer_focus, None,
        "empty input_region layer surface must not capture pointer events"
    );
    assert_eq!(
        app_client.data.pointer_focus.as_ref(),
        Some(&app_surface),
        "pointer events over empty input_region layer surface must pass through to tiled window"
    );
}

#[test]
fn layer_shell_background_preserves_divider_drag_and_empty_monitor_click_focus() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 8;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));
    let dp2 = comp.add_output("DP-2", (1000, 800), 1.0, (1000, 0));

    let mut bg_client = TestClient::connect(&mut comp);
    let mut app_client1 = TestClient::connect(&mut comp);
    let mut app_client2 = TestClient::connect(&mut comp);

    assert_eq!(bg_client.data.outputs.len(), 2);

    // Map `swaybg`-style `Background` layer surfaces covering both monitors.
    let qh_bg = bg_client.queue.handle();
    let mut bg_handles = Vec::new();
    for idx in 0..2 {
        let out = bg_client.data.outputs[idx].clone();
        let surf = bg_client
            .data
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh_bg, ());
        let layer = bg_client
            .data
            .layer_shell
            .as_ref()
            .unwrap()
            .get_layer_surface(
                &surf,
                Some(&out),
                ClientLayer::Background,
                "wallpaper".to_string(),
                &qh_bg,
                (),
            );
        layer.set_anchor(
            LayerAnchor::Top | LayerAnchor::Bottom | LayerAnchor::Left | LayerAnchor::Right,
        );
        layer.set_exclusive_zone(-1);
        surf.commit();
        bg_client.roundtrip(&mut comp);
        let (pool, buf) = bg_client.create_shm_buffer(1000, 800);
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, 1000, 800);
        surf.commit();
        bg_client.roundtrip(&mut comp);
        bg_handles.push((surf, layer, pool, buf));
    }

    // Map two tiled windows side-by-side on DP-1 (split divider at x=500).
    let _w1 = app_client1.create_mapped_toplevel(&mut comp, "foot", "left");
    let _w2 = app_client2.create_mapped_toplevel(&mut comp, "foot", "right");
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));

    // 1. Hover over the 8px gap between the two tiled windows (which hits `swaybg` behind it):
    // cursor must become `ColResize` and left-press must start a `SplitDivider` grab.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((500.0, 400.0)),
        InputTime::from_millis(1),
    );
    assert!(
        matches!(
            comp.state().cursor_status,
            CursorImageStatus::Named(CursorIcon::EwResize)
        ),
        "Background layer (swaybg) must not suppress split-divider hover cursor"
    );

    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(2),
    );
    assert!(
        matches!(
            comp.state().pointer.grab,
            Some(pointer::ActivePointerGrab {
                kind: pointer::PointerGrab::SplitDivider { .. },
                ..
            })
        ),
        "Background layer (swaybg) must not block direct split-divider drag"
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(3),
    );

    // 2. Click on empty DP-2 (hitting DP-2's `swaybg` Background surface) -> focuses DP-2.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((1500.0, 400.0)),
        InputTime::from_millis(4),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(5),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(6),
    );
    assert_eq!(
        comp.state().core.focused_monitor,
        Some(dp2),
        "clicking Background layer (swaybg) on an empty unfocused monitor must focus that monitor"
    );
    drop(bg_handles);
}

#[test]
fn layer_shell_on_demand_released_by_core_focus_change_and_ffm() {
    let mut cfg = Config::default();
    cfg.general.focus_follows_mouse = true;
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut app_client = TestClient::connect(&mut comp);
    let mut panel_client = TestClient::connect(&mut comp);

    let (app_surface, _app_xdg, _app_toplevel, _app_dec, _app_fs, _app_pool, _app_buf) =
        app_client.create_mapped_toplevel(&mut comp, "foot", "term");

    let qh_panel = panel_client.queue.handle();
    let panel_wl = panel_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_panel, ());
    let panel_layer = panel_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &panel_wl,
            None,
            ClientLayer::Top,
            "panel".to_string(),
            &qh_panel,
            (),
        );
    panel_layer.set_anchor(LayerAnchor::Top | LayerAnchor::Left);
    panel_layer.set_size(200, 60);
    panel_layer.set_keyboard_interactivity(ClientKeyboardInteractivity::OnDemand);
    panel_wl.commit();
    panel_client.roundtrip(&mut comp);
    let (_panel_pool, panel_buf) = panel_client.create_shm_buffer(200, 60);
    panel_wl.attach(Some(&panel_buf), 0, 0);
    panel_wl.damage_buffer(0, 0, 200, 60);
    panel_wl.commit();
    panel_client.roundtrip(&mut comp);

    // Click inside `OnDemand` panel -> panel gets keyboard focus.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((50.0, 30.0)),
        InputTime::from_millis(1),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(2),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(3),
    );
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);
    assert_eq!(panel_client.data.keyboard_focus.as_ref(), Some(&panel_wl));

    // 1. Core workspace switch (and back) must release `OnDemand` focus.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    panel_client.roundtrip(&mut comp);
    assert_eq!(
        panel_client.data.keyboard_focus, None,
        "FocusWorkspace must release OnDemand layer-shell keyboard focus"
    );
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    app_client.roundtrip(&mut comp);
    assert_eq!(app_client.data.keyboard_focus.as_ref(), Some(&app_surface));

    // 2. Click `OnDemand` panel again, then hover tiled window with `focus_follows_mouse = true`:
    // hovering the already-core-focused tiled window must still release `OnDemand` focus.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((50.0, 30.0)),
        InputTime::from_millis(4),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(5),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(6),
    );
    panel_client.roundtrip(&mut comp);
    assert_eq!(panel_client.data.keyboard_focus.as_ref(), Some(&panel_wl));

    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((500.0, 500.0)),
        InputTime::from_millis(7),
    );
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);
    assert_eq!(
        panel_client.data.keyboard_focus, None,
        "focus_follows_mouse onto tiled window must release OnDemand layer focus"
    );
    assert_eq!(app_client.data.keyboard_focus.as_ref(), Some(&app_surface));
}

#[test]
fn layer_shell_popup_constrained_against_hosting_monitor_geometry() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut bar_client = TestClient::connect(&mut comp);
    let qh = bar_client.queue.handle();

    // 1. Map a `Top` layer surface (`waybar`, 1920x32 at y=0).
    let bar_wl = bar_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let bar_layer = bar_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &bar_wl,
            None,
            ClientLayer::Top,
            "waybar".to_string(),
            &qh,
            (),
        );
    bar_layer.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    bar_layer.set_size(0, 32);
    bar_layer.set_exclusive_zone(32);
    bar_wl.commit();
    bar_client.roundtrip(&mut comp);

    let (_bar_pool, bar_buf) = bar_client.create_shm_buffer(1920, 32);
    bar_wl.attach(Some(&bar_buf), 0, 0);
    bar_wl.damage_buffer(0, 0, 1920, 32);
    bar_wl.commit();
    bar_client.roundtrip(&mut comp);

    // 2. Open an `xdg_popup` parented to `bar_layer` positioned near the right edge
    // (anchor x=1850, popup width=300 -> unconstrained would overflow past x=1920).
    let wm_base = bar_client.data.wm_base.as_ref().unwrap().clone();
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(300, 200);
    positioner.set_anchor_rect(1850, 0, 50, 32);
    positioner.set_anchor(Anchor::BottomLeft);
    positioner.set_gravity(Gravity::BottomRight);
    positioner.set_constraint_adjustment(
        ConstraintAdjustment::SlideX
            | ConstraintAdjustment::SlideY
            | ConstraintAdjustment::FlipX
            | ConstraintAdjustment::FlipY,
    );

    let popup_wl = bar_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let popup_xdg = wm_base.get_xdg_surface(&popup_wl, &qh, true);
    let popup = popup_xdg.get_popup(None, &positioner, &qh, ());
    bar_layer.get_popup(&popup);
    popup_wl.commit();
    bar_client.roundtrip(&mut comp);

    let cfg = bar_client
        .data
        .popup_configures
        .last()
        .expect("layer-shell xdg_popup must receive initial configure");
    assert!(
        cfg.x >= 0 && cfg.x + cfg.width <= 1920,
        "layer-shell popup must be constrained within monitor width (0..1920), got x={} width={}",
        cfg.x,
        cfg.width
    );
    assert!(
        cfg.y >= 0 && cfg.y + cfg.height <= 1080,
        "layer-shell popup must be constrained within monitor height (0..1080), got y={} height={}",
        cfg.y,
        cfg.height
    );
}

#[test]
fn session_lock_lifecycle_focus_routing_and_concurrent_rejection() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // 1. Map a tiled window AND an `Overlay + Exclusive` layer surface (`tofi`).
    let mut app_client = TestClient::connect(&mut comp);
    let _app_win = app_client.create_mapped_toplevel(&mut comp, "app.terminal", "Terminal");

    let mut overlay_client = TestClient::connect(&mut comp);
    let qh_ov = overlay_client.queue.handle();
    let ov_wl = overlay_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_ov, ());
    let ov_layer = overlay_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &ov_wl,
            None,
            ClientLayer::Overlay,
            "tofi".to_string(),
            &qh_ov,
            (),
        );
    ov_layer.set_size(400, 300);
    ov_layer.set_keyboard_interactivity(ClientKeyboardInteractivity::Exclusive);
    ov_wl.commit();
    overlay_client.roundtrip(&mut comp);
    let (_ov_pool, ov_buf) = overlay_client.create_shm_buffer(400, 300);
    ov_wl.attach(Some(&ov_buf), 0, 0);
    ov_wl.damage_buffer(0, 0, 400, 300);
    ov_wl.commit();
    overlay_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);
    assert_eq!(overlay_client.data.keyboard_focus.as_ref(), Some(&ov_wl));

    // 2. Lock the session via `ext_session_lock_manager_v1`.
    let mut lock_client = TestClient::connect(&mut comp);
    assert!(
        lock_client
            .data
            .globals
            .contains("ext_session_lock_manager_v1"),
        "ext_session_lock_manager_v1 must be advertised"
    );
    let qh_lock = lock_client.queue.handle();
    let lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&qh_lock, ());
    lock_client.roundtrip(&mut comp);
    overlay_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    assert!(lock_client.data.lock_locked, "locker must receive `locked`");
    assert!(comp.state().is_session_locked());
    assert_eq!(
        overlay_client.data.keyboard_focus, None,
        "Overlay exclusive layer surface must lose focus when locked"
    );
    assert_eq!(
        app_client.data.keyboard_focus, None,
        "Tiled window must not receive focus when locked"
    );

    // 3. A second client racing to lock must be rejected with `finished`.
    let mut competing_client = TestClient::connect(&mut comp);
    let qh_comp = competing_client.queue.handle();
    let _competing_lock = competing_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&qh_comp, ());
    competing_client.roundtrip(&mut comp);
    assert!(
        competing_client.data.lock_finished && !competing_client.data.lock_locked,
        "concurrent lock attempt must receive `finished`, not `locked`"
    );

    // 4. Create a lock surface for DP-1 -> receives initial configure (1920x1080) & focus.
    let lock_wl = lock_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_lock, ());
    let wl_out = lock_client.data.outputs[0].clone();
    let _lock_surface = lock.get_lock_surface(&lock_wl, &wl_out, &qh_lock, ());
    lock_client.roundtrip(&mut comp);

    assert_eq!(
        lock_client
            .data
            .lock_surface_configures
            .last()
            .map(|&(w, h, _)| (w, h)),
        Some((1920, 1080)),
        "lock surface must receive output logical dimensions"
    );

    let (_lock_pool, lock_buf) = lock_client.create_shm_buffer(1920, 1080);
    lock_wl.attach(Some(&lock_buf), 0, 0);
    lock_wl.damage_buffer(0, 0, 1920, 1080);
    lock_wl.commit();
    lock_client.roundtrip(&mut comp);

    assert_eq!(
        lock_client.data.keyboard_focus.as_ref(),
        Some(&lock_wl),
        "focused output's lock surface must receive keyboard focus"
    );

    // Pointer motion routes strictly to the lock surface, never to desktop/layer surfaces.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((100.0, 100.0)),
        InputTime::from_millis(10),
    );
    lock_client.roundtrip(&mut comp);
    overlay_client.roundtrip(&mut comp);
    assert_eq!(lock_client.data.pointer_focus.as_ref(), Some(&lock_wl));
    assert_eq!(overlay_client.data.pointer_focus, None);

    // Output resize while locked must reconfigure the lock surface.
    comp.update_output_geometry(dp1, (2560, 1440), 1.0, (0, 0));
    lock_client.roundtrip(&mut comp);
    assert_eq!(
        lock_client
            .data
            .lock_surface_configures
            .last()
            .map(|&(w, h, _)| (w, h)),
        Some((2560, 1440)),
        "lock surface must be reconfigured on output geometry change"
    );

    // 5. `unlock_and_destroy` cleanly restores desktop & layer focus.
    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
    overlay_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    assert!(!comp.state().is_session_locked());
    assert!(matches!(
        comp.state().session_lock,
        SessionLockState::Unlocked
    ));
    assert_eq!(
        overlay_client.data.keyboard_focus.as_ref(),
        Some(&ov_wl),
        "Overlay exclusive layer surface must regain focus after unlock"
    );
}

#[test]
fn session_lock_focus_falls_back_to_alive_lock_surface_when_focused_output_lacks_one() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let _dp2 = comp.add_output("DP-2", (1920, 1080), 1.0, (1920, 0));
    assert_eq!(
        comp.state().core.focused_monitor,
        Some(dp1),
        "DP-1 must be the focused monitor"
    );

    let mut app_client = TestClient::connect(&mut comp);
    let _app_win = app_client.create_mapped_toplevel(&mut comp, "app.terminal", "Terminal");

    let mut lock_client = TestClient::connect(&mut comp);
    let qh_lock = lock_client.queue.handle();
    let lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&qh_lock, ());
    lock_client.roundtrip(&mut comp);
    assert!(lock_client.data.lock_locked);
    assert_eq!(
        lock_client.data.outputs.len(),
        2,
        "lock client must see both outputs"
    );

    // Attach a lock surface ONLY on DP-2 (secondary output), leaving focused DP-1 without one.
    let lock_wl_dp2 = lock_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_lock, ());
    let wl_out_dp2 = lock_client.data.outputs[1].clone();
    let _lock_surface_dp2 = lock.get_lock_surface(&lock_wl_dp2, &wl_out_dp2, &qh_lock, ());
    lock_client.roundtrip(&mut comp);
    let (_pool2, buf2) = lock_client.create_shm_buffer(1920, 1080);
    lock_wl_dp2.attach(Some(&buf2), 0, 0);
    lock_wl_dp2.commit();
    lock_client.roundtrip(&mut comp);

    assert_eq!(
        lock_client.data.keyboard_focus.as_ref(),
        Some(&lock_wl_dp2),
        "reevaluate_focus must fall back to DP-2's alive lock surface when focused DP-1 lacks one"
    );

    // Typing a key must reach the fallback lock surface so the user can enter their password.
    lock_client.data.keyboard_keys.clear();
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::from(30u32 + 8), // KEY_A
        KeyState::Pressed,
        InputTime::from_millis(10),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::from(30u32 + 8),
        KeyState::Released,
        InputTime::from_millis(20),
    );
    lock_client.roundtrip(&mut comp);
    assert_eq!(
        lock_client.data.keyboard_keys,
        vec![
            (30, wl_keyboard::KeyState::Pressed),
            (30, wl_keyboard::KeyState::Released),
        ],
        "fallback lock surface must receive typed keystrokes"
    );

    // Once focused DP-1 attaches its own lock surface, focus prefers DP-1.
    let lock_wl_dp1 = lock_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_lock, ());
    let wl_out_dp1 = lock_client.data.outputs[0].clone();
    let lock_surface_dp1 = lock.get_lock_surface(&lock_wl_dp1, &wl_out_dp1, &qh_lock, ());
    lock_client.roundtrip(&mut comp);
    let (_pool1, buf1) = lock_client.create_shm_buffer(1920, 1080);
    lock_wl_dp1.attach(Some(&buf1), 0, 0);
    lock_wl_dp1.commit();
    lock_client.roundtrip(&mut comp);

    assert_eq!(
        lock_client.data.keyboard_focus.as_ref(),
        Some(&lock_wl_dp1),
        "focused output's lock surface must take priority once attached"
    );

    // Destroying DP-1's lock surface falls back to DP-2's live lock surface.
    lock_surface_dp1.destroy();
    lock_wl_dp1.destroy();
    lock_client.roundtrip(&mut comp);
    comp.state_mut().reevaluate_focus();
    lock_client.roundtrip(&mut comp);
    assert_eq!(
        lock_client.data.keyboard_focus.as_ref(),
        Some(&lock_wl_dp2),
        "focus must fall back to DP-2 when DP-1's lock surface is destroyed"
    );

    // `LockedClientDied` must still resolve keyboard focus to `None`.
    comp.state_mut().session_lock = SessionLockState::LockedClientDied;
    comp.state_mut().reevaluate_focus();
    lock_client.roundtrip(&mut comp);
    assert_eq!(
        lock_client.data.keyboard_focus, None,
        "LockedClientDied must keep keyboard focus None"
    );
    assert!(
        comp.state()
            .seat
            .get_keyboard()
            .expect("seat keyboard")
            .current_focus()
            .is_none(),
        "seat keyboard current_focus must be None under LockedClientDied"
    );
}

#[test]
fn session_lock_keybinds_pointer_grab_and_ipc_security() {
    let mut cfg = Config::default();
    let default_mode = cfg.modes.get_mut("default").unwrap();
    default_mode.binds.push(Keybind {
        chord: KeyChord {
            raw: "Mod4+w".to_string(),
            modifiers: vec![Modifier::Super],
            key: "w".to_string(),
        },
        action: ShellAction::Core(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        }),
        allow_when_locked: false,
        allow_when_inhibited: false,
        repeat: false,
    });
    default_mode.binds.push(Keybind {
        chord: KeyChord {
            raw: "XF86AudioRaiseVolume".to_string(),
            modifiers: vec![],
            key: "XF86AudioRaiseVolume".to_string(),
        },
        action: ShellAction::OutputDisable {
            name: "DP-1".to_string(),
        },
        allow_when_locked: true,
        allow_when_inhibited: false,
        repeat: false,
    });

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let sock_path = unique_temp_path("session-lock-ipc", "sock");
    let _ = fs::remove_file(&sock_path);
    comp.start_ipc(sock_path.clone())
        .expect("failed to start IPC server");
    let mut ipc_stream = UnixStream::connect(&sock_path).expect("failed to connect IPC client");
    comp.dispatch();

    // Map two tiled windows so we can start an active interactive pointer grab before locking.
    let mut app_client = TestClient::connect(&mut comp);
    let _w1 = app_client.create_mapped_toplevel(&mut comp, "app.one", "One");
    let _w2 = app_client.create_mapped_toplevel(&mut comp, "app.two", "Two");

    // Start a `Mod4 + left-drag` reposition grab on window 1.
    const KEY_LEFTMETA: u32 = 125 + 8;
    const KEY_W: u32 = 17 + 8;
    const KEY_VOLUMEUP: u32 = 115 + 8;

    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((300.0, 300.0)),
        InputTime::from_millis(1),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        InputTime::from_millis(2),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(3),
    );
    assert!(
        comp.state().pointer.grab.is_some(),
        "expected active pointer grab before locking"
    );

    // Lock the session -> active pointer grab MUST be cancelled immediately.
    let mut lock_client = TestClient::connect(&mut comp);
    let qh_lock = lock_client.queue.handle();
    let lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&qh_lock, ());
    lock_client.roundtrip(&mut comp);

    assert!(comp.state().is_session_locked());
    assert!(
        comp.state().pointer.grab.is_none(),
        "locking the session must cancel any active pointer grab"
    );

    // Normal keybind (`Mod4+w` -> FocusWorkspace "2") MUST be suppressed while locked.
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_W),
        KeyState::Pressed,
        InputTime::from_millis(4),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_W),
        KeyState::Released,
        InputTime::from_millis(5),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        InputTime::from_millis(6),
    );
    let active_ws_id = comp.state().core.active_or_fallback_workspace();
    assert_eq!(
        comp.state().core.workspaces[active_ws_id].name,
        "1",
        "non-allow-when-locked keybind must be suppressed while locked"
    );

    // `allow-when-locked=#true` keybind (`XF86AudioRaiseVolume`) MUST still execute while locked.
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_VOLUMEUP),
        KeyState::Pressed,
        InputTime::from_millis(7),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_VOLUMEUP),
        KeyState::Released,
        InputTime::from_millis(8),
    );
    assert_eq!(
        comp.state().output_enabled_overrides.get("DP-1"),
        Some(&false),
        "allow-when-locked keybind must still execute while locked"
    );

    // Mutating IPC requests MUST be rejected while locked.
    let template = comp.state().core.export_layout(Some("1")).unwrap();
    for mutating in [
        Request::Action(ShellAction::Core(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })),
        Request::Action(ShellAction::Core(CoreAction::Close { target: None })),
        Request::Action(ShellAction::ReloadConfig),
        Request::Action(ShellAction::Exit),
        Request::LayoutRestore {
            template,
            workspace: Some("2".to_string()),
            spawn: false,
            replace: true,
        },
    ] {
        let resp = ipc_roundtrip(&mut comp, &mut ipc_stream, &mutating);
        assert!(
            !resp.ok,
            "mutating IPC request {mutating:?} must be rejected while locked"
        );
        assert!(
            resp.error.as_deref().unwrap_or("").contains("locked"),
            "rejection error should mention locked state: {resp:?}"
        );
    }

    // Read-only `query` and `subscribe` MUST remain available while locked.
    let query_resp = ipc_roundtrip(
        &mut comp,
        &mut ipc_stream,
        &Request::Query(Query::Workspaces),
    );
    assert!(
        query_resp.ok,
        "read-only IPC query must succeed while locked"
    );
    let sub_resp = ipc_roundtrip(
        &mut comp,
        &mut ipc_stream,
        &Request::Subscribe(vec![EventKind::Workspace]),
    );
    assert!(sub_resp.ok, "IPC subscribe must succeed while locked");

    // Unlock -> mutating IPC works again.
    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
    assert!(!comp.state().is_session_locked());

    let mut ipc_stream_2 = UnixStream::connect(&sock_path).expect("failed to connect IPC client 2");
    comp.dispatch();
    let unlocked_resp = ipc_roundtrip(
        &mut comp,
        &mut ipc_stream_2,
        &Request::Action(ShellAction::Core(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })),
    );
    assert!(
        unlocked_resp.ok,
        "mutating IPC must succeed after unlock: {unlocked_resp:?}"
    );

    let _ = fs::remove_file(&sock_path);
}

#[test]
fn session_lock_client_crash_enters_locked_client_died_and_output_hotplug() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut app_client = TestClient::connect(&mut comp);
    let (app_wl, _xdg, _top, _dec, _fs, _pool, _buf) =
        app_client.create_mapped_toplevel(&mut comp, "app.code", "Code");
    assert_eq!(app_client.data.keyboard_focus.as_ref(), Some(&app_wl));

    // Lock the session and map a lock surface on DP-1.
    let mut lock_client = TestClient::connect(&mut comp);
    let qh = lock_client.queue.handle();
    let lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&qh, ());
    lock_client.roundtrip(&mut comp);
    assert!(lock_client.data.lock_locked);

    let lock_wl = lock_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let wl_out = lock_client.data.outputs[0].clone();
    let _lock_surface = lock.get_lock_surface(&lock_wl, &wl_out, &qh, ());
    lock_client.roundtrip(&mut comp);
    let (_lock_pool, lock_buf) = lock_client.create_shm_buffer(1920, 1080);
    lock_wl.attach(Some(&lock_buf), 0, 0);
    lock_wl.damage_buffer(0, 0, 1920, 1080);
    lock_wl.commit();
    lock_client.roundtrip(&mut comp);

    // Hotplug a new output while locked -> must stay locked with no lock surface on HDMI-A-1.
    let hdmi = comp.add_output("HDMI-A-1", (1280, 720), 1.0, (1920, 0));
    assert!(comp.state().is_session_locked());
    let hdmi_out = comp.state().outputs.get(&hdmi).unwrap();
    assert!(
        comp.state().lock_surface_for_output(hdmi_out).is_none(),
        "hotplugged output must have no lock surface until locker creates one"
    );

    // Abruptly crash/drop the lock client WITHOUT calling `unlock_and_destroy`.
    drop(lock);
    drop(lock_client);
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(5), || {
            comp.dispatch();
            matches!(
                comp.state().session_lock,
                SessionLockState::LockedClientDied
            )
        }),
        "crashing lock client must transition to LockedClientDied, got {:?}",
        comp.state().session_lock
    );
    app_client.roundtrip(&mut comp);
    assert!(
        comp.state().is_session_locked(),
        "LockedClientDied must keep session locked (never fall back to Unlocked)"
    );
    assert_eq!(
        app_client.data.keyboard_focus, None,
        "desktop window must NEVER regain keyboard focus in LockedClientDied"
    );

    // A fresh replacement locker can take over from `LockedClientDied` and cleanly unlock.
    let mut recovery_client = TestClient::connect(&mut comp);
    let qh2 = recovery_client.queue.handle();
    let recovery_lock = recovery_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&qh2, ());
    recovery_client.roundtrip(&mut comp);
    assert!(
        recovery_client.data.lock_locked,
        "replacement locker must be able to take over from LockedClientDied"
    );

    recovery_lock.unlock_and_destroy();
    recovery_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);

    assert!(!comp.state().is_session_locked());
    assert_eq!(
        app_client.data.keyboard_focus.as_ref(),
        Some(&app_wl),
        "desktop window focus must restore after clean unlock"
    );
}

#[test]
fn xdg_output_reports_exact_logical_geometry_at_fractional_and_integer_scales() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("eDP-1", (2256, 1504), 1.5, (0, 0));
    comp.add_output("DP-1", (3840, 2160), 2.0, (1504, 0));

    let mut client = TestClient::connect(&mut comp);
    assert!(client.data.globals.contains("zxdg_output_manager_v1"));
    assert_eq!(client.data.outputs.len(), 2);

    let qh = client.queue.handle();
    let mgr = client
        .data
        .xdg_output_manager
        .clone()
        .expect("zxdg_output_manager_v1 must be bound");
    let xdg_outs: Vec<ZxdgOutputV1> = client
        .data
        .outputs
        .iter()
        .map(|wl_out| mgr.get_xdg_output(wl_out, &qh, ()))
        .collect();
    client.roundtrip(&mut comp);

    let mut by_name = HashMap::new();
    for xdg_out in &xdg_outs {
        let info = client
            .data
            .xdg_outputs
            .get(&xdg_out.id().protocol_id())
            .expect("xdg_output info must be received");
        if let Some(ref name) = info.name {
            by_name.insert(name.clone(), info.clone());
        }
    }

    let edp = by_name.get("eDP-1").expect("eDP-1 xdg_output missing");
    assert_eq!(edp.logical_position, Some((0, 0)));
    assert_eq!(edp.logical_size, Some((1504, 1003)));

    let dp = by_name.get("DP-1").expect("DP-1 xdg_output missing");
    assert_eq!(dp.logical_position, Some((1504, 0)));
    assert_eq!(dp.logical_size, Some((1920, 1080)));
}

#[test]
fn wlr_data_control_clipboard_set_and_read_roundtrip() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut writer = TestClient::connect(&mut comp);
    let mut reader = TestClient::connect(&mut comp);
    assert!(writer.data.globals.contains("zwlr_data_control_manager_v1"));

    writer.data.data_control_payload = b"hello from leaf clipboard".to_vec();

    let qh_w = writer.queue.handle();
    let w_mgr = writer.data.data_control_manager.clone().unwrap();
    let w_seat = writer.data.seat.clone().unwrap();
    let w_dev = w_mgr.get_data_device(&w_seat, &qh_w, ());
    let w_src = w_mgr.create_data_source(&qh_w, ());
    w_src.offer("text/plain;charset=utf-8".to_string());
    w_dev.set_selection(Some(&w_src));

    let qh_r = reader.queue.handle();
    let r_mgr = reader.data.data_control_manager.clone().unwrap();
    let r_seat = reader.data.seat.clone().unwrap();
    let _r_dev = r_mgr.get_data_device(&r_seat, &qh_r, ());

    writer.roundtrip(&mut comp);
    reader.roundtrip(&mut comp);

    assert!(
        reader
            .data
            .data_control_offer_mimes
            .iter()
            .any(|m| m == "text/plain;charset=utf-8"),
        "reader must see offered MIME type, got {:?}",
        reader.data.data_control_offer_mimes
    );
    let offer = reader
        .data
        .data_control_offer
        .clone()
        .expect("reader must receive data_control selection offer");

    let (mut read_end, write_end) = UnixStream::pair().expect("UnixStream::pair failed");
    offer.receive("text/plain;charset=utf-8".to_string(), write_end.as_fd());
    drop(write_end);

    reader.roundtrip(&mut comp);
    writer.roundtrip(&mut comp);

    let mut received = String::new();
    read_end
        .read_to_string(&mut received)
        .expect("reading clipboard payload failed");
    assert_eq!(received, "hello from leaf clipboard");
}

#[test]
fn primary_selection_set_and_read_roundtrip() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client_a = TestClient::connect(&mut comp);
    let mut client_b = TestClient::connect(&mut comp);
    assert!(
        client_a
            .data
            .globals
            .contains("zwp_primary_selection_device_manager_v1")
    );

    client_a.data.primary_payload = b"middle-click payload".to_vec();

    // Map client A's window so client A has keyboard focus and can set primary selection.
    let (_sa, _xa, _ta, _da, _fa, _pa, _ba) =
        client_a.create_mapped_toplevel(&mut comp, "term-a", "A");
    let qh_a = client_a.queue.handle();
    let a_mgr = client_a.data.primary_selection_manager.clone().unwrap();
    let a_seat = client_a.data.seat.clone().unwrap();
    let a_dev = a_mgr.get_device(&a_seat, &qh_a, ());
    let a_src = a_mgr.create_source(&qh_a, ());
    a_src.offer("text/plain".to_string());
    a_dev.set_selection(Some(&a_src), 0);
    client_a.roundtrip(&mut comp);

    // Bind primary selection device on client B, then map client B's window so focus moves to B.
    let qh_b = client_b.queue.handle();
    let b_mgr = client_b.data.primary_selection_manager.clone().unwrap();
    let b_seat = client_b.data.seat.clone().unwrap();
    let _b_dev = b_mgr.get_device(&b_seat, &qh_b, ());
    client_b.roundtrip(&mut comp);

    let (_sb, _xb, _tb, _db, _fb, _pb, _bb) =
        client_b.create_mapped_toplevel(&mut comp, "term-b", "B");
    client_b.roundtrip(&mut comp);

    assert!(
        client_b
            .data
            .primary_offer_mimes
            .iter()
            .any(|m| m == "text/plain"),
        "client B must receive primary selection MIME type on focus, got {:?}",
        client_b.data.primary_offer_mimes
    );
    let offer = client_b
        .data
        .primary_offer
        .clone()
        .expect("client B must receive primary selection offer");

    let (mut read_end, write_end) = UnixStream::pair().expect("UnixStream::pair failed");
    offer.receive("text/plain".to_string(), write_end.as_fd());
    drop(write_end);

    client_b.roundtrip(&mut comp);
    client_a.roundtrip(&mut comp);

    let mut received = String::new();
    read_end
        .read_to_string(&mut received)
        .expect("reading primary selection payload failed");
    assert_eq!(received, "middle-click payload");
}

#[test]
fn idle_notifier_idled_resumed_and_idle_inhibit_suppression() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    assert!(client.data.globals.contains("ext_idle_notifier_v1"));
    assert!(client.data.globals.contains("zwp_idle_inhibit_manager_v1"));

    let (win_wl, _x, _t, _d, _f, _p, _b) =
        client.create_mapped_toplevel(&mut comp, "mpv", "video player");

    let qh = client.queue.handle();
    let notifier = client.data.idle_notifier.clone().unwrap();
    let seat = client.data.seat.clone().unwrap();
    let _notif = notifier.get_idle_notification(150, &seat, &qh, ());
    client.roundtrip(&mut comp);

    // Poll past the 150ms idle timeout until `idled` arrives (bounded deadline).
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            client.roundtrip(&mut comp);
            !client.data.idle_events.is_empty()
        }),
        "timed out waiting for idle notification to fire idled"
    );
    assert_eq!(
        client.data.idle_events,
        vec!["idled"],
        "idle notification must fire idled after timeout"
    );

    // Synthetic pointer activity -> expect `resumed`.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((100.0, 100.0)),
        InputTime::from_millis(10),
    );
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.idle_events,
        vec!["idled", "resumed"],
        "input activity must fire resumed"
    );

    // Create an idle inhibitor on the visible window surface.
    let inhibit_mgr = client.data.idle_inhibit_manager.clone().unwrap();
    let inhibitor = inhibit_mgr.create_inhibitor(&win_wl, &qh, ());
    client.roundtrip(&mut comp);

    // Wait past the 150ms timeout -> must remain suppressed (no new `idled`).
    thread::sleep(Duration::from_millis(220));
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.idle_events,
        vec!["idled", "resumed"],
        "visible idle inhibitor must suppress idled transitions"
    );

    // Destroy inhibitor -> idle timer restarts and fires `idled` after timeout.
    inhibitor.destroy();
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            client.roundtrip(&mut comp);
            client.data.idle_events.len() >= 3
        }),
        "timed out waiting for idled after destroying idle inhibitor"
    );
    assert_eq!(
        client.data.idle_events,
        vec!["idled", "resumed", "idled"],
        "destroying idle inhibitor must allow idled transitions again"
    );
}

#[test]
fn xdg_activation_focuses_target_window_and_respects_session_lock() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client_a = TestClient::connect(&mut comp);
    let mut client_b = TestClient::connect(&mut comp);
    assert!(client_a.data.globals.contains("xdg_activation_v1"));

    let (win1_wl, _x1, _t1, _d1, _f1, _p1, _b1) =
        client_a.create_mapped_toplevel(&mut comp, "app-1", "First");
    let (win2_wl, _x2, _t2, _d2, _f2, _p2, _b2) =
        client_b.create_mapped_toplevel(&mut comp, "app-2", "Second");
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    // Window 2 is currently focused.
    assert_eq!(client_b.data.keyboard_focus.as_ref(), Some(&win2_wl));
    assert_eq!(client_a.data.keyboard_focus, None);

    // Client B requests an activation token and hands it to Client A to activate Window 1.
    let qh_b = client_b.queue.handle();
    let act_b = client_b.data.xdg_activation.clone().unwrap();
    let tok_obj = act_b.get_activation_token(&qh_b, ());
    tok_obj.set_surface(&win2_wl);
    tok_obj.commit();
    client_b.roundtrip(&mut comp);
    let token = client_b
        .data
        .activation_tokens
        .pop()
        .expect("xdg_activation_token_v1 must emit done(token)");

    let act_a = client_a.data.xdg_activation.clone().unwrap();
    act_a.activate(token, &win1_wl);
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    assert_eq!(
        client_a.data.keyboard_focus.as_ref(),
        Some(&win1_wl),
        "xdg_activation_v1 must focus the target window"
    );
    assert_eq!(client_b.data.keyboard_focus, None);

    // Lock the session and verify xdg_activation_v1 cannot steal focus while locked.
    let mut lock_client = TestClient::connect(&mut comp);
    let qh_l = lock_client.queue.handle();
    let lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&qh_l, ());
    lock_client.roundtrip(&mut comp);
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());
    assert_eq!(client_a.data.keyboard_focus, None);

    let tok_obj2 = act_b.get_activation_token(&qh_b, ());
    tok_obj2.commit();
    client_b.roundtrip(&mut comp);
    let token2 = client_b
        .data
        .activation_tokens
        .pop()
        .expect("second activation token must be emitted");
    act_b.activate(token2, &win2_wl);
    client_b.roundtrip(&mut comp);

    assert_eq!(
        client_b.data.keyboard_focus, None,
        "xdg_activation_v1 must not focus desktop windows while session is locked"
    );

    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _proxy: &ExtWorkspaceManagerV1,
        event: ext_workspace_manager_v1::Event,
        _: &(),
        _: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            ext_workspace_manager_v1::Event::WorkspaceGroup { workspace_group } => {
                state.ext_workspace_groups.push(workspace_group);
            }
            ext_workspace_manager_v1::Event::Workspace { workspace } => {
                let id = workspace.id().protocol_id();
                state.ext_workspaces.insert(
                    id,
                    (workspace, String::new(), ExtWorkspaceState::empty(), false),
                );
            }
            ext_workspace_manager_v1::Event::Done => {
                state.ext_workspace_done_count += 1;
            }
            _ => {}
        }
    }

    event_created_child!(ClientData, ExtWorkspaceManagerV1, [
        ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ExtWorkspaceGroupHandleV1, ()),
        ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ExtWorkspaceHandleV1, ()),
    ]);
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        proxy: &ExtWorkspaceGroupHandleV1,
        event: ext_workspace_group_handle_v1::Event,
        _: &(),
        _: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let gid = proxy.id().protocol_id();
        match event {
            ext_workspace_group_handle_v1::Event::OutputEnter { .. } => {
                state.ext_workspace_group_outputs += 1;
            }
            ext_workspace_group_handle_v1::Event::OutputLeave { .. } => {
                state.ext_workspace_group_outputs =
                    state.ext_workspace_group_outputs.saturating_sub(1);
            }
            ext_workspace_group_handle_v1::Event::WorkspaceEnter { workspace } => {
                state
                    .ext_workspace_group_members
                    .entry(gid)
                    .or_default()
                    .push(workspace.id().protocol_id());
            }
            ext_workspace_group_handle_v1::Event::WorkspaceLeave { workspace } => {
                let wid = workspace.id().protocol_id();
                if let Some(members) = state.ext_workspace_group_members.get_mut(&gid) {
                    members.retain(|&id| id != wid);
                }
            }
            ext_workspace_group_handle_v1::Event::Removed => {
                state.ext_workspace_group_removed.insert(gid);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        proxy: &ExtWorkspaceHandleV1,
        event: ext_workspace_handle_v1::Event,
        _: &(),
        _: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let id = proxy.id().protocol_id();
        let entry = state.ext_workspaces.entry(id).or_insert_with(|| {
            (
                proxy.clone(),
                String::new(),
                ExtWorkspaceState::empty(),
                false,
            )
        });
        match event {
            ext_workspace_handle_v1::Event::Id { id: ws_id } => {
                state.ext_workspace_ids.insert(id, ws_id);
            }
            ext_workspace_handle_v1::Event::Name { name } => {
                entry.1 = name;
            }
            ext_workspace_handle_v1::Event::State {
                state: WEnum::Value(bits),
            } => {
                entry.2 = bits;
            }
            ext_workspace_handle_v1::Event::Removed => {
                entry.3 = true;
            }
            _ => {}
        }
    }
}

delegate_noop!(ClientData: ignore ZwpPointerConstraintsV1);
delegate_noop!(ClientData: ignore WpPointerWarpV1);

impl Dispatch<ZwpConfinedPointerV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, zwp_confined_pointer_v1::Event::Confined) {
            state.pointer_confined_count += 1;
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, zwp_locked_pointer_v1::Event::Locked) {
            state.pointer_locked_count += 1;
        }
    }
}

#[test]
fn layer_shell_opposite_edge_anchor_with_nonzero_size_centers_at_fractional_scale() {
    let mut comp = HeadlessCompositor::new(Config::default());
    // Laptop eDP-1: 2256x1504 @ 1.5x => logical 1504x1003.
    let edp = comp.add_output("eDP-1", (2256, 1504), 1.5, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let qh = client.queue.handle();
    let wl_surface = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let layer_surface = client.data.layer_shell.as_ref().unwrap().get_layer_surface(
        &wl_surface,
        None,
        ClientLayer::Overlay,
        "launcher".to_string(),
        &qh,
        (),
    );

    // Exact `tofi` sequence: anchor = TOP|BOTTOM|LEFT|RIGHT, exclusive_zone = -1, size = 320x480.
    layer_surface.set_anchor(
        LayerAnchor::Top | LayerAnchor::Bottom | LayerAnchor::Left | LayerAnchor::Right,
    );
    layer_surface.set_exclusive_zone(-1);
    layer_surface.set_size(320, 480);
    layer_surface.set_keyboard_interactivity(ClientKeyboardInteractivity::Exclusive);
    wl_surface.commit();
    client.roundtrip(&mut comp);

    assert_eq!(
        client.data.layer_configures.len(),
        1,
        "tofi layer surface should receive a single initial configure"
    );
    let (cfg_w, cfg_h, _serial) = client.data.layer_configures[0];
    assert_eq!(
        (cfg_w, cfg_h),
        (320, 480),
        "non-zero requested size anchored to opposite edges must NOT be stretched to full output"
    );

    // Attach a 320x480 buffer (TestClient already auto-acked the configure).
    let (_pool, buf) = client.create_shm_buffer(320, 480);
    wl_surface.attach(Some(&buf), 0, 0);
    wl_surface.commit();
    client.roundtrip(&mut comp);

    // Verify centered output-local placement on the 1504x1003 logical output via Smithay's LayerMap.
    let output = comp.state().outputs.get(&edp).unwrap().clone();
    let map = smithay::desktop::layer_map_for_output(&output);
    let layer = map.layers().next().expect("layer must be mapped");
    let geo = map
        .layer_geometry(layer)
        .expect("arranged layer geometry must be recorded");
    assert_eq!(geo.size.w, 320);
    assert_eq!(geo.size.h, 480);
    assert_eq!(geo.loc.x, (1504 - 320) / 2);
    assert_eq!(geo.loc.y, (1003 - 480) / 2);
}

#[test]
fn ext_workspace_v1_advertises_workspaces_and_handles_activate() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let _dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Create workspace 1 with a window, then switch to workspace 2 so both 1 (occupied)
    // and 2 (focused) are advertised.
    let mut app_client = TestClient::connect(&mut comp);
    let _win = app_client.create_mapped_toplevel(&mut comp, "app-ws1", "WS1 App");

    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();

    // Connect a bar client (like Waybar) binding `ext_workspace_manager_v1`.
    let mut bar = TestClient::connect(&mut comp);
    bar.roundtrip(&mut comp);

    assert!(bar.data.ext_workspace_manager.is_some());
    assert_eq!(bar.data.ext_workspace_groups.len(), 1);
    assert_eq!(bar.data.ext_workspace_group_outputs, 1);
    assert!(bar.data.ext_workspace_done_count >= 1);

    let live_ws: HashMap<String, ExtWorkspaceState> = bar
        .data
        .ext_workspaces
        .values()
        .filter(|(_, _, _, removed)| !removed)
        .map(|(_, name, st, _)| (name.clone(), *st))
        .collect();
    assert_eq!(live_ws.get("1"), Some(&ExtWorkspaceState::empty()));
    assert_eq!(live_ws.get("2"), Some(&ExtWorkspaceState::Active));

    // Click workspace "1" in the bar (`activate` + `commit`) -> switches active workspace to "1".
    let ws1_handle = bar
        .data
        .ext_workspaces
        .values()
        .find(|(_, name, _, removed)| !removed && name == "1")
        .map(|(h, _, _, _)| h.clone())
        .expect("workspace 1 handle must exist");
    ws1_handle.activate();
    bar.data.ext_workspace_manager.as_ref().unwrap().commit();
    bar.roundtrip(&mut comp);

    let live_ws_after: HashMap<String, ExtWorkspaceState> = bar
        .data
        .ext_workspaces
        .values()
        .filter(|(_, _, _, removed)| !removed)
        .map(|(_, name, st, _)| (name.clone(), *st))
        .collect();
    assert_eq!(live_ws_after.get("1"), Some(&ExtWorkspaceState::Active));
    // Workspace 2 was empty and is no longer viewed, so it is pruned from the bar.
    assert!(!live_ws_after.contains_key("2"));
}

#[derive(Debug, Clone, Default)]
struct TrackedWlrMode {
    width: i32,
    height: i32,
    refresh: i32,
    preferred: bool,
}

#[derive(Debug, Clone, Default)]
struct TrackedWlrHead {
    name: String,
    description: String,
    make: Option<String>,
    model: Option<String>,
    enabled: bool,
    current_mode: Option<wayland_client::backend::ObjectId>,
    position: Option<(i32, i32)>,
    scale: Option<f64>,
    transform: Option<wayland_client::protocol::wl_output::Transform>,
    adaptive_sync: Option<ClientAdaptiveSyncState>,
    adaptive_sync_events: Vec<ClientAdaptiveSyncState>,
    modes: Vec<(ZwlrOutputModeV1, TrackedWlrMode)>,
    finished: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigOutcome {
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Default)]
struct TrackedXdgOutput {
    name: String,
    logical_pos: (i32, i32),
    logical_size: (i32, i32),
}

#[derive(Default)]
struct OutputMgmtClientData {
    wlr_manager_max_version: Option<u32>,
    wlr_output_manager: Option<ZwlrOutputManagerV1>,
    wlr_power_manager: Option<ZwlrOutputPowerManagerV1>,
    xdg_output_manager: Option<ZxdgOutputManagerV1>,
    wl_outputs: Vec<WlOutput>,
    xdg_outputs: HashMap<wayland_client::backend::ObjectId, TrackedXdgOutput>,
    heads: HashMap<wayland_client::backend::ObjectId, (ZwlrOutputHeadV1, TrackedWlrHead)>,
    mode_to_head: HashMap<wayland_client::backend::ObjectId, wayland_client::backend::ObjectId>,
    last_serial: Option<u32>,
    done_count: usize,
    config_outcomes: Vec<ConfigOutcome>,
    power_modes: Vec<ClientPowerMode>,
    power_failed_count: usize,
}

impl Dispatch<WlRegistry, ()> for OutputMgmtClientData {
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
                "zwlr_output_manager_v1" => {
                    let max_ver = state.wlr_manager_max_version.unwrap_or(4);
                    state.wlr_output_manager =
                        Some(registry.bind(name, version.min(max_ver), qh, ()));
                }
                "zwlr_output_power_manager_v1" => {
                    state.wlr_power_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zxdg_output_manager_v1" => {
                    state.xdg_output_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wl_output" => {
                    let out: WlOutput = registry.bind(name, version.min(4), qh, ());
                    state.wl_outputs.push(out);
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(OutputMgmtClientData: ignore WlOutput);
delegate_noop!(OutputMgmtClientData: ignore ZxdgOutputManagerV1);
delegate_noop!(OutputMgmtClientData: ignore ZwlrOutputConfigurationHeadV1);
delegate_noop!(OutputMgmtClientData: ignore ZwlrOutputPowerManagerV1);

impl Dispatch<ZxdgOutputV1, ()> for OutputMgmtClientData {
    fn event(
        state: &mut Self,
        proxy: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let entry = state.xdg_outputs.entry(proxy.id()).or_default();
        match event {
            zxdg_output_v1::Event::Name { name } => entry.name = name,
            zxdg_output_v1::Event::LogicalPosition { x, y } => entry.logical_pos = (x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                entry.logical_size = (width, height);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for OutputMgmtClientData {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => {
                state
                    .heads
                    .insert(head.id(), (head, TrackedWlrHead::default()));
            }
            zwlr_output_manager_v1::Event::Done { serial } => {
                state.last_serial = Some(serial);
                state.done_count += 1;
            }
            _ => {}
        }
    }

    event_created_child!(OutputMgmtClientData, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for OutputMgmtClientData {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((_, head)) = state.heads.get_mut(&proxy.id()) else {
            return;
        };
        match event {
            zwlr_output_head_v1::Event::Name { name } => head.name = name,
            zwlr_output_head_v1::Event::Description { description } => {
                head.description = description;
            }
            zwlr_output_head_v1::Event::Make { make } => head.make = Some(make),
            zwlr_output_head_v1::Event::Model { model } => head.model = Some(model),
            zwlr_output_head_v1::Event::Enabled { enabled } => head.enabled = enabled != 0,
            zwlr_output_head_v1::Event::CurrentMode { mode } => head.current_mode = Some(mode.id()),
            zwlr_output_head_v1::Event::Position { x, y } => head.position = Some((x, y)),
            zwlr_output_head_v1::Event::Scale { scale } => head.scale = Some(scale),
            zwlr_output_head_v1::Event::Transform {
                transform: WEnum::Value(t),
            } => {
                head.transform = Some(t);
            }
            zwlr_output_head_v1::Event::AdaptiveSync {
                state: WEnum::Value(sync_state),
            } => {
                head.adaptive_sync = Some(sync_state);
                head.adaptive_sync_events.push(sync_state);
            }
            zwlr_output_head_v1::Event::Mode { mode } => {
                let mode_id = mode.id();
                head.modes.push((mode, TrackedWlrMode::default()));
                state.mode_to_head.insert(mode_id, proxy.id());
            }
            zwlr_output_head_v1::Event::Finished => head.finished = true,
            _ => {}
        }
    }

    event_created_child!(OutputMgmtClientData, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for OutputMgmtClientData {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(head_id) = state.mode_to_head.get(&proxy.id()).cloned() else {
            return;
        };
        let Some((_, head)) = state.heads.get_mut(&head_id) else {
            return;
        };
        let Some((_, mode)) = head.modes.iter_mut().find(|(m, _)| m.id() == proxy.id()) else {
            return;
        };
        match event {
            zwlr_output_mode_v1::Event::Size { width, height } => {
                mode.width = width;
                mode.height = height;
            }
            zwlr_output_mode_v1::Event::Refresh { refresh } => mode.refresh = refresh,
            zwlr_output_mode_v1::Event::Preferred => mode.preferred = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for OutputMgmtClientData {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_configuration_v1::Event::Succeeded => {
                state.config_outcomes.push(ConfigOutcome::Succeeded);
            }
            zwlr_output_configuration_v1::Event::Failed => {
                state.config_outcomes.push(ConfigOutcome::Failed);
            }
            zwlr_output_configuration_v1::Event::Cancelled => {
                state.config_outcomes.push(ConfigOutcome::Cancelled);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, ()> for OutputMgmtClientData {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_power_v1::Event::Mode {
                mode: WEnum::Value(m),
            } => {
                state.power_modes.push(m);
            }
            zwlr_output_power_v1::Event::Failed => state.power_failed_count += 1,
            _ => {}
        }
    }
}

fn pump_output_mgmt(
    comp: &mut HeadlessCompositor,
    conn: &Connection,
    queue: &mut EventQueue<OutputMgmtClientData>,
    data: &mut OutputMgmtClientData,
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

#[test]
fn wlr_output_manager_advertises_heads_rejects_invalid_and_applies_live_config() {
    use leaf::backend::output_config::ConnectorMode;
    use leaf::handlers::output_management;
    use wayland_client::protocol::wl_output::Transform as ClientTransform;

    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (3840, 2160), 2.0, (0, 0));
    let _edp1 = comp.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));

    // Advertise a second mode on DP-1 so we can switch modes via `zwlr_output_manager_v1`.
    output_management::set_head_modes(
        comp.state_mut(),
        "DP-1",
        vec![
            ConnectorMode {
                width: 3840,
                height: 2160,
                refresh_mhz: 60_000,
                preferred: true,
            },
            ConnectorMode {
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
                preferred: false,
            },
        ],
    );

    let stream = comp.connect_client().unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue = conn.new_event_queue::<OutputMgmtClientData>();
    let qh = queue.handle();
    let mut data = OutputMgmtClientData::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);

    let manager = data
        .wlr_output_manager
        .clone()
        .expect("zwlr_output_manager_v1 must be advertised");
    let xdg_mgr = data
        .xdg_output_manager
        .clone()
        .expect("zxdg_output_manager_v1 must be advertised");
    let mut xdg_handles = Vec::new();
    for out in &data.wl_outputs {
        xdg_handles.push(xdg_mgr.get_xdg_output(out, &qh, ()));
    }
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);

    let serial1 = data.last_serial.expect("done serial must be received");
    assert_eq!(data.heads.len(), 2);

    let (dp1_head_proxy, dp1_head) = data
        .heads
        .values()
        .find(|(_, h)| h.name == "DP-1")
        .cloned()
        .expect("DP-1 head must be advertised");
    let (edp1_head_proxy, edp1_head) = data
        .heads
        .values()
        .find(|(_, h)| h.name == "eDP-1")
        .cloned()
        .expect("eDP-1 head must be advertised");

    assert!(dp1_head.enabled);
    assert_eq!(dp1_head.position, Some((0, 0)));
    assert_eq!(dp1_head.scale, Some(2.0));
    assert_eq!(dp1_head.modes.len(), 2);
    assert!(edp1_head.enabled);
    assert_eq!(edp1_head.position, Some((1920, 0)));

    // 1. `test` with an unsupported custom mode must return `failed` and leave live state untouched.
    let bad_cfg = manager.create_configuration(serial1, &qh, ());
    let bad_dp1 = bad_cfg.enable_head(&dp1_head_proxy, &qh, ());
    bad_dp1.set_custom_mode(9999, 9999, 60_000);
    bad_cfg.disable_head(&edp1_head_proxy);
    bad_cfg.test();
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(data.config_outcomes, vec![ConfigOutcome::Failed]);
    assert_eq!(comp.state().core.monitors.len(), 2);
    assert_eq!(comp.state().core.monitors[dp1].geometry.width, 1920);
    assert_eq!(comp.state().core.monitors[dp1].geometry.height, 1080);

    // 2. `test` and `apply` with a stale serial must return `cancelled`.
    let stale_cfg = manager.create_configuration(serial1.wrapping_sub(1), &qh, ());
    let _ = stale_cfg.enable_head(&dp1_head_proxy, &qh, ());
    stale_cfg.disable_head(&edp1_head_proxy);
    stale_cfg.test();
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);

    let stale_apply = manager.create_configuration(serial1.wrapping_sub(1), &qh, ());
    let _ = stale_apply.enable_head(&dp1_head_proxy, &qh, ());
    stale_apply.disable_head(&edp1_head_proxy);
    stale_apply.apply();
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.config_outcomes,
        vec![
            ConfigOutcome::Failed,
            ConfigOutcome::Cancelled,
            ConfigOutcome::Cancelled
        ]
    );

    // 2b. Valid `test` dry-run succeeds without mutating live outputs or advancing serial.
    let mode_1440p = dp1_head
        .modes
        .iter()
        .find(|(_, m)| m.width == 2560 && m.height == 1440 && m.refresh == 144_000)
        .map(|(proxy, _)| proxy.clone())
        .expect("1440p mode must be advertised on DP-1");

    let dry_run_cfg = manager.create_configuration(serial1, &qh, ());
    let dry_dp1 = dry_run_cfg.enable_head(&dp1_head_proxy, &qh, ());
    dry_dp1.set_mode(&mode_1440p);
    dry_dp1.set_position(100, 50);
    dry_run_cfg.disable_head(&edp1_head_proxy);
    dry_run_cfg.test();
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.config_outcomes.last(),
        Some(&ConfigOutcome::Succeeded),
        "valid test_configuration dry-run must succeed"
    );
    assert_eq!(
        data.last_serial,
        Some(serial1),
        "test_configuration dry-run must not advance output configuration serial"
    );
    assert_eq!(
        comp.state().core.monitors.len(),
        2,
        "test_configuration dry-run must not mutate live outputs"
    );
    assert_eq!(comp.state().core.monitors[dp1].geometry.width, 1920);
    assert_eq!(comp.state().core.monitors[dp1].geometry.height, 1080);

    // 3. `apply` switching DP-1 to 2560x1440@144Hz, scale=1.0, Rot90, pos=(100, 50) and disabling eDP-1.
    let apply_cfg = manager.create_configuration(serial1, &qh, ());
    let cfg_dp1 = apply_cfg.enable_head(&dp1_head_proxy, &qh, ());
    cfg_dp1.set_mode(&mode_1440p);
    cfg_dp1.set_scale(1.0);
    cfg_dp1.set_transform(ClientTransform::_90);
    cfg_dp1.set_position(100, 50);
    apply_cfg.disable_head(&edp1_head_proxy);
    apply_cfg.apply();
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);

    assert_eq!(
        data.config_outcomes,
        vec![
            ConfigOutcome::Failed,
            ConfigOutcome::Cancelled,
            ConfigOutcome::Cancelled,
            ConfigOutcome::Succeeded,
            ConfigOutcome::Succeeded
        ]
    );
    let serial2 = data.last_serial.unwrap();
    assert!(serial2 > serial1);

    // Live `leaf-core` state updated: only DP-1 enabled, rotated 90° => 1440x2560 at (100, 50).
    assert_eq!(comp.state().core.monitors.len(), 1);
    let dp1_geo = comp.state().core.monitors[dp1].geometry;
    assert_eq!(
        (dp1_geo.x, dp1_geo.y, dp1_geo.width, dp1_geo.height),
        (100, 50, 1440, 2560)
    );

    // `zxdg_output_v1` reflects the updated logical position and rotated logical size.
    let xdg_dp1 = data
        .xdg_outputs
        .values()
        .find(|o| o.name == "DP-1")
        .expect("zxdg_output_v1 for DP-1 must exist");
    assert_eq!(xdg_dp1.logical_pos, (100, 50));
    assert_eq!(xdg_dp1.logical_size, (1440, 2560));

    // `zwlr_output_head_v1` reflects eDP-1 disabled while keeping the head alive for re-enabling.
    let edp1_after = &data.heads[&edp1_head_proxy.id()].1;
    assert!(!edp1_after.enabled);
    assert!(!edp1_after.finished);

    // 4. `apply` re-enabling eDP-1 at (1540, 0) with scale 1.5.
    let reenable_cfg = manager.create_configuration(serial2, &qh, ());
    let _ = reenable_cfg.enable_head(&dp1_head_proxy, &qh, ());
    let cfg_edp1 = reenable_cfg.enable_head(&edp1_head_proxy, &qh, ());
    cfg_edp1.set_position(1540, 0);
    cfg_edp1.set_scale(1.5);
    reenable_cfg.apply();
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);

    assert_eq!(data.config_outcomes.last(), Some(&ConfigOutcome::Succeeded));
    assert_eq!(comp.state().core.monitors.len(), 2);
    assert!(data.heads[&edp1_head_proxy.id()].1.enabled);
    assert_eq!(
        data.heads[&edp1_head_proxy.id()].1.position,
        Some((1540, 0))
    );
    drop(xdg_handles);
}

#[test]
fn wlr_output_manager_adaptive_sync_vrr_lifecycle_and_version_gating() {
    use leaf::handlers::output_management;
    use leaf_config::{OutputConfig, VrrMode};

    let mut cfg = Config::default();
    let mut dp1_cfg = OutputConfig::new_port("DP-1".into());
    dp1_cfg.vrr = VrrMode::OnDemand;
    cfg.outputs.push(dp1_cfg);

    let mut comp = HeadlessCompositor::new(cfg);
    let _dp1 = comp.add_output("DP-1", (2560, 1440), 1.0, (0, 0));
    let _edp1 = comp.add_output("eDP-1", (1920, 1080), 1.0, (2560, 0));

    // DP-1 is VRR-capable (with config.kdl `vrr "on-demand"` -> advertises Enabled);
    // eDP-1 remains `!vrr_capable` (-> advertises Disabled).
    output_management::set_head_vrr_capable(comp.state_mut(), "DP-1", true);

    // Connect a v4 client.
    let stream_v4 = comp.connect_client().unwrap();
    let conn_v4 = Connection::from_socket(stream_v4).unwrap();
    let mut queue_v4 = conn_v4.new_event_queue::<OutputMgmtClientData>();
    let qh_v4 = queue_v4.handle();
    let mut data_v4 = OutputMgmtClientData::default();
    let _reg_v4 = conn_v4.display().get_registry(&qh_v4, ());
    pump_output_mgmt(&mut comp, &conn_v4, &mut queue_v4, &mut data_v4);

    // Connect a v3 client to verify protocol version gating (v3 must never receive adaptive_sync).
    let stream_v3 = comp.connect_client().unwrap();
    let conn_v3 = Connection::from_socket(stream_v3).unwrap();
    let mut queue_v3 = conn_v3.new_event_queue::<OutputMgmtClientData>();
    let qh_v3 = queue_v3.handle();
    let mut data_v3 = OutputMgmtClientData {
        wlr_manager_max_version: Some(3),
        ..OutputMgmtClientData::default()
    };
    let _reg_v3 = conn_v3.display().get_registry(&qh_v3, ());
    pump_output_mgmt(&mut comp, &conn_v3, &mut queue_v3, &mut data_v3);

    let manager_v4 = data_v4
        .wlr_output_manager
        .clone()
        .expect("zwlr_output_manager_v1 v4 must be advertised");
    let serial1 = data_v4.last_serial.expect("v4 done serial must arrive");

    let (dp1_proxy, dp1_head) = data_v4
        .heads
        .values()
        .find(|(_, h)| h.name == "DP-1")
        .cloned()
        .expect("DP-1 head must be advertised");
    let (edp1_proxy, edp1_head) = data_v4
        .heads
        .values()
        .find(|(_, h)| h.name == "eDP-1")
        .cloned()
        .expect("eDP-1 head must be advertised");

    // 1. Initial v4 advertisement reflects `VrrMode::OnDemand` + `vrr_capable` -> Enabled on DP-1,
    //    Disabled on `!vrr_capable` eDP-1.
    assert_eq!(
        dp1_head.adaptive_sync,
        Some(ClientAdaptiveSyncState::Enabled)
    );
    assert_eq!(
        dp1_head.adaptive_sync_events,
        vec![ClientAdaptiveSyncState::Enabled]
    );
    assert_eq!(
        edp1_head.adaptive_sync,
        Some(ClientAdaptiveSyncState::Disabled)
    );

    // v3 client must not receive any `adaptive_sync` events.
    for (_, h) in data_v3.heads.values() {
        assert_eq!(h.adaptive_sync, None);
        assert!(h.adaptive_sync_events.is_empty());
    }

    // 2. Omitting `set_adaptive_sync` preserves `config.kdl`'s `vrr "on-demand"` (does not clobber).
    let keep_cfg = manager_v4.create_configuration(serial1, &qh_v4, ());
    let cfg_dp1 = keep_cfg.enable_head(&dp1_proxy, &qh_v4, ());
    cfg_dp1.set_position(10, 20);
    let _ = keep_cfg.enable_head(&edp1_proxy, &qh_v4, ());
    keep_cfg.apply();
    pump_output_mgmt(&mut comp, &conn_v4, &mut queue_v4, &mut data_v4);
    assert_eq!(
        data_v4.config_outcomes.last(),
        Some(&ConfigOutcome::Succeeded)
    );
    assert_eq!(
        comp.state().wlr_output_overrides["DP-1"].vrr,
        None,
        "omitting adaptive_sync must preserve config.kdl VrrMode instead of overwriting"
    );
    assert_eq!(
        data_v4.heads[&dp1_proxy.id()].1.adaptive_sync,
        Some(ClientAdaptiveSyncState::Enabled)
    );
    let serial2 = data_v4.last_serial.unwrap();

    // 3. Requesting `adaptive_sync = Enabled` on `!vrr_capable` head (`eDP-1`) must fail.
    let bad_vrr_cfg = manager_v4.create_configuration(serial2, &qh_v4, ());
    let _ = bad_vrr_cfg.enable_head(&dp1_proxy, &qh_v4, ());
    let bad_edp1 = bad_vrr_cfg.enable_head(&edp1_proxy, &qh_v4, ());
    bad_edp1.set_adaptive_sync(ClientAdaptiveSyncState::Enabled);
    bad_vrr_cfg.apply();
    pump_output_mgmt(&mut comp, &conn_v4, &mut queue_v4, &mut data_v4);
    assert_eq!(data_v4.config_outcomes.last(), Some(&ConfigOutcome::Failed));

    // 4. Toggling `adaptive_sync = Disabled` on already-enabled `DP-1` emits live diff event.
    let disable_vrr_cfg = manager_v4.create_configuration(serial2, &qh_v4, ());
    let cfg_dp1 = disable_vrr_cfg.enable_head(&dp1_proxy, &qh_v4, ());
    cfg_dp1.set_adaptive_sync(ClientAdaptiveSyncState::Disabled);
    let _ = disable_vrr_cfg.enable_head(&edp1_proxy, &qh_v4, ());
    disable_vrr_cfg.apply();
    pump_output_mgmt(&mut comp, &conn_v4, &mut queue_v4, &mut data_v4);
    pump_output_mgmt(&mut comp, &conn_v3, &mut queue_v3, &mut data_v3);
    assert_eq!(
        data_v4.config_outcomes.last(),
        Some(&ConfigOutcome::Succeeded)
    );
    assert_eq!(
        comp.state().wlr_output_overrides["DP-1"].vrr,
        Some(VrrMode::Off)
    );
    assert_eq!(
        data_v4.heads[&dp1_proxy.id()].1.adaptive_sync,
        Some(ClientAdaptiveSyncState::Disabled)
    );
    assert_eq!(
        data_v4.heads[&dp1_proxy.id()].1.adaptive_sync_events,
        vec![
            ClientAdaptiveSyncState::Enabled,
            ClientAdaptiveSyncState::Disabled
        ]
    );
    let serial3 = data_v4.last_serial.unwrap();
    assert!(serial3 > serial2);

    // 5. Omitting `set_adaptive_sync` after an explicit runtime override preserves `Some(VrrMode::Off)`.
    let preserve_override_cfg = manager_v4.create_configuration(serial3, &qh_v4, ());
    let cfg_dp1 = preserve_override_cfg.enable_head(&dp1_proxy, &qh_v4, ());
    cfg_dp1.set_position(0, 0);
    let _ = preserve_override_cfg.enable_head(&edp1_proxy, &qh_v4, ());
    preserve_override_cfg.apply();
    pump_output_mgmt(&mut comp, &conn_v4, &mut queue_v4, &mut data_v4);
    assert_eq!(
        data_v4.config_outcomes.last(),
        Some(&ConfigOutcome::Succeeded)
    );
    assert_eq!(
        comp.state().wlr_output_overrides["DP-1"].vrr,
        Some(VrrMode::Off),
        "omitting adaptive_sync must carry forward prior runtime VRR override"
    );
    let serial4 = data_v4.last_serial.unwrap();

    // 6. Disable DP-1, then re-enable it from disabled state with `adaptive_sync = Enabled`.
    let disable_head_cfg = manager_v4.create_configuration(serial4, &qh_v4, ());
    disable_head_cfg.disable_head(&dp1_proxy);
    let _ = disable_head_cfg.enable_head(&edp1_proxy, &qh_v4, ());
    disable_head_cfg.apply();
    pump_output_mgmt(&mut comp, &conn_v4, &mut queue_v4, &mut data_v4);
    assert_eq!(
        data_v4.config_outcomes.last(),
        Some(&ConfigOutcome::Succeeded)
    );
    assert!(!data_v4.heads[&dp1_proxy.id()].1.enabled);
    let serial5 = data_v4.last_serial.unwrap();

    let reenable_vrr_cfg = manager_v4.create_configuration(serial5, &qh_v4, ());
    let cfg_dp1 = reenable_vrr_cfg.enable_head(&dp1_proxy, &qh_v4, ());
    cfg_dp1.set_adaptive_sync(ClientAdaptiveSyncState::Enabled);
    let _ = reenable_vrr_cfg.enable_head(&edp1_proxy, &qh_v4, ());
    reenable_vrr_cfg.apply();
    pump_output_mgmt(&mut comp, &conn_v4, &mut queue_v4, &mut data_v4);
    pump_output_mgmt(&mut comp, &conn_v3, &mut queue_v3, &mut data_v3);
    assert_eq!(
        data_v4.config_outcomes.last(),
        Some(&ConfigOutcome::Succeeded)
    );
    assert!(data_v4.heads[&dp1_proxy.id()].1.enabled);
    assert_eq!(
        comp.state().wlr_output_overrides["DP-1"].vrr,
        Some(VrrMode::On)
    );
    assert_eq!(
        data_v4.heads[&dp1_proxy.id()].1.adaptive_sync,
        Some(ClientAdaptiveSyncState::Enabled)
    );
    assert_eq!(
        data_v4.heads[&dp1_proxy.id()].1.adaptive_sync_events,
        vec![
            ClientAdaptiveSyncState::Enabled,
            ClientAdaptiveSyncState::Disabled,
            ClientAdaptiveSyncState::Enabled,
        ]
    );

    // v3 client still must never have received any `adaptive_sync` events across all transitions.
    for (_, h) in data_v3.heads.values() {
        assert_eq!(h.adaptive_sync, None);
        assert!(h.adaptive_sync_events.is_empty());
    }
}

#[test]
fn wlr_output_power_management_toggles_dpms_and_fails_on_output_removal() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let stream = comp.connect_client().unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue = conn.new_event_queue::<OutputMgmtClientData>();
    let qh = queue.handle();
    let mut data = OutputMgmtClientData::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);

    let power_mgr = data
        .wlr_power_manager
        .clone()
        .expect("zwlr_output_power_manager_v1 must be advertised");
    let wl_out = data
        .wl_outputs
        .first()
        .expect("wl_output must exist")
        .clone();

    let power = power_mgr.get_output_power(&wl_out, &qh, ());
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(data.power_modes, vec![ClientPowerMode::On]);
    assert!(comp.state().is_output_powered_on("DP-1"));

    // Turn DPMS Off.
    power.set_mode(ClientPowerMode::Off);
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.power_modes,
        vec![ClientPowerMode::On, ClientPowerMode::Off]
    );
    assert!(!comp.state().is_output_powered_on("DP-1"));
    assert!(comp.state().output_power_dirty);

    // Turn DPMS back On.
    power.set_mode(ClientPowerMode::On);
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.power_modes,
        vec![
            ClientPowerMode::On,
            ClientPowerMode::Off,
            ClientPowerMode::On
        ]
    );
    assert!(comp.state().is_output_powered_on("DP-1"));

    // Unplugging the output notifies the power control with `failed`.
    comp.remove_output(dp1);
    pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(data.power_failed_count, 1);
}

#[test]
fn fullscreen_scanout_state_from_live_leaf_state_and_cursor_reload() {
    use leaf::backend::udev::surface::{OutputScanoutState, desired_vrr_enabled};
    use leaf::config_reload;
    use leaf::state::SessionLockState;
    use leaf_config::{CursorConfig, VrrMode};
    use leaf_core::CoreAction;
    use smithay::backend::drm::VrrSupport;

    let mut comp = HeadlessCompositor::new(Config::default());
    let mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.create_mapped_toplevel(&mut comp, "game.app", "Game");

    // Tiled (non-fullscreen): direct scanout and VRR on-demand must be inactive.
    let tiled_scanout = OutputScanoutState::from_leaf_state(comp.state(), mon);
    assert!(!tiled_scanout.is_unoccluded_fullscreen());
    assert!(!desired_vrr_enabled(
        VrrMode::OnDemand,
        VrrSupport::Supported,
        tiled_scanout
    ));

    // Toggle fullscreen: unoccluded fullscreen enables direct scanout and VRR on-demand.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    let fs_scanout = OutputScanoutState::from_leaf_state(comp.state(), mon);
    assert!(fs_scanout.is_unoccluded_fullscreen());
    assert!(desired_vrr_enabled(
        VrrMode::OnDemand,
        VrrSupport::Supported,
        fs_scanout
    ));
    assert!(!desired_vrr_enabled(
        VrrMode::Off,
        VrrSupport::Supported,
        fs_scanout
    ));
    assert!(!desired_vrr_enabled(
        VrrMode::OnDemand,
        VrrSupport::RequiresModeset,
        fs_scanout
    ));
    assert!(!desired_vrr_enabled(
        VrrMode::OnDemand,
        VrrSupport::NotSupported,
        fs_scanout
    ));

    // Session lock: immediately disables direct scanout and VRR on-demand.
    comp.state_mut().session_lock = SessionLockState::LockedClientDied;
    let locked_scanout = OutputScanoutState::from_leaf_state(comp.state(), mon);
    assert!(locked_scanout.session_locked);
    assert!(!locked_scanout.is_unoccluded_fullscreen());
    assert!(!desired_vrr_enabled(
        VrrMode::OnDemand,
        VrrSupport::Supported,
        locked_scanout
    ));
    comp.state_mut().session_lock = SessionLockState::Unlocked;

    // Cursor config reload marks `cursor_config_dirty` iff `cursor` config changed.
    assert!(!comp.state().cursor_config_dirty);
    let unchanged = comp.state().config.clone();
    config_reload::apply_config(comp.state_mut(), unchanged).expect("apply_config unchanged");
    assert!(!comp.state().cursor_config_dirty);

    let mut updated = comp.state().config.clone();
    updated.cursor = CursorConfig {
        theme: Some("Adwaita".to_string()),
        size: Some(32),
        ..CursorConfig::default()
    };
    config_reload::apply_config(comp.state_mut(), updated).expect("apply_config updated");
    assert!(comp.state().cursor_config_dirty);
    assert_eq!(comp.state().config.cursor.theme.as_deref(), Some("Adwaita"));
    assert_eq!(comp.state().config.cursor.size, Some(32));
}

#[test]
fn pre_commit_fullscreen_request_maps_fullscreen_on_initial_configure() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // 1) Client calls `set_fullscreen(None)` BEFORE its initial empty commit.
    let mut client = TestClient::connect(&mut comp);
    let qh = client.qh();
    let wl_surface = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let xdg_surface =
        client
            .data
            .wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&wl_surface, &qh, false);
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_app_id("game.fullscreen".to_string());
    toplevel.set_fullscreen(None);

    // Initial empty commit: the very first configure must carry `Fullscreen` and full monitor size.
    wl_surface.commit();
    client.roundtrip(&mut comp);

    let initial_cfg = client
        .data
        .toplevel_configures
        .first()
        .expect("initial configure not received");
    assert!(
        initial_cfg
            .states
            .contains(&xdg_toplevel::State::Fullscreen),
        "initial configure must include Fullscreen state; got {:?}",
        initial_cfg.states
    );
    assert_eq!(initial_cfg.width, 1920);
    assert_eq!(initial_cfg.height, 1080);

    // Attach buffer and commit -> window activates and stays fullscreen on the workspace.
    let (_pool, buf) = client.create_shm_buffer(1920, 1080);
    wl_surface.attach(Some(&buf), 0, 0);
    wl_surface.commit();
    client.roundtrip(&mut comp);

    let ws_id = comp.state().core.monitors[mon].active_workspace;
    let (win_id, _) = comp.state().core.windows.iter().next().unwrap();
    assert_eq!(
        comp.state().core.windows[win_id].lifecycle,
        WindowLifecycle::Active
    );
    assert_eq!(comp.state().core.workspaces[ws_id].fullscreen, Some(win_id));

    // 2) Client calls `set_fullscreen` then `unset_fullscreen` before initial commit -> NOT fullscreen.
    let mut client2 = TestClient::connect(&mut comp);
    let qh2 = client2.qh();
    let s2 = client2
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh2, ());
    let x2 = client2
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s2, &qh2, false);
    let t2 = x2.get_toplevel(&qh2, ());
    t2.set_fullscreen(None);
    t2.unset_fullscreen();
    s2.commit();
    client2.roundtrip(&mut comp);

    let c2_initial = client2
        .data
        .toplevel_configures
        .first()
        .expect("second client initial configure not received");
    assert!(
        !c2_initial.states.contains(&xdg_toplevel::State::Fullscreen),
        "unset_fullscreen before initial commit must clear initial_fullscreen"
    );
}

#[test]
fn null_buffer_unmap_transitions_to_pending_and_remaps_cleanly() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let _mon = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (wl_surface, _xdg_surface, _toplevel, _deco, _fs, _pool1, _buf1) =
        client.create_mapped_toplevel(&mut comp, "app.hideable", "Hideable");

    assert_eq!(comp.state().core.windows.len(), 1);
    let (first_wid, _) = comp.state().core.windows.iter().next().unwrap();
    assert_eq!(
        comp.state().core.windows[first_wid].lifecycle,
        WindowLifecycle::Active
    );
    assert!(comp.state().pending_toplevels.is_empty());

    // Commit a null buffer -> unmaps cleanly from `leaf-core` without destroying `ToplevelSurface`.
    wl_surface.attach(None, 0, 0);
    wl_surface.commit();
    client.roundtrip(&mut comp);

    assert!(
        comp.state().core.windows.is_empty(),
        "null-buffer commit must remove window from leaf-core"
    );
    assert!(comp.state().mapped_windows.is_empty());
    assert!(comp.state().surface_to_window.is_empty());
    assert_eq!(
        comp.state().pending_toplevels.len(),
        1,
        "unmapped toplevel must transition back to pending_toplevels"
    );
    assert!(
        comp.state()
            .pending_toplevels
            .values()
            .next()
            .unwrap()
            .core_window_id
            .is_none()
    );

    // Re-map Stage 1: empty commit triggers a fresh configure and registers a Pending window.
    let configures_before = client.data.toplevel_configures.len();
    wl_surface.commit();
    client.roundtrip(&mut comp);

    assert_eq!(
        client.data.toplevel_configures.len(),
        configures_before + 1,
        "re-map empty commit must deliver exactly one fresh configure"
    );
    assert_eq!(comp.state().core.windows.len(), 1);
    let (second_wid, _) = comp.state().core.windows.iter().next().unwrap();
    assert_eq!(
        comp.state().core.windows[second_wid].lifecycle,
        WindowLifecycle::Pending
    );

    // Re-map Stage 2: attach fresh non-null buffer and commit -> promotes back to Active.
    let (_pool2, buf2) = client.create_shm_buffer(400, 300);
    wl_surface.attach(Some(&buf2), 0, 0);
    wl_surface.commit();
    client.roundtrip(&mut comp);

    assert_eq!(comp.state().core.windows.len(), 1);
    assert_eq!(
        comp.state().core.windows[second_wid].lifecycle,
        WindowLifecycle::Active
    );
    assert!(comp.state().pending_toplevels.is_empty());
}

#[test]
fn nested_popup_constrained_in_immediate_parent_coordinates() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    let _mon = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let qh = client.qh();
    let (_s_win, x_win, _t_win, _deco, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app.menu", "Menu Host");

    // Parent popup positioned at (700, 100) with size 200x200 (global x in [700..900]).
    let p1_pos = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .create_positioner(&qh, ());
    p1_pos.set_size(200, 200);
    p1_pos.set_anchor_rect(700, 100, 1, 1);
    p1_pos.set_anchor(Anchor::TopLeft);
    p1_pos.set_gravity(Gravity::BottomRight);
    p1_pos.set_constraint_adjustment(ConstraintAdjustment::SlideX);

    let s_p1 = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x_p1 = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_p1, &qh, true);
    let _p1 = x_p1.get_popup(Some(&x_win), &p1_pos, &qh, ());
    s_p1.commit();
    client.roundtrip(&mut comp);

    let p1_cfg = client
        .data
        .popup_configures
        .last()
        .expect("parent popup configure missing")
        .clone();
    assert_eq!(p1_cfg.x, 700);
    assert_eq!(p1_cfg.y, 100);

    // Child popup parented to `x_p1`, anchored at (200, 0) in parent-popup coords with width 200.
    // Unconstrained global right edge would be 700 + 200 + 200 = 1100 > 1000!
    // With immediate-parent coordinate subtraction, target right edge is 1000 - 700 = 300,
    // so `SlideX` must slide the child popup to x = 100 (global [800..1000]).
    let p2_pos = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .create_positioner(&qh, ());
    p2_pos.set_size(200, 100);
    p2_pos.set_anchor_rect(200, 0, 1, 1);
    p2_pos.set_anchor(Anchor::TopLeft);
    p2_pos.set_gravity(Gravity::BottomRight);
    p2_pos.set_constraint_adjustment(ConstraintAdjustment::SlideX);

    let s_p2 = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x_p2 = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_p2, &qh, true);
    let _p2 = x_p2.get_popup(Some(&x_p1), &p2_pos, &qh, ());
    s_p2.commit();
    client.roundtrip(&mut comp);

    let p2_cfg = client
        .data
        .popup_configures
        .last()
        .expect("nested child popup configure missing");
    assert_eq!(
        p2_cfg.x, 100,
        "nested popup must be constrained in immediate-parent coords so global right edge <= 1000"
    );
    assert!(
        p1_cfg.x + p2_cfg.x + p2_cfg.width <= 1000,
        "nested popup global right edge {} exceeds monitor width 1000",
        p1_cfg.x + p2_cfg.x + p2_cfg.width
    );
}

#[test]
fn hidden_workspace_and_locked_session_commits_do_not_request_redraw() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (s_hidden, _x, _t, _d, _fs, _pool, buf) =
        client.create_mapped_toplevel(&mut comp, "bg.app", "Background");

    // Switch DP-1 away from workspace "1" to workspace "2" so `s_hidden` is on a hidden workspace.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    client.roundtrip(&mut comp);
    comp.state_mut().redraw_requested.clear();

    // Commit a new buffer on the hidden-workspace window -> must NOT schedule redraw on DP-1.
    s_hidden.attach(Some(&buf), 0, 0);
    s_hidden.damage_buffer(0, 0, 10, 10);
    s_hidden.commit();
    client.roundtrip(&mut comp);
    assert!(
        !comp.state().redraw_requested.contains(&dp1),
        "commit on hidden workspace must not schedule redraw on active output"
    );

    // Switch back to workspace "1" and lock the session -> commits while locked must NOT redraw.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    client.roundtrip(&mut comp);

    let mut lock_client = TestClient::connect(&mut comp);
    let _lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&lock_client.qh(), ());
    lock_client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());
    comp.state_mut().redraw_requested.clear();

    s_hidden.attach(Some(&buf), 0, 0);
    s_hidden.damage_buffer(0, 0, 10, 10);
    s_hidden.commit();
    client.roundtrip(&mut comp);
    assert!(
        !comp.state().redraw_requested.contains(&dp1),
        "desktop window commit while session-locked must not schedule redraw"
    );
}

#[test]
fn subsurface_idle_inhibitor_suppresses_idle_notification() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (win_wl, _x, _t, _d, _f, _p, _b) =
        client.create_mapped_toplevel(&mut comp, "mpv", "subsurface video");

    let qh = client.qh();
    let sub_surface = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let _sub =
        client
            .data
            .subcompositor
            .as_ref()
            .unwrap()
            .get_subsurface(&sub_surface, &win_wl, &qh, ());
    sub_surface.commit();
    win_wl.commit();
    client.roundtrip(&mut comp);

    let notifier = client.data.idle_notifier.clone().unwrap();
    let seat = client.data.seat.clone().unwrap();
    let _notif = notifier.get_idle_notification(40, &seat, &qh, ());

    // Attach idle inhibitor to the child `wl_subsurface` (not the root toplevel).
    let inhibit_mgr = client.data.idle_inhibit_manager.clone().unwrap();
    let inhibitor = inhibit_mgr.create_inhibitor(&sub_surface, &qh, ());
    client.roundtrip(&mut comp);

    thread::sleep(Duration::from_millis(75));
    client.roundtrip(&mut comp);
    assert!(
        client.data.idle_events.is_empty(),
        "idle inhibitor on a visible subsurface must suppress idled transitions"
    );

    // Destroying the subsurface inhibitor allows idle notification to fire.
    inhibitor.destroy();
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            client.roundtrip(&mut comp);
            !client.data.idle_events.is_empty()
        }),
        "timed out waiting for idled after destroying subsurface idle inhibitor"
    );
    assert_eq!(
        client.data.idle_events,
        vec!["idled"],
        "destroying subsurface idle inhibitor must allow idled transitions"
    );
}

#[test]
fn popup_grab_validates_focus_and_clears_on_parent_toplevel_destroy() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client_a = TestClient::connect(&mut comp);
    let mut client_b = TestClient::connect(&mut comp);

    let (s_a, x_a, _t_a, _da, _fa, _pa, _ba) =
        client_a.create_mapped_toplevel(&mut comp, "app.a", "App A");
    let (s_b, x_b, t_b, _db, _fb, _pb, _bb) =
        client_b.create_mapped_toplevel(&mut comp, "app.b", "App B");
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    // Client B holds keyboard focus; Client A's popup grab MUST be rejected with `popup_done`.
    assert_eq!(client_b.data.keyboard_focus.as_ref(), Some(&s_b));
    let qh_a = client_a.qh();
    let pos_a = client_a
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .create_positioner(&qh_a, ());
    pos_a.set_size(100, 100);
    pos_a.set_anchor_rect(10, 10, 10, 10);
    let s_popup_a = client_a
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_a, ());
    let x_popup_a = client_a
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_popup_a, &qh_a, true);
    let popup_a = x_popup_a.get_popup(Some(&x_a), &pos_a, &qh_a, ());
    popup_a.grab(client_a.data.seat.as_ref().unwrap(), 1);
    s_popup_a.commit();
    client_a.roundtrip(&mut comp);
    assert_eq!(
        client_a.data.popup_done_count, 1,
        "unfocused client's popup grab must be dismissed with popup_done"
    );
    assert!(comp.state().focus_arbiter.popup_grab_stack.is_empty());
    popup_a.destroy();
    x_popup_a.destroy();
    s_popup_a.destroy();
    client_a.roundtrip(&mut comp);

    // Deliver a real key event to focused Client B so it receives a valid input serial.
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(38), // 'a' (evdev 30 + 8)
        KeyState::Pressed,
        InputTime::from_millis(10),
    );
    client_b.roundtrip(&mut comp);
    let serial_b = client_b
        .data
        .last_keyboard_key_serial
        .expect("focused client B must receive a keyboard key serial");

    // Focused Client B's popup grab succeeds, then destroying B's parent toplevel must clear
    // `popup_grab_stack` and return keyboard focus to Client A's remaining window.
    let qh_b = client_b.qh();
    let pos_b = client_b
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .create_positioner(&qh_b, ());
    pos_b.set_size(100, 100);
    pos_b.set_anchor_rect(10, 10, 10, 10);
    let s_popup_b = client_b
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_b, ());
    let x_popup_b = client_b
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_popup_b, &qh_b, true);
    let _popup_b = x_popup_b.get_popup(Some(&x_b), &pos_b, &qh_b, ());
    _popup_b.grab(client_b.data.seat.as_ref().unwrap(), serial_b);
    s_popup_b.commit();
    client_b.roundtrip(&mut comp);
    assert_eq!(client_b.data.keyboard_focus.as_ref(), Some(&s_popup_b));
    assert_eq!(comp.state().focus_arbiter.popup_grab_stack.len(), 1);

    // Destroy Client B's parent toplevel while popup still exists.
    t_b.destroy();
    x_b.destroy();
    s_b.destroy();
    client_b.roundtrip(&mut comp);
    client_a.roundtrip(&mut comp);

    assert!(
        comp.state().focus_arbiter.popup_grab_stack.is_empty(),
        "popup_grab_stack must be cleared when parent toplevel is destroyed"
    );
    assert_eq!(
        client_a.data.keyboard_focus.as_ref(),
        Some(&s_a),
        "keyboard focus must return to remaining window after parent toplevel destruction"
    );
}

#[test]
fn remove_output_fails_pending_screencopies_for_monitor() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let sc_mgr = client
        .data
        .screencopy_manager
        .clone()
        .expect("zwlr_screencopy_manager_v1 must be advertised");
    let wl_out = client.data.outputs[0].clone();
    let qh = client.qh();

    let frame = sc_mgr.capture_output(0, &wl_out, &qh, ());
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.screencopy_buffer,
        Some((wl_shm::Format::Argb8888, 200, 100, 800))
    );

    let (_pool, buf) = client.create_shm_buffer(200, 100);
    frame.copy(&buf);
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().pending_screencopies.len(), 1);
    assert!(!client.data.screencopy_failed);

    // Removing the output must drain and fail the pending screencopy targeting `dp1`.
    assert!(comp.remove_output(dp1));
    client.roundtrip(&mut comp);
    assert!(
        comp.state().pending_screencopies.is_empty(),
        "pending screencopies for removed monitor must be drained"
    );
    assert!(
        client.data.screencopy_failed,
        "pending screencopy client must receive zwlr_screencopy_frame_v1.failed on output removal"
    );
    frame.destroy();
}

#[test]
fn layer_surface_index_tracks_lifecycle_and_interactivity_change_reevaluates_focus() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let qh = client.qh();

    // Map a normal toplevel window so it holds keyboard focus initially.
    let (win_surf, _xdg_surf, _toplevel, _deco, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app", "win");
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&win_surf));
    assert!(comp.state().layer_surface_to_monitor.is_empty());

    // Create a Top-layer surface with KeyboardInteractivity::None.
    let layer_shell = client
        .data
        .layer_shell
        .clone()
        .expect("zwlr_layer_shell_v1 must be advertised");
    let layer_wl = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let layer_surf = layer_shell.get_layer_surface(
        &layer_wl,
        None,
        ClientLayer::Top,
        "bar".to_string(),
        &qh,
        (),
    );
    layer_surf.set_size(1000, 32);
    layer_surf.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    layer_surf.set_keyboard_interactivity(ClientKeyboardInteractivity::None);
    layer_wl.commit();
    client.roundtrip(&mut comp);

    assert_eq!(comp.state().layer_surface_to_monitor.len(), 1);
    assert_eq!(
        comp.state()
            .layer_surface_to_monitor
            .values()
            .next()
            .map(|m| m.monitor_id),
        Some(dp1)
    );
    assert_eq!(
        client.data.keyboard_focus.as_ref(),
        Some(&win_surf),
        "layer surface with None interactivity must not steal focus"
    );

    // Commit a buffer while interactivity is still None; then switch to Exclusive on a
    // subsequent commit and verify reevaluate_focus transfers keyboard focus to the layer.
    let (_lpool, lbuf) = client.create_shm_buffer(1000, 32);
    layer_wl.attach(Some(&lbuf), 0, 0);
    layer_wl.commit();
    client.roundtrip(&mut comp);
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&win_surf));

    layer_surf.set_keyboard_interactivity(ClientKeyboardInteractivity::Exclusive);
    layer_wl.commit();
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.keyboard_focus.as_ref(),
        Some(&layer_wl),
        "changing layer keyboard_interactivity to Exclusive must trigger reevaluate_focus"
    );

    // Destroying the layer surface removes it from layer_surface_to_monitor and restores focus.
    layer_surf.destroy();
    layer_wl.destroy();
    client.roundtrip(&mut comp);
    assert!(
        comp.state().layer_surface_to_monitor.is_empty(),
        "layer_surface_to_monitor must be cleared on layer_destroyed"
    );
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&win_surf));
}

#[test]
fn client_cursor_surface_commit_only_redraws_cursor_monitor() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));
    let dp2 = comp.add_output("DP-2", (1000, 800), 1.0, (1000, 0));

    let mut client = TestClient::connect(&mut comp);
    let qh = client.qh();
    let (_win_surf, _xdg_surf, _toplevel, _deco, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app", "win");

    // Move pointer onto DP-1 so client receives wl_pointer.enter with a serial.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((200.0, 200.0)),
        InputTime::from_millis(10),
    );
    client.roundtrip(&mut comp);

    let wl_pointer = client
        .data
        .pointer
        .clone()
        .expect("wl_pointer must be bound");
    let enter_serial = client
        .data
        .pointer_enter_serial
        .expect("pointer enter serial must be received");

    // Set a client cursor surface on wl_pointer.
    let cursor_surf = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let (_cpool, cbuf) = client.create_shm_buffer(24, 24);
    cursor_surf.attach(Some(&cbuf), 0, 0);
    cursor_surf.commit();
    wl_pointer.set_cursor(enter_serial, Some(&cursor_surf), 0, 0);
    client.roundtrip(&mut comp);
    assert!(matches!(
        comp.state().cursor_status,
        CursorImageStatus::Surface(_)
    ));

    // Clear redraw flags, then commit a new buffer on the cursor surface.
    comp.state_mut().redraw_requested.clear();
    let (_cpool2, cbuf2) = client.create_shm_buffer(24, 24);
    cursor_surf.attach(Some(&cbuf2), 0, 0);
    cursor_surf.commit();
    client.roundtrip(&mut comp);

    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "cursor surface commit must schedule redraw on the cursor's monitor"
    );
    assert!(
        !comp.state().redraw_requested.contains(&dp2),
        "cursor surface commit must NOT schedule redraw on unrelated monitors"
    );
}

#[test]
fn tracked_popups_tracks_active_xdg_popups() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let _dp1 = comp.add_output("DP-1", (1000, 800), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let qh = client.qh();
    let (_win_surf, xdg_surf, _toplevel, _deco, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app", "win");

    assert!(!comp.state().has_active_popups());

    let wm_base = client.data.wm_base.clone().unwrap();
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(120, 80);
    positioner.set_anchor_rect(10, 10, 100, 20);
    positioner.set_anchor(Anchor::BottomLeft);
    positioner.set_gravity(Gravity::BottomRight);

    let popup_wl = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let popup_xdg = wm_base.get_xdg_surface(&popup_wl, &qh, true);
    let popup = popup_xdg.get_popup(Some(&xdg_surf), &positioner, &qh, ());
    popup_wl.commit();
    client.roundtrip(&mut comp);

    assert!(
        comp.state().has_active_popups(),
        "tracking an xdg_popup must mark has_active_popups() == true"
    );

    popup.destroy();
    popup_xdg.destroy();
    popup_wl.destroy();
    client.roundtrip(&mut comp);

    assert!(
        !comp.state().has_active_popups(),
        "destroying the xdg_popup must return has_active_popups() == false"
    );
}

#[test]
fn popup_grab_stack_validates_serial_and_dismisses_lifo() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (toplevel_surf, toplevel_xdg, _toplevel, _deco, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app.menu", "Menu App");
    client.roundtrip(&mut comp);

    let qh = client.qh();
    let wm_base = client.data.wm_base.clone().unwrap();
    let compositor = client.data.compositor.clone().unwrap();
    let seat = client.data.seat.clone().unwrap();

    // Helper to create a positioned xdg_popup.
    let make_popup = |parent: &XdgSurface, x: i32, y: i32| {
        let pos = wm_base.create_positioner(&qh, ());
        pos.set_size(120, 80);
        pos.set_anchor_rect(x, y, 20, 20);
        let surf = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surf, &qh, true);
        let popup = xdg.get_popup(Some(parent), &pos, &qh, ());
        (surf, xdg, popup, pos)
    };

    // 1. Invalid serial is rejected immediately with `popup_done`.
    let (bad_surf, bad_xdg, bad_popup, _bad_pos) = make_popup(&toplevel_xdg, 10, 10);
    bad_popup.grab(&seat, 999_999);
    bad_surf.commit();
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.popup_done_order,
        vec![bad_popup.id().protocol_id()],
        "invalid grab serial must be rejected with popup_done"
    );
    assert!(comp.state().focus_arbiter.popup_grab_stack.is_empty());
    bad_popup.destroy();
    bad_xdg.destroy();
    bad_surf.destroy();
    client.roundtrip(&mut comp);
    client.data.popup_done_order.clear();

    // Move pointer into toplevel and click to obtain a real pointer button serial.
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
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(12),
    );
    client.roundtrip(&mut comp);
    let btn_serial = client
        .data
        .last_pointer_button_serial
        .expect("client must receive button serial");

    // 2. Valid grab + nested child popup (reusing parent's grab serial) + outside click LIFO dismissal.
    let (p1_surf, p1_xdg, p1, _p1_pos) = make_popup(&toplevel_xdg, 10, 10);
    p1.grab(&seat, btn_serial);
    p1_surf.commit();
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().focus_arbiter.popup_grab_stack.len(), 1);
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&p1_surf));

    let (p2_surf, p2_xdg, p2, _p2_pos) = make_popup(&p1_xdg, 20, 20);
    p2.grab(&seat, btn_serial);
    p2_surf.commit();
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().focus_arbiter.popup_grab_stack.len(), 2);
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&p2_surf));

    // Click outside both popups -> LIFO popup_done (p2 then p1) and focus returns to toplevel.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((1500.0, 900.0)),
        InputTime::from_millis(20),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(21),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(22),
    );
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.popup_done_order,
        vec![p2.id().protocol_id(), p1.id().protocol_id()],
        "outside click must dismiss nested popups in LIFO order"
    );
    assert!(comp.state().focus_arbiter.popup_grab_stack.is_empty());
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&toplevel_surf));
    p2.destroy();
    p2_xdg.destroy();
    p2_surf.destroy();
    p1.destroy();
    p1_xdg.destroy();
    p1_surf.destroy();
    client.roundtrip(&mut comp);
    client.data.popup_done_order.clear();

    // 3. Workspace switch dismissal (LIFO).
    let ws_serial = client.data.last_pointer_button_serial.unwrap();
    let (w1_surf, w1_xdg, w1, _w1_pos) = make_popup(&toplevel_xdg, 10, 10);
    w1.grab(&seat, ws_serial);
    w1_surf.commit();
    client.roundtrip(&mut comp);
    let (w2_surf, w2_xdg, w2, _w2_pos) = make_popup(&w1_xdg, 20, 20);
    w2.grab(&seat, ws_serial);
    w2_surf.commit();
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().focus_arbiter.popup_grab_stack.len(), 2);

    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .expect("workspace switch should succeed");
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.popup_done_order,
        vec![w2.id().protocol_id(), w1.id().protocol_id()],
        "workspace switch must dismiss grabbed popups in LIFO order"
    );
    assert!(comp.state().focus_arbiter.popup_grab_stack.is_empty());
    w2.destroy();
    w2_xdg.destroy();
    w2_surf.destroy();
    w1.destroy();
    w1_xdg.destroy();
    w1_surf.destroy();
    // Return to workspace "1".
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .expect("switching back to workspace 1 should succeed");
    client.roundtrip(&mut comp);
    client.data.popup_done_order.clear();

    // 4. Mid-stack `popup_destroyed`: 3-level stack [m1, m2, m3]; destroying m2 sends
    // `popup_done` to m3 only, leaves m1 grabbed, and focuses m1.
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(38),
        KeyState::Pressed,
        InputTime::from_millis(30),
    );
    client.roundtrip(&mut comp);
    let key_serial = client
        .data
        .last_keyboard_key_serial
        .expect("keyboard serial must be recorded");

    let (m1_surf, m1_xdg, m1, _m1_pos) = make_popup(&toplevel_xdg, 10, 10);
    m1.grab(&seat, key_serial);
    m1_surf.commit();
    client.roundtrip(&mut comp);
    let (m2_surf, m2_xdg, m2, _m2_pos) = make_popup(&m1_xdg, 20, 20);
    m2.grab(&seat, key_serial);
    m2_surf.commit();
    client.roundtrip(&mut comp);
    let (m3_surf, m3_xdg, m3, _m3_pos) = make_popup(&m2_xdg, 30, 30);
    m3.grab(&seat, key_serial);
    m3_surf.commit();
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().focus_arbiter.popup_grab_stack.len(), 3);

    m2.destroy();
    m2_xdg.destroy();
    m2_surf.destroy();
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.popup_done_order,
        vec![m3.id().protocol_id()],
        "destroying mid-stack popup must send popup_done to popups strictly above it"
    );
    assert_eq!(comp.state().focus_arbiter.popup_grab_stack.len(), 1);
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&m1_surf));
    m3.destroy();
    m3_xdg.destroy();
    m3_surf.destroy();
    client.roundtrip(&mut comp);
    client.data.popup_done_order.clear();

    // 5. Session lock dismissal sends `popup_done` to remaining grabbed popup m1.
    let lock_mgr = client
        .data
        .session_lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1 must be advertised");
    let lock = lock_mgr.lock(&qh, ());
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.popup_done_order,
        vec![m1.id().protocol_id()],
        "session lock must dismiss active popup grabs with popup_done"
    );
    assert!(comp.state().focus_arbiter.popup_grab_stack.is_empty());

    lock.unlock_and_destroy();
    m1.destroy();
    m1_xdg.destroy();
    m1_surf.destroy();
    client.roundtrip(&mut comp);
}

#[test]
fn compositor_v6_propagates_output_scale_transform_to_subsurfaces_popups_and_cursor() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.5, (0, 0));
    let _dp2 = comp.add_output("DP-2", (3840, 2160), 2.0, (1280, 0));

    let mut client = TestClient::connect(&mut comp);
    assert!(
        client.data.compositor_version >= 6,
        "wl_compositor must be advertised at version >= 6 (got {})",
        client.data.compositor_version
    );
    assert_eq!(client.data.outputs.len(), 2);
    let out1_id = client.data.outputs[0].id().protocol_id();
    let out2_id = client.data.outputs[1].id().protocol_id();

    let qh = client.qh();
    let compositor = client.data.compositor.clone().unwrap();
    let subcompositor = client.data.subcompositor.clone().unwrap();
    let fs_mgr = client.data.fractional_scale_manager.clone().unwrap();
    let wm_base = client.data.wm_base.clone().unwrap();

    // Create a toplevel with a subsurface attached BEFORE initial map/sync.
    let top_surf = compositor.create_surface(&qh, ());
    let sub_before_surf = compositor.create_surface(&qh, ());
    let _sub_before = subcompositor.get_subsurface(&sub_before_surf, &top_surf, &qh, ());
    let fs_sub_before = fs_mgr.get_fractional_scale(&sub_before_surf, &qh, ());

    let top_xdg = wm_base.get_xdg_surface(&top_surf, &qh, false);
    let top_tl = top_xdg.get_toplevel(&qh, ());
    top_tl.set_app_id("v6.test".into());
    top_surf.commit();
    client.roundtrip(&mut comp);

    let (_pool, buf) = client.create_shm_buffer(200, 200);
    top_surf.attach(Some(&buf), 0, 0);
    top_surf.damage_buffer(0, 0, 200, 200);
    top_surf.commit();
    client.roundtrip(&mut comp);

    let top_id = top_surf.id().protocol_id();
    let sub_before_id = sub_before_surf.id().protocol_id();

    // Both parent and pre-attached subsurface must have entered DP-1 with scale 1.5 (180/120, int 2).
    assert_eq!(
        client.data.surface_outputs.get(&top_id),
        Some(&HashSet::from([out1_id]))
    );
    assert_eq!(
        client.data.surface_outputs.get(&sub_before_id),
        Some(&HashSet::from([out1_id]))
    );
    assert_eq!(
        client
            .data
            .preferred_scales_by_fs
            .get(&fs_sub_before.id().protocol_id())
            .and_then(|v| v.last().copied()),
        Some(180)
    );
    assert_eq!(
        client
            .data
            .surface_preferred_scales
            .get(&sub_before_id)
            .and_then(|v| v.last().copied()),
        Some(2)
    );

    // Attach a second subsurface AFTER parent sync -> `new_subsurface` must sync immediately.
    let sub_after_surf = compositor.create_surface(&qh, ());
    let fs_sub_after = fs_mgr.get_fractional_scale(&sub_after_surf, &qh, ());
    let _sub_after = subcompositor.get_subsurface(&sub_after_surf, &top_surf, &qh, ());
    client.roundtrip(&mut comp);
    let sub_after_id = sub_after_surf.id().protocol_id();
    assert_eq!(
        client.data.surface_outputs.get(&sub_after_id),
        Some(&HashSet::from([out1_id]))
    );
    assert_eq!(
        client
            .data
            .preferred_scales_by_fs
            .get(&fs_sub_after.id().protocol_id())
            .and_then(|v| v.last().copied()),
        Some(180)
    );
    assert_eq!(
        client
            .data
            .surface_preferred_scales
            .get(&sub_after_id)
            .and_then(|v| v.last().copied()),
        Some(2)
    );

    // Create a popup + nested child popup -> both must receive DP-1 enter/scale/v6 state.
    let pos1 = wm_base.create_positioner(&qh, ());
    pos1.set_size(100, 80);
    pos1.set_anchor_rect(10, 10, 20, 20);
    let pop1_surf = compositor.create_surface(&qh, ());
    let fs_pop1 = fs_mgr.get_fractional_scale(&pop1_surf, &qh, ());
    let pop1_xdg = wm_base.get_xdg_surface(&pop1_surf, &qh, true);
    let _pop1 = pop1_xdg.get_popup(Some(&top_xdg), &pos1, &qh, ());
    pop1_surf.commit();
    client.roundtrip(&mut comp);

    let pos2 = wm_base.create_positioner(&qh, ());
    pos2.set_size(80, 60);
    pos2.set_anchor_rect(10, 10, 10, 10);
    let pop2_surf = compositor.create_surface(&qh, ());
    let fs_pop2 = fs_mgr.get_fractional_scale(&pop2_surf, &qh, ());
    let pop2_xdg = wm_base.get_xdg_surface(&pop2_surf, &qh, true);
    let _pop2 = pop2_xdg.get_popup(Some(&pop1_xdg), &pos2, &qh, ());
    pop2_surf.commit();
    client.roundtrip(&mut comp);

    let pop1_id = pop1_surf.id().protocol_id();
    let pop2_id = pop2_surf.id().protocol_id();
    assert_eq!(
        client.data.surface_outputs.get(&pop1_id),
        Some(&HashSet::from([out1_id]))
    );
    assert_eq!(
        client.data.surface_outputs.get(&pop2_id),
        Some(&HashSet::from([out1_id]))
    );
    assert_eq!(
        client
            .data
            .preferred_scales_by_fs
            .get(&fs_pop1.id().protocol_id())
            .and_then(|v| v.last().copied()),
        Some(180)
    );
    assert_eq!(
        client
            .data
            .preferred_scales_by_fs
            .get(&fs_pop2.id().protocol_id())
            .and_then(|v| v.last().copied()),
        Some(180)
    );

    // Transform-only change on DP-1 (180 degrees: logical size stays 1280x720) must propagate
    // `preferred_buffer_transform` immediately to toplevel, subsurfaces, and popups!
    comp.state_mut().update_output_geometry(
        dp1,
        (1920, 1080),
        60_000,
        1.5,
        (0, 0),
        Transform::_180,
    );
    client.roundtrip(&mut comp);
    for sid in [top_id, sub_before_id, sub_after_id, pop1_id, pop2_id] {
        assert_eq!(
            client
                .data
                .surface_preferred_transforms
                .get(&sid)
                .and_then(|v| v.last().copied()),
            Some(wl_output::Transform::_180),
            "transform-only change must update preferred_buffer_transform on surface {sid}"
        );
    }

    // Move window to workspace "2" (viewed on DP-2: scale 2.0 -> 240/120, transform Normal).
    comp.state_mut()
        .apply_core_action(CoreAction::MoveToWorkspace {
            name: "2".to_string(),
            target: None,
        })
        .expect("moving window to workspace 2 on DP-2 should succeed");
    client.roundtrip(&mut comp);

    for sid in [top_id, sub_before_id, sub_after_id, pop1_id, pop2_id] {
        assert_eq!(
            client.data.surface_outputs.get(&sid),
            Some(&HashSet::from([out2_id])),
            "surface {sid} must leave DP-1 and enter DP-2 on cross-monitor move"
        );
        assert_eq!(
            client
                .data
                .surface_preferred_transforms
                .get(&sid)
                .and_then(|v| v.last().copied()),
            Some(wl_output::Transform::Normal),
            "surface {sid} must receive DP-2 transform Normal"
        );
    }
    for fs_id in [
        fs_sub_before.id().protocol_id(),
        fs_sub_after.id().protocol_id(),
        fs_pop1.id().protocol_id(),
        fs_pop2.id().protocol_id(),
    ] {
        assert_eq!(
            client
                .data
                .preferred_scales_by_fs
                .get(&fs_id)
                .and_then(|v| v.last().copied()),
            Some(240),
            "fractional scale object {fs_id} must update to 2.0 (240) on DP-2"
        );
    }

    // Client cursor surface sync on `set_cursor` (on DP-2) and monitor crossing back to DP-1.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((1400.0, 200.0)),
        InputTime::from_millis(50),
    );
    client.roundtrip(&mut comp);
    let enter_serial = client
        .data
        .pointer_enter_serial
        .expect("pointer must enter window on DP-2");

    let cursor_surf = compositor.create_surface(&qh, ());
    let fs_cursor = fs_mgr.get_fractional_scale(&cursor_surf, &qh, ());
    let (_cpool, cbuf) = client.create_shm_buffer(32, 32);
    cursor_surf.attach(Some(&cbuf), 0, 0);
    cursor_surf.commit();
    client
        .data
        .pointer
        .as_ref()
        .unwrap()
        .set_cursor(enter_serial, Some(&cursor_surf), 0, 0);
    client.roundtrip(&mut comp);

    let cursor_id = cursor_surf.id().protocol_id();
    assert_eq!(
        client.data.surface_outputs.get(&cursor_id),
        Some(&HashSet::from([out2_id])),
        "cursor surface must enter DP-2 on set_cursor"
    );
    assert_eq!(
        client
            .data
            .preferred_scales_by_fs
            .get(&fs_cursor.id().protocol_id())
            .and_then(|v| v.last().copied()),
        Some(240)
    );

    // Move pointer across to DP-1 (scale 1.5, transform 180) -> cursor surface must re-sync.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((200.0, 200.0)),
        InputTime::from_millis(60),
    );
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.surface_outputs.get(&cursor_id),
        Some(&HashSet::from([out1_id])),
        "cursor surface must leave DP-2 and enter DP-1 on monitor crossing"
    );
    assert_eq!(
        client
            .data
            .preferred_scales_by_fs
            .get(&fs_cursor.id().protocol_id())
            .and_then(|v| v.last().copied()),
        Some(180)
    );
    assert_eq!(
        client
            .data
            .surface_preferred_transforms
            .get(&cursor_id)
            .and_then(|v| v.last().copied()),
        Some(wl_output::Transform::_180)
    );
}

#[test]
fn touchpad_finger_scroll_only_emits_axis_stop_on_explicit_zero_stop() {
    use smithay::backend::input::{
        AxisRelativeDirection, Device, DeviceCapability, Event, InputBackend, PointerAxisEvent,
        UnusedEvent,
    };

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    struct DummyDevice;
    impl Device for DummyDevice {
        fn id(&self) -> String {
            "dummy".to_string()
        }
        fn name(&self) -> String {
            "dummy".to_string()
        }
        fn has_capability(&self, _cap: DeviceCapability) -> bool {
            true
        }
        fn usb_id(&self) -> Option<(u32, u32)> {
            None
        }
        fn syspath(&self) -> Option<std::path::PathBuf> {
            None
        }
    }

    struct SyntheticAxisEvent {
        time_ms: u32,
        source: AxisSource,
        horizontal: Option<f64>,
        vertical: Option<f64>,
    }

    struct DummyBackend;
    impl InputBackend for DummyBackend {
        type Device = DummyDevice;
        type KeyboardKeyEvent = UnusedEvent;
        type PointerAxisEvent = SyntheticAxisEvent;
        type PointerButtonEvent = UnusedEvent;
        type PointerMotionEvent = UnusedEvent;
        type PointerMotionAbsoluteEvent = UnusedEvent;
        type GestureSwipeBeginEvent = UnusedEvent;
        type GestureSwipeUpdateEvent = UnusedEvent;
        type GestureSwipeEndEvent = UnusedEvent;
        type GesturePinchBeginEvent = UnusedEvent;
        type GesturePinchUpdateEvent = UnusedEvent;
        type GesturePinchEndEvent = UnusedEvent;
        type GestureHoldBeginEvent = UnusedEvent;
        type GestureHoldEndEvent = UnusedEvent;
        type TouchDownEvent = UnusedEvent;
        type TouchUpEvent = UnusedEvent;
        type TouchMotionEvent = UnusedEvent;
        type TouchCancelEvent = UnusedEvent;
        type TouchFrameEvent = UnusedEvent;
        type TabletToolAxisEvent = UnusedEvent;
        type TabletToolProximityEvent = UnusedEvent;
        type TabletToolTipEvent = UnusedEvent;
        type TabletToolButtonEvent = UnusedEvent;
        type TabletPadButtonEvent = UnusedEvent;
        type TabletPadRingEvent = UnusedEvent;
        type TabletPadStripEvent = UnusedEvent;
        type SwitchToggleEvent = UnusedEvent;
        type SpecialEvent = UnusedEvent;
    }

    impl Event<DummyBackend> for SyntheticAxisEvent {
        fn time(&self) -> InputTime {
            InputTime::from_millis(self.time_ms)
        }
        fn device(&self) -> DummyDevice {
            DummyDevice
        }
    }

    impl PointerAxisEvent<DummyBackend> for SyntheticAxisEvent {
        fn amount(&self, axis: Axis) -> Option<f64> {
            match axis {
                Axis::Horizontal => self.horizontal,
                Axis::Vertical => self.vertical,
            }
        }
        fn amount_v120(&self, _axis: Axis) -> Option<f64> {
            None
        }
        fn source(&self) -> AxisSource {
            self.source
        }
        fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
            AxisRelativeDirection::Identical
        }
    }

    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (_s, _x, _tl, _d, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app.scroll", "Scroll");
    client.roundtrip(&mut comp);

    // Move pointer into the window so it receives pointer axis events.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((200.0, 200.0)),
        InputTime::from_millis(10),
    );
    client.roundtrip(&mut comp);

    // 1. Vertical finger scroll with `horizontal: None` must NOT emit `axis_stop(Horizontal)`.
    pointer::handle_pointer_axis::<DummyBackend>(
        comp.state_mut(),
        SyntheticAxisEvent {
            time_ms: 20,
            source: AxisSource::Finger,
            horizontal: None,
            vertical: Some(12.5),
        },
    );
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.pointer_axis_values,
        vec![(wl_pointer::Axis::VerticalScroll, 12.5)]
    );
    assert!(
        client.data.pointer_axis_stops.is_empty(),
        "vertical finger scroll with horizontal == None must emit zero axis_stop events (got {:?})",
        client.data.pointer_axis_stops
    );

    // 2. Explicit finger-lift `vertical: Some(0.0)` with `horizontal: None` must emit
    // `axis_stop(VerticalScroll)` only.
    pointer::handle_pointer_axis::<DummyBackend>(
        comp.state_mut(),
        SyntheticAxisEvent {
            time_ms: 30,
            source: AxisSource::Finger,
            horizontal: None,
            vertical: Some(0.0),
        },
    );
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.pointer_axis_stops,
        vec![wl_pointer::Axis::VerticalScroll],
        "explicit vertical finger-lift Some(0.0) must emit axis_stop(VerticalScroll) only"
    );
}

#[test]
fn xdg_shell_wm_capabilities_unmaximize_and_floating_move_resize_requests() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (_surface, _xdg, toplevel, _deco, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app.float", "FloatApp");
    client.roundtrip(&mut comp);

    // 1. `wm_capabilities` advertises ONLY `Fullscreen` (no Maximize/Minimize/WindowMenu).
    assert_eq!(
        client.data.wm_capabilities,
        vec![xdg_toplevel::WmCapabilities::Fullscreen],
        "xdg_toplevel.wm_capabilities must advertise only Fullscreen"
    );

    // 2. `unmaximize_request` (`unset_maximized`) sends a configure so clients never stall.
    let cfg_before = client.data.toplevel_configures.len();
    toplevel.unset_maximized();
    client.roundtrip(&mut comp);
    assert!(
        client.data.toplevel_configures.len() > cfg_before,
        "unset_maximized must trigger a configure reply"
    );

    let seat = client.data.seat.as_ref().unwrap().clone();
    let win_id = comp.state().core.derived_focused_window().unwrap();

    // 3. Tiled window: `move_request` / `resize_request` must be ignored.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((300.0, 300.0)),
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
        .last_pointer_button_serial
        .expect("pointer button serial must be delivered");
    toplevel._move(&seat, serial);
    client.roundtrip(&mut comp);
    assert!(
        comp.state().pointer.grab.is_none(),
        "tiled window move_request must not start a pointer grab"
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(12),
    );
    client.roundtrip(&mut comp);

    // 4. Float window and verify `move_request` with valid serial moves it, while invalid serial is rejected.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating { target: None })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: leaf_core::Rect::new(100, 100, 400, 300),
        })
        .unwrap();
    client.roundtrip(&mut comp);

    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((200.0, 200.0)),
        InputTime::from_millis(20),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(21),
    );
    client.roundtrip(&mut comp);
    let move_serial = client.data.last_pointer_button_serial.unwrap();

    // Invalid serial rejected.
    toplevel._move(&seat, move_serial.wrapping_add(999));
    client.roundtrip(&mut comp);
    assert!(comp.state().pointer.grab.is_none());

    // Valid serial starts MoveFloating grab.
    toplevel._move(&seat, move_serial);
    client.roundtrip(&mut comp);
    assert!(matches!(
        comp.state().pointer.grab.as_ref().map(|g| &g.kind),
        Some(pointer::PointerGrab::MoveFloating { .. })
    ));
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((250.0, 240.0)),
        InputTime::from_millis(22),
    );
    let moved_rect = comp.state().core.windows[win_id].floating_rect;
    assert_eq!((moved_rect.x, moved_rect.y), (150, 140));
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(23),
    );
    assert!(comp.state().pointer.grab.is_none());

    // 5. Floating single-edge `resize_request` (`ResizeEdge::Right`) only changes width (not height/x/y),
    // and `ResizeEdge::None` is ignored.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((300.0, 250.0)),
        InputTime::from_millis(30),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(31),
    );
    client.roundtrip(&mut comp);
    let resize_serial = client.data.last_pointer_button_serial.unwrap();

    toplevel.resize(&seat, resize_serial, xdg_toplevel::ResizeEdge::None);
    client.roundtrip(&mut comp);
    assert!(comp.state().pointer.grab.is_none());

    toplevel.resize(&seat, resize_serial, xdg_toplevel::ResizeEdge::Right);
    client.roundtrip(&mut comp);
    assert!(matches!(
        comp.state().pointer.grab.as_ref().map(|g| &g.kind),
        Some(pointer::PointerGrab::ResizeFloating {
            resize_left: false,
            resize_right: true,
            resize_top: false,
            resize_bottom: false,
            ..
        })
    ));

    let before_resize = comp.state().core.windows[win_id].floating_rect;
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((360.0, 330.0)), // dx = +60, dy = +80
        InputTime::from_millis(32),
    );
    let after_resize = comp.state().core.windows[win_id].floating_rect;
    assert_eq!(after_resize.x, before_resize.x);
    assert_eq!(after_resize.y, before_resize.y);
    assert_eq!(after_resize.width, before_resize.width + 60);
    assert_eq!(
        after_resize.height, before_resize.height,
        "Right-edge-only resize must not change height"
    );

    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(33),
    );
}

#[test]
fn floating_min_max_size_clamps_configure_and_interactive_resize() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (surface, _xdg, toplevel, _deco, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app.hints", "HintsApp");
    client.roundtrip(&mut comp);

    let win_id = comp.state().core.derived_focused_window().unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating { target: None })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: leaf_core::Rect::new(200, 150, 300, 220),
        })
        .unwrap();
    client.roundtrip(&mut comp);

    // Commit min_size = (200, 150) and max_size = (400, 300).
    toplevel.set_min_size(200, 150);
    toplevel.set_max_size(400, 300);
    surface.commit();
    client.roundtrip(&mut comp);

    // 1. Configure clamping below min_size -> clamped to (200, 150).
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: leaf_core::Rect::new(200, 150, 100, 80),
        })
        .unwrap();
    client.roundtrip(&mut comp);
    assert_eq!(
        (
            client.data.last_toplevel_configure.width,
            client.data.last_toplevel_configure.height
        ),
        (200, 150),
        "floating configure below min_size must clamp to min_size"
    );

    // 2. Configure clamping above max_size -> clamped to (400, 300).
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: leaf_core::Rect::new(200, 150, 600, 500),
        })
        .unwrap();
    client.roundtrip(&mut comp);
    assert_eq!(
        (
            client.data.last_toplevel_configure.width,
            client.data.last_toplevel_configure.height
        ),
        (400, 300),
        "floating configure above max_size must clamp to max_size"
    );

    // 3. Interactive TopLeft resize past min_size and max_size: anchored right/bottom edges
    // must NEVER slide!
    let start_rect = leaf_core::Rect::new(200, 150, 300, 220);
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: start_rect,
        })
        .unwrap();
    client.roundtrip(&mut comp);

    let seat = client.data.seat.as_ref().unwrap().clone();
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((250.0, 200.0)),
        InputTime::from_millis(10),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(11),
    );
    client.roundtrip(&mut comp);
    let serial = client.data.last_pointer_button_serial.unwrap();
    toplevel.resize(&seat, serial, xdg_toplevel::ResizeEdge::TopLeft);
    client.roundtrip(&mut comp);

    let border2 = comp.state().core.effective_floating_border_width(win_id) * 2;

    // Drag inward by (+250, +200) -> raw size (50, 20), clamped to min_size (200, 150) + 2*border.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((500.0, 400.0)),
        InputTime::from_millis(12),
    );
    let min_clamped = comp.state().core.windows[win_id].floating_rect;
    assert_eq!(
        (min_clamped.width, min_clamped.height),
        (200 + border2, 150 + border2)
    );
    assert_eq!(
        min_clamped.right(),
        start_rect.right(),
        "anchored right edge must not slide when hitting min_size"
    );
    assert_eq!(
        min_clamped.bottom(),
        start_rect.bottom(),
        "anchored bottom edge must not slide when hitting min_size"
    );

    // Drag outward by (-250, -200) -> raw size (550, 420), clamped to max_size (400, 300) + 2*border.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((0.0, 0.0)),
        InputTime::from_millis(13),
    );
    let max_clamped = comp.state().core.windows[win_id].floating_rect;
    assert_eq!(
        (max_clamped.width, max_clamped.height),
        (400 + border2, 300 + border2)
    );
    assert_eq!(
        max_clamped.right(),
        start_rect.right(),
        "anchored right edge must not slide when hitting max_size"
    );
    assert_eq!(
        max_clamped.bottom(),
        start_rect.bottom(),
        "anchored bottom edge must not slide when hitting max_size"
    );

    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(14),
    );
}

#[test]
fn layer_shell_null_buffer_unmap_remap_and_cross_monitor_exclusive_focus() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let _dp2 = comp.add_output("DP-2", (1920, 1080), 1.0, (1920, 0));

    // Focus DP-1 and map a regular window there.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-1".to_string()),
        })
        .unwrap();
    let mut app = TestClient::connect(&mut comp);
    let (app_surface, _x, _tl, _d, _fs, _pool, _buf) =
        app.create_mapped_toplevel(&mut comp, "app.main", "Main");
    app.roundtrip(&mut comp);
    assert_eq!(app.data.keyboard_focus.as_ref(), Some(&app_surface));

    // 1. Map an Exclusive Top layer surface with 40px exclusive zone on DP-1.
    let mut layer_client = TestClient::connect(&mut comp);
    let qh = layer_client.qh();
    let layer_wl = layer_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let dp1_out = layer_client.data.outputs[0].clone();
    let dp2_out = layer_client.data.outputs[1].clone();
    // GTK3 `gtk-layer-shell` (used by `waybar`) explicitly calls `wl_surface.attach(null, 0, 0)`
    // before the initial commit; this must NOT unmap the surface before its first configure.
    layer_wl.attach(None, 0, 0);
    let layer_surf = layer_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &layer_wl,
            Some(&dp1_out),
            ClientLayer::Top,
            "bar-excl".to_string(),
            &qh,
            (),
        );
    layer_surf.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    layer_surf.set_size(0, 40);
    layer_surf.set_exclusive_zone(40);
    layer_surf.set_keyboard_interactivity(ClientKeyboardInteractivity::Exclusive);
    layer_wl.commit();
    layer_client.roundtrip(&mut comp);
    assert!(
        !layer_client.data.layer_configures.is_empty(),
        "initial commit with attach(null) must still send initial layer configure"
    );

    let (_lpool, lbuf) = layer_client.create_shm_buffer(1920, 40);
    layer_wl.attach(Some(&lbuf), 0, 0);
    layer_wl.commit();
    layer_client.roundtrip(&mut comp);
    app.roundtrip(&mut comp);

    assert_eq!(comp.state().core.monitors[dp1].workarea.y, 40);
    assert_eq!(comp.state().core.monitors[dp1].workarea.height, 1040);
    assert_eq!(layer_client.data.keyboard_focus.as_ref(), Some(&layer_wl));
    assert!(app.data.keyboard_focus.is_none());

    // 2. Null-buffer commit unmaps the layer surface: workarea restores and focus returns to app!
    layer_wl.attach(None, 0, 0);
    layer_wl.commit();
    layer_client.roundtrip(&mut comp);
    app.roundtrip(&mut comp);

    assert_eq!(
        comp.state().core.monitors[dp1].workarea.height,
        1080,
        "null-buffer unmap must release exclusive zone"
    );
    assert_eq!(
        app.data.keyboard_focus.as_ref(),
        Some(&app_surface),
        "null-buffer unmap must return keyboard focus to app"
    );
    assert!(layer_client.data.keyboard_focus.is_none());

    // 3. Re-map per wlr-layer-shell spec: re-set state + empty commit -> configure -> attach buffer.
    layer_surf.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    layer_surf.set_size(0, 40);
    layer_surf.set_exclusive_zone(40);
    layer_surf.set_keyboard_interactivity(ClientKeyboardInteractivity::Exclusive);
    layer_wl.commit();
    layer_client.roundtrip(&mut comp);
    layer_wl.attach(Some(&lbuf), 0, 0);
    layer_wl.commit();
    layer_client.roundtrip(&mut comp);
    app.roundtrip(&mut comp);

    assert_eq!(comp.state().core.monitors[dp1].workarea.height, 1040);
    assert_eq!(layer_client.data.keyboard_focus.as_ref(), Some(&layer_wl));

    // Unmap DP-1's layer again before testing cross-monitor Exclusive focus.
    layer_wl.attach(None, 0, 0);
    layer_wl.commit();
    layer_client.roundtrip(&mut comp);
    app.roundtrip(&mut comp);
    assert_eq!(app.data.keyboard_focus.as_ref(), Some(&app_surface));

    // 4. Cross-monitor Exclusive focus: an Exclusive layer on unfocused DP-2 takes keyboard focus.
    let mut dp2_layer_client = TestClient::connect(&mut comp);
    let qh2 = dp2_layer_client.qh();
    let dp2_wl = dp2_layer_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh2, ());
    let dp2_layer = dp2_layer_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &dp2_wl,
            Some(&dp2_layer_client.data.outputs[1]),
            ClientLayer::Top,
            "dp2-launcher".to_string(),
            &qh2,
            (),
        );
    dp2_layer.set_size(300, 200);
    dp2_layer.set_keyboard_interactivity(ClientKeyboardInteractivity::Exclusive);
    dp2_wl.commit();
    dp2_layer_client.roundtrip(&mut comp);
    let (_p2, b2) = dp2_layer_client.create_shm_buffer(300, 200);
    dp2_wl.attach(Some(&b2), 0, 0);
    dp2_wl.commit();
    dp2_layer_client.roundtrip(&mut comp);
    app.roundtrip(&mut comp);

    assert_eq!(
        dp2_layer_client.data.keyboard_focus.as_ref(),
        Some(&dp2_wl),
        "Exclusive layer on unfocused output DP-2 must receive keyboard focus"
    );

    // 5. Re-mapping the Exclusive layer on focused output DP-1 takes precedence over DP-2's!
    let _ = dp2_out;
    layer_surf.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    layer_surf.set_size(0, 40);
    layer_surf.set_exclusive_zone(40);
    layer_surf.set_keyboard_interactivity(ClientKeyboardInteractivity::Exclusive);
    layer_wl.commit();
    layer_client.roundtrip(&mut comp);
    layer_wl.attach(Some(&lbuf), 0, 0);
    layer_wl.commit();
    layer_client.roundtrip(&mut comp);
    dp2_layer_client.roundtrip(&mut comp);

    assert_eq!(
        layer_client.data.keyboard_focus.as_ref(),
        Some(&layer_wl),
        "Exclusive layer on focused monitor DP-1 must take precedence over DP-2"
    );
}

#[test]
fn xdg_activation_v1_validates_tokens_and_dismisses_popup_grabs() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Client A on workspace "1", Client B on workspace "2" (focused).
    let mut client_a = TestClient::connect(&mut comp);
    let (surf_a, _xa, _tla, _da, _fsa, _pa, _ba) =
        client_a.create_mapped_toplevel(&mut comp, "app.a", "AppA");
    client_a.roundtrip(&mut comp);

    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();

    let mut client_b = TestClient::connect(&mut comp);
    let (surf_b, xdg_b, _tlb, _db, _fsb, _pb, _bb) =
        client_b.create_mapped_toplevel(&mut comp, "app.b", "AppB");
    client_b.roundtrip(&mut comp);
    assert_eq!(client_b.data.keyboard_focus.as_ref(), Some(&surf_b));

    // 1. Unfocused Client A requests a token without serial -> rejected (activation does nothing).
    let act_a = client_a.data.xdg_activation.as_ref().unwrap().clone();
    let tok_unfocused = act_a.get_activation_token(&client_a.qh(), ());
    tok_unfocused.set_surface(&surf_a);
    tok_unfocused.commit();
    client_a.roundtrip(&mut comp);
    let token_str_unfocused = client_a.data.activation_tokens.pop().unwrap();
    act_a.activate(token_str_unfocused, &surf_a);
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert_eq!(
        client_b.data.keyboard_focus.as_ref(),
        Some(&surf_b),
        "unfocused client without serial must not steal focus via xdg_activation"
    );

    // 2. Focused Client B requests a token with a bogus serial -> rejected.
    let act_b = client_b.data.xdg_activation.as_ref().unwrap().clone();
    let seat_b = client_b.data.seat.as_ref().unwrap().clone();
    let tok_bogus = act_b.get_activation_token(&client_b.qh(), ());
    tok_bogus.set_surface(&surf_b);
    tok_bogus.set_serial(0xDEAD_BEEF, &seat_b);
    tok_bogus.commit();
    client_b.roundtrip(&mut comp);
    let token_str_bogus = client_b.data.activation_tokens.pop().unwrap();
    act_b.activate(token_str_bogus, &surf_a);
    client_b.roundtrip(&mut comp);
    assert_eq!(
        client_b.data.keyboard_focus.as_ref(),
        Some(&surf_b),
        "bogus input serial must not activate another window"
    );

    // 3. Deliver a real click to Client B, open a grabbed xdg_popup on Client B, then activate
    // Client A using a valid token -> must dismiss the popup grab (popup_done) and focus Client A!
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((300.0, 300.0)),
        InputTime::from_millis(10),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(11),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(12),
    );
    client_b.roundtrip(&mut comp);
    let valid_serial = client_b.data.last_pointer_button_serial.unwrap();

    // Create and grab a popup on Client B.
    let qh_b = client_b.qh();
    let pos = client_b
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .create_positioner(&qh_b, ());
    pos.set_size(120, 80);
    pos.set_anchor_rect(10, 10, 10, 10);
    let popup_wl = client_b
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_b, ());
    let popup_xdg = client_b
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&popup_wl, &qh_b, true);
    let popup = popup_xdg.get_popup(Some(&xdg_b), &pos, &qh_b, ());
    popup.grab(&seat_b, valid_serial);
    popup_wl.commit();
    client_b.roundtrip(&mut comp);
    let (_pp, pb) = client_b.create_shm_buffer(120, 80);
    popup_wl.attach(Some(&pb), 0, 0);
    popup_wl.commit();
    client_b.roundtrip(&mut comp);
    assert_eq!(comp.state().focus_arbiter.popup_grab_stack.len(), 1);

    // Create a valid activation token from Client B with valid_serial and activate Client A.
    let tok_valid = act_b.get_activation_token(&qh_b, ());
    tok_valid.set_surface(&surf_b);
    tok_valid.set_serial(valid_serial, &seat_b);
    tok_valid.commit();
    client_b.roundtrip(&mut comp);
    let token_str_valid = client_b.data.activation_tokens.pop().unwrap();

    act_a.activate(token_str_valid, &surf_a);
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    assert!(
        client_b.data.popup_done_count >= 1,
        "valid xdg_activation must dismiss active popup grabs with popup_done"
    );
    assert!(comp.state().focus_arbiter.popup_grab_stack.is_empty());
    assert_eq!(
        client_a.data.keyboard_focus.as_ref(),
        Some(&surf_a),
        "valid xdg_activation token must switch workspace and focus target window"
    );
}

#[test]
fn pointer_constraints_live_set_region_reclamps_pointer_immediately() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (800, 600), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (surface, _xdg, _tl, _deco, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app.game", "Game");
    client.roundtrip(&mut comp);

    // Move pointer to (350, 250) inside the window so it has both keyboard & pointer focus.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((350.0, 250.0)),
        InputTime::from_millis(10),
    );
    client.roundtrip(&mut comp);

    let pc = client
        .data
        .pointer_constraints
        .as_ref()
        .expect("zwp_pointer_constraints_v1 must be bound")
        .clone();
    let wl_ptr = client.data.pointer.as_ref().unwrap().clone();
    let wl_comp = client.data.compositor.as_ref().unwrap().clone();
    let qh = client.qh();

    // Initial confinement region [0..400, 0..300) contains (350, 250).
    let r1 = wl_comp.create_region(&qh, ());
    r1.add(0, 0, 400, 300);
    let confined = pc.confine_pointer(
        &surface,
        &wl_ptr,
        Some(&r1),
        ConstraintLifetime::Persistent,
        &qh,
        (),
    );
    surface.commit();
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.pointer_confined_count, 1,
        "confined pointer constraint must activate immediately"
    );

    // Shrink confinement region live to [50..200, 50..150) without moving the pointer!
    client.data.pointer_motion_coords.clear();
    let r2 = wl_comp.create_region(&qh, ());
    r2.add(50, 50, 150, 100);
    confined.set_region(Some(&r2));
    surface.commit();
    client.roundtrip(&mut comp);

    let loc = comp.state().pointer.location;
    assert!(
        (50.0..200.0).contains(&loc.x) && (50.0..150.0).contains(&loc.y),
        "live set_region must immediately re-clamp pointer inside [50..200, 50..150), got {loc:?}"
    );
    let last_motion = client
        .data
        .pointer_motion_coords
        .last()
        .copied()
        .expect("live set_region re-clamp must deliver wl_pointer.motion");
    assert!(
        (50.0..200.0).contains(&last_motion.0) && (50.0..150.0).contains(&last_motion.1),
        "delivered wl_pointer.motion must be inside new region, got {last_motion:?}"
    );
}

#[test]
fn ext_workspace_v1_multi_monitor_active_and_immutable_id_across_rename() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let dp2 = comp.add_output("DP-2", (1920, 1080), 1.0, (1920, 0));

    let mut bar = TestClient::connect(&mut comp);
    bar.roundtrip(&mut comp);

    // Each connected monitor gets its own workspace group bound to that output.
    assert_eq!(
        bar.data.ext_workspace_groups.len(),
        2,
        "each monitor must have its own ext_workspace_group_handle_v1"
    );
    assert_eq!(bar.data.ext_workspace_group_outputs, 2);

    let g1_id = bar.data.ext_workspace_groups[0].id().protocol_id();
    let g2_id = bar.data.ext_workspace_groups[1].id().protocol_id();

    let group_states = |bar: &TestClient, gid: u32| -> HashMap<String, ExtWorkspaceState> {
        bar.data
            .ext_workspace_group_members
            .get(&gid)
            .into_iter()
            .flatten()
            .filter_map(|pid| bar.data.ext_workspaces.get(pid))
            .filter(|(_, _, _, removed)| !removed)
            .map(|(_, name, st, _)| (name.clone(), *st))
            .collect()
    };

    // DP-1's group marks only "1" as Active; DP-2's group marks only "2" as Active.
    let g1_states = group_states(&bar, g1_id);
    assert_eq!(g1_states.get("1"), Some(&ExtWorkspaceState::Active));
    assert_eq!(g1_states.get("2"), Some(&ExtWorkspaceState::empty()));

    let g2_states = group_states(&bar, g2_id);
    assert_eq!(g2_states.get("1"), Some(&ExtWorkspaceState::empty()));
    assert_eq!(g2_states.get("2"), Some(&ExtWorkspaceState::Active));

    // Every workspace handle across both groups must have a unique, stable 'ws-...' id.
    let unique_ids: HashSet<String> = bar.data.ext_workspace_ids.values().cloned().collect();
    assert_eq!(
        unique_ids.len(),
        4,
        "each (monitor, workspace) handle must advertise a globally unique id"
    );
    for id_str in &unique_ids {
        assert!(
            id_str.starts_with("ws-"),
            "workspace id must use 'ws-<mon>-<ws>' format, got '{id_str}'"
        );
    }

    let ws1_dp1_pid = bar.data.ext_workspace_group_members[&g1_id]
        .iter()
        .copied()
        .find(|pid| bar.data.ext_workspaces[pid].1 == "1")
        .expect("workspace 1 handle on DP-1 must exist");
    let ws1_dp2_pid = bar.data.ext_workspace_group_members[&g2_id]
        .iter()
        .copied()
        .find(|pid| bar.data.ext_workspaces[pid].1 == "1")
        .expect("workspace 1 handle on DP-2 must exist");
    let initial_id_dp1 = bar.data.ext_workspace_ids[&ws1_dp1_pid].clone();
    let initial_id_dp2 = bar.data.ext_workspace_ids[&ws1_dp2_pid].clone();
    assert_ne!(initial_id_dp1, initial_id_dp2);

    // Rename workspace "1" -> "code" and sync ext_workspace_v1.
    let ws1_core_id = comp
        .state()
        .core
        .workspaces
        .iter()
        .find(|(_, ws)| ws.name == "1")
        .map(|(id, _)| id)
        .unwrap();
    comp.state_mut().core.workspaces[ws1_core_id].name = "code".to_string();
    leaf::handlers::ext_workspace::sync_ext_workspaces(comp.state_mut());
    bar.roundtrip(&mut comp);

    assert_eq!(bar.data.ext_workspaces[&ws1_dp1_pid].1, "code");
    assert_eq!(bar.data.ext_workspaces[&ws1_dp2_pid].1, "code");
    assert_eq!(
        bar.data.ext_workspace_ids.get(&ws1_dp1_pid),
        Some(&initial_id_dp1),
        "ext_workspace_handle_v1.id must remain immutable across workspace rename"
    );
    assert_eq!(
        bar.data.ext_workspace_ids.get(&ws1_dp2_pid),
        Some(&initial_id_dp2),
        "ext_workspace_handle_v1.id must remain immutable across workspace rename"
    );

    // Clicking "code" on DP-2's bar while DP-1 is focused must focus DP-2 and swap "code" onto DP-2.
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));
    let ws_code_dp2_handle = bar.data.ext_workspaces[&ws1_dp2_pid].0.clone();
    ws_code_dp2_handle.activate();
    bar.data.ext_workspace_manager.as_ref().unwrap().commit();
    bar.roundtrip(&mut comp);

    assert_eq!(comp.state().core.focused_monitor, Some(dp2));
    let g1_after = group_states(&bar, g1_id);
    assert_eq!(g1_after.get("2"), Some(&ExtWorkspaceState::Active));
    assert_eq!(g1_after.get("code"), Some(&ExtWorkspaceState::empty()));
    let g2_after = group_states(&bar, g2_id);
    assert_eq!(g2_after.get("code"), Some(&ExtWorkspaceState::Active));
    assert_eq!(g2_after.get("2"), Some(&ExtWorkspaceState::empty()));

    // Disconnecting DP-2 must remove DP-2's group and handles cleanly.
    comp.remove_output(dp2);
    bar.roundtrip(&mut comp);
    assert!(
        bar.data.ext_workspace_group_removed.contains(&g2_id),
        "disconnected monitor's workspace group must receive Removed"
    );
    assert!(
        !bar.data.ext_workspace_group_removed.contains(&g1_id),
        "remaining monitor's workspace group must stay live"
    );
    assert_eq!(bar.data.ext_workspace_group_outputs, 1);
}

#[test]
fn wp_presentation_global_bind_and_feedback_lifecycle() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    client.roundtrip(&mut comp);

    assert!(
        client.data.globals.contains("wp_presentation"),
        "wp_presentation global must be advertised"
    );
    let expected_clk = comp.state().clock.id() as u32;
    assert_eq!(
        client.data.presentation_clock_id,
        Some(expected_clk),
        "wp_presentation.clock_id must match compositor monotonic clock"
    );

    let (surface, _xdg_surf, _toplevel, _dec, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app", "App");
    let presentation = client
        .data
        .presentation
        .clone()
        .expect("wp_presentation must be bound");

    // 1. Presented lifecycle: request feedback, commit, take via take_output_presentation_feedback,
    //    and mark presented with Vsync | HwClock | HwCompletion.
    let _fb1 = presentation.feedback(&surface, &client.qh(), ());
    surface.commit();
    client.roundtrip(&mut comp);

    let layout = comp.state().cached_layout(dp1);
    let mut out_fb = render::take_output_presentation_feedback(
        comp.state(),
        dp1,
        layout.as_deref(),
        &RenderElementStates::default(),
    )
    .expect("take_output_presentation_feedback must return feedback for active output");
    out_fb.presented(
        comp.state().clock.now(),
        Refresh::Fixed(Duration::from_nanos(16_666_666)),
        42,
        server_presentation_feedback::Kind::Vsync
            | server_presentation_feedback::Kind::HwClock
            | server_presentation_feedback::Kind::HwCompletion,
    );
    client.roundtrip(&mut comp);

    assert_eq!(client.data.presentation_sync_outputs, 1);
    assert_eq!(client.data.presentation_presented.len(), 1);
    let (refresh_ns, seq, flags) = client.data.presentation_presented[0];
    assert_eq!(refresh_ns, 16_666_666);
    assert_eq!(seq, 42);
    assert!(flags.contains(wp_presentation_feedback::Kind::Vsync));
    assert!(flags.contains(wp_presentation_feedback::Kind::HwClock));
    assert!(flags.contains(wp_presentation_feedback::Kind::HwCompletion));
    assert_eq!(client.data.presentation_discarded, 0);

    // 2. Discarded lifecycle: request feedback, commit, take and discard.
    let _fb2 = presentation.feedback(&surface, &client.qh(), ());
    surface.commit();
    client.roundtrip(&mut comp);

    let mut out_fb2 = render::take_output_presentation_feedback(
        comp.state(),
        dp1,
        layout.as_deref(),
        &RenderElementStates::default(),
    )
    .expect("take_output_presentation_feedback must return feedback");
    out_fb2.discarded();
    client.roundtrip(&mut comp);

    assert_eq!(client.data.presentation_discarded, 1);
}

#[test]
fn occluded_window_and_layer_commits_skip_redraw_requested() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client_a = TestClient::connect(&mut comp);
    let mut client_b = TestClient::connect(&mut comp);
    let mut layer_client = TestClient::connect(&mut comp);

    let (surf_a, _xs_a, _tl_a, _da, _fa, _pa, buf_a) =
        client_a.create_mapped_toplevel(&mut comp, "win-a", "A");
    let (surf_b, _xs_b, _tl_b, _db, _fb, _pb, buf_b) =
        client_b.create_mapped_toplevel(&mut comp, "win-b", "B");

    // Map a Top layer and an Overlay layer.
    let map_layer = |client: &mut TestClient, comp: &mut HeadlessCompositor, layer: ClientLayer| {
        let wl_comp = client.data.compositor.as_ref().unwrap().clone();
        let ls = client.data.layer_shell.as_ref().unwrap().clone();
        let qh = client.qh();
        let surf = wl_comp.create_surface(&qh, ());
        let layer_surf =
            ls.get_layer_surface(&surf, None, layer, "occlude-test".to_string(), &qh, ());
        layer_surf.set_anchor(LayerAnchor::Top | LayerAnchor::Left);
        layer_surf.set_size(200, 40);
        surf.commit();
        client.roundtrip(comp);

        let (pool, buf) = create_shm_buffer(client.data.shm.as_ref().unwrap(), &qh, 200, 40);
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, 200, 40);
        surf.commit();
        client.roundtrip(comp);
        (surf, layer_surf, pool, buf)
    };

    let (top_surf, top_ls, _top_p, top_buf) =
        map_layer(&mut layer_client, &mut comp, ClientLayer::Top);
    let (overlay_surf, overlay_ls, _ov_p, ov_buf) =
        map_layer(&mut layer_client, &mut comp, ClientLayer::Overlay);

    // 1. Monocle mode: focused window (win-b) is visible; win-a is occluded.
    comp.state_mut()
        .apply_core_action(CoreAction::SetLayout {
            selection: LayoutSelection::Monocle,
        })
        .unwrap();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    comp.state_mut().redraw_requested.clear();
    surf_a.attach(Some(&buf_a), 0, 0);
    surf_a.damage_buffer(0, 0, 100, 100);
    surf_a.commit();
    client_a.roundtrip(&mut comp);
    assert!(
        !comp.state().redraw_requested.contains(&dp1),
        "commit on monocle-occluded window must NOT schedule redraw"
    );

    surf_b.attach(Some(&buf_b), 0, 0);
    surf_b.damage_buffer(0, 0, 100, 100);
    surf_b.commit();
    client_b.roundtrip(&mut comp);
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "commit on visible monocle window must schedule redraw"
    );

    // 2. Fullscreen mode on win-b: win-a and Top layer are occluded; Overlay layer is visible.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    client_b.roundtrip(&mut comp);

    // Occluded window commit skips redraw.
    comp.state_mut().redraw_requested.clear();
    surf_a.attach(Some(&buf_a), 0, 0);
    surf_a.damage_buffer(0, 0, 100, 100);
    surf_a.commit();
    client_a.roundtrip(&mut comp);
    assert!(
        !comp.state().redraw_requested.contains(&dp1),
        "commit on fullscreen-occluded window must NOT schedule redraw"
    );

    // Top layer commit while fullscreen skips redraw.
    comp.state_mut().redraw_requested.clear();
    top_surf.attach(Some(&top_buf), 0, 0);
    top_surf.damage_buffer(0, 0, 200, 40);
    top_surf.commit();
    layer_client.roundtrip(&mut comp);
    assert!(
        !comp.state().redraw_requested.contains(&dp1),
        "commit on Top layer during fullscreen must NOT schedule redraw"
    );

    // Overlay layer commit while fullscreen DOES schedule redraw.
    comp.state_mut().redraw_requested.clear();
    overlay_surf.attach(Some(&ov_buf), 0, 0);
    overlay_surf.damage_buffer(0, 0, 200, 40);
    overlay_surf.commit();
    layer_client.roundtrip(&mut comp);
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "commit on Overlay layer during fullscreen must schedule redraw"
    );

    // Overlay -> Top transition while fullscreen MUST schedule redraw to clear old overlay pixels.
    comp.state_mut().redraw_requested.clear();
    overlay_ls.set_layer(ClientLayer::Top);
    overlay_surf.commit();
    layer_client.roundtrip(&mut comp);
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "Overlay -> Top layer transition while fullscreen must schedule redraw"
    );

    // Subsequent commit on the now-Top layer while fullscreen skips redraw.
    comp.state_mut().redraw_requested.clear();
    overlay_surf.attach(Some(&ov_buf), 0, 0);
    overlay_surf.damage_buffer(0, 0, 200, 40);
    overlay_surf.commit();
    layer_client.roundtrip(&mut comp);
    assert!(
        !comp.state().redraw_requested.contains(&dp1),
        "commit on layer after Overlay -> Top transition while fullscreen must NOT schedule redraw"
    );

    // Destroying a Top layer while fullscreen skips redraw.
    comp.state_mut().redraw_requested.clear();
    top_ls.destroy();
    top_surf.destroy();
    layer_client.roundtrip(&mut comp);
    assert!(
        !comp.state().redraw_requested.contains(&dp1),
        "destroying occluded Top layer while fullscreen must NOT schedule redraw"
    );
}

#[test]
fn fallback_frame_callbacks_throttle_occluded_at_1hz() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client_a = TestClient::connect(&mut comp);
    let mut client_b = TestClient::connect(&mut comp);

    let (surf_a, _xs_a, _tl_a, _da, _fa, _pa, _ba) =
        client_a.create_mapped_toplevel(&mut comp, "occluded", "Occluded");
    let (_surf_b, _xs_b, _tl_b, _db, _fb, _pb, _bb) =
        client_b.create_mapped_toplevel(&mut comp, "fullscreen", "Fullscreen");

    // Fullscreen win-b so win-a is occluded.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    client_b.roundtrip(&mut comp);

    let active_monitors: HashSet<_> = [dp1].into_iter().collect();
    let fallback_output = Output::new(
        "leaf-fallback".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "leaf".into(),
            model: "fallback".into(),
            serial_number: "0".into(),
        },
    );

    // First fallback tick at t=1000ms delivers the initial callback to occluded win-a.
    let _cb1 = surf_a.frame(&client_a.qh(), ());
    surf_a.commit();
    client_a.roundtrip(&mut comp);
    render::send_fallback_frame_callbacks(
        comp.state(),
        &active_monitors,
        &fallback_output,
        Duration::from_millis(1000),
    );
    client_a.roundtrip(&mut comp);
    assert_eq!(
        client_a.data.frame_done_count, 1,
        "occluded window must receive initial fallback frame callback"
    );

    // Request a second callback; a tick only 500ms later (< 950ms throttle) must NOT deliver.
    let _cb2 = surf_a.frame(&client_a.qh(), ());
    surf_a.commit();
    client_a.roundtrip(&mut comp);
    render::send_fallback_frame_callbacks(
        comp.state(),
        &active_monitors,
        &fallback_output,
        Duration::from_millis(1500),
    );
    client_a.roundtrip(&mut comp);
    assert_eq!(
        client_a.data.frame_done_count, 1,
        "occluded window fallback callback must be throttled below 950ms"
    );

    // Tick at t=2000ms (+1000ms >= 950ms throttle) DOES deliver the 1 Hz callback.
    render::send_fallback_frame_callbacks(
        comp.state(),
        &active_monitors,
        &fallback_output,
        Duration::from_millis(2000),
    );
    client_a.roundtrip(&mut comp);
    assert_eq!(
        client_a.data.frame_done_count, 2,
        "occluded window must receive fallback frame callback once 1 Hz interval elapses"
    );
}

impl Dispatch<ExtForeignToplevelListV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _proxy: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } => {
                let id = toplevel.id().protocol_id();
                state.ext_foreign_toplevels.insert(
                    id,
                    ExtForeignToplevelRecord {
                        handle: toplevel,
                        identifier: String::new(),
                        title: String::new(),
                        app_id: String::new(),
                        done_count: 0,
                        closed: false,
                    },
                );
            }
            ext_foreign_toplevel_list_v1::Event::Finished => {
                state.ext_foreign_toplevel_finished = true;
            }
            _ => {}
        }
    }

    event_created_child!(ClientData, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        proxy: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let id = proxy.id().protocol_id();
        let entry =
            state
                .ext_foreign_toplevels
                .entry(id)
                .or_insert_with(|| ExtForeignToplevelRecord {
                    handle: proxy.clone(),
                    identifier: String::new(),
                    title: String::new(),
                    app_id: String::new(),
                    done_count: 0,
                    closed: false,
                });
        match event {
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                entry.identifier = identifier;
            }
            ext_foreign_toplevel_handle_v1::Event::Title { title } => {
                entry.title = title;
            }
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                entry.app_id = app_id;
            }
            ext_foreign_toplevel_handle_v1::Event::Done => {
                entry.done_count += 1;
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                entry.closed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } => {
                let id = toplevel.id().protocol_id();
                state.wlr_foreign_toplevels.insert(
                    id,
                    WlrForeignToplevelRecord {
                        handle: toplevel,
                        title: String::new(),
                        app_id: String::new(),
                        states: Vec::new(),
                        outputs: HashSet::new(),
                        output_enter_count: 0,
                        output_leave_count: 0,
                        done_count: 0,
                        closed: false,
                    },
                );
            }
            zwlr_foreign_toplevel_manager_v1::Event::Finished => {
                state.wlr_foreign_toplevel_finished = true;
            }
            _ => {}
        }
    }

    event_created_child!(ClientData, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        proxy: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let id = proxy.id().protocol_id();
        let entry =
            state
                .wlr_foreign_toplevels
                .entry(id)
                .or_insert_with(|| WlrForeignToplevelRecord {
                    handle: proxy.clone(),
                    title: String::new(),
                    app_id: String::new(),
                    states: Vec::new(),
                    outputs: HashSet::new(),
                    output_enter_count: 0,
                    output_leave_count: 0,
                    done_count: 0,
                    closed: false,
                });
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => {
                entry.title = title;
            }
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                entry.app_id = app_id;
            }
            zwlr_foreign_toplevel_handle_v1::Event::OutputEnter { output } => {
                entry.outputs.insert(output.id().protocol_id());
                entry.output_enter_count += 1;
            }
            zwlr_foreign_toplevel_handle_v1::Event::OutputLeave { output } => {
                entry.outputs.remove(&output.id().protocol_id());
                entry.output_leave_count += 1;
            }
            zwlr_foreign_toplevel_handle_v1::Event::State { state: raw } => {
                entry.states = raw
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .filter_map(|chunk| WlrForeignState::try_from(u32::from_ne_bytes(chunk)).ok())
                    .collect();
            }
            zwlr_foreign_toplevel_handle_v1::Event::Done => {
                entry.done_count += 1;
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                entry.closed = true;
            }
            _ => {}
        }
    }
}

#[test]
fn ext_foreign_toplevel_list_lifecycle_updates_and_late_binding() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut observer = TestClient::connect(&mut comp);
    assert!(
        observer.data.ext_foreign_toplevel_list.is_some(),
        "ext_foreign_toplevel_list_v1 global must be advertised"
    );
    assert!(observer.data.ext_foreign_toplevels.is_empty());

    // 1. A pending (unmapped) toplevel after initial empty commit must NOT be announced.
    let mut app = TestClient::connect(&mut comp);
    let qh = app.qh();
    let pending_surf = app
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let pending_xs = app
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&pending_surf, &qh, false);
    let pending_tl = pending_xs.get_toplevel(&qh, ());
    pending_tl.set_app_id("pending.app".to_string());
    pending_tl.set_title("Pending Window".to_string());
    pending_surf.commit();
    app.roundtrip(&mut comp);
    observer.roundtrip(&mut comp);
    assert!(
        observer.data.ext_foreign_toplevels.is_empty(),
        "pending (unmapped) toplevel must not leak to ext_foreign_toplevel_list_v1"
    );

    // 2. Map a real window -> announced with identifier, title, app_id, done.
    let (surf_a, xs_a, tl_a, dec_a, _file_a, _pool_a, _buf_a) =
        app.create_mapped_toplevel(&mut comp, "org.leaf.term", "Initial Title");
    observer.roundtrip(&mut comp);
    assert_eq!(observer.data.ext_foreign_toplevels.len(), 1);
    let rec_id = *observer.data.ext_foreign_toplevels.keys().next().unwrap();
    {
        let rec = &observer.data.ext_foreign_toplevels[&rec_id];
        assert!(!rec.identifier.is_empty());
        assert_eq!(rec.title, "Initial Title");
        assert_eq!(rec.app_id, "org.leaf.term");
        assert_eq!(rec.done_count, 1);
        assert!(!rec.closed);
    }

    // 3. Updating title and app_id propagates + sends done.
    tl_a.set_title("Updated Title".to_string());
    tl_a.set_app_id("org.leaf.term.v2".to_string());
    surf_a.commit();
    app.roundtrip(&mut comp);
    observer.roundtrip(&mut comp);
    {
        let rec = &observer.data.ext_foreign_toplevels[&rec_id];
        assert_eq!(rec.title, "Updated Title");
        assert_eq!(rec.app_id, "org.leaf.term.v2");
        assert!(rec.done_count >= 2);
    }

    // 4. Late-binding client receives the active window (and NOT the pending toplevel).
    let late_observer = TestClient::connect(&mut comp);
    assert_eq!(
        late_observer.data.ext_foreign_toplevels.len(),
        1,
        "late-binding ext_foreign_toplevel_list_v1 client must receive only active windows"
    );
    let late_rec = late_observer
        .data
        .ext_foreign_toplevels
        .values()
        .next()
        .unwrap();
    assert_eq!(late_rec.title, "Updated Title");
    assert_eq!(late_rec.app_id, "org.leaf.term.v2");
    assert!(!late_rec.identifier.is_empty());
    assert_eq!(late_rec.done_count, 1);

    // 5. Destroying the mapped window emits `closed` and removes it cleanly.
    dec_a.destroy();
    tl_a.destroy();
    xs_a.destroy();
    surf_a.destroy();
    app.roundtrip(&mut comp);
    observer.roundtrip(&mut comp);
    assert!(
        observer.data.ext_foreign_toplevels[&rec_id].closed,
        "destroying mapped window must emit closed on ext_foreign_toplevel_handle_v1"
    );
    observer.data.ext_foreign_toplevels[&rec_id]
        .handle
        .destroy();

    // A subsequent late-binding client sees 0 active windows (no dangling handles).
    let after_close_observer = TestClient::connect(&mut comp);
    assert!(
        after_close_observer.data.ext_foreign_toplevels.is_empty(),
        "unmapped window must not leave dangling ext_foreign_toplevel handles"
    );

    // Clean up pending toplevel and stop list.
    pending_tl.destroy();
    pending_xs.destroy();
    pending_surf.destroy();
    observer
        .data
        .ext_foreign_toplevel_list
        .as_ref()
        .unwrap()
        .stop();
    observer.roundtrip(&mut comp);
    assert!(observer.data.ext_foreign_toplevel_finished);
}

#[test]
fn wlr_foreign_toplevel_management_lifecycle_outputs_actions_and_session_lock() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    comp.add_output("DP-2", (1920, 1080), 1.0, (1920, 0));

    let mut bar = TestClient::connect(&mut comp);
    assert!(
        bar.data.wlr_foreign_toplevel_manager.is_some(),
        "zwlr_foreign_toplevel_manager_v1 global must be advertised"
    );
    assert_eq!(bar.data.outputs.len(), 2);

    // 1. Pending (unmapped) toplevel must NOT be announced.
    let mut app_a = TestClient::connect(&mut comp);
    let qh_a = app_a.qh();
    let pending_surf = app_a
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_a, ());
    let pending_xs =
        app_a
            .data
            .wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&pending_surf, &qh_a, false);
    let pending_tl = pending_xs.get_toplevel(&qh_a, ());
    pending_tl.set_title("Pending".to_string());
    pending_surf.commit();
    app_a.roundtrip(&mut comp);
    bar.roundtrip(&mut comp);
    assert!(
        bar.data.wlr_foreign_toplevels.is_empty(),
        "pending toplevel must not leak to zwlr_foreign_toplevel_management_v1"
    );

    // 2. Map window A on DP-1 (workspace 1).
    let (surf_a, xs_a, tl_a, dec_a, _file_a, _pool_a, _buf_a) =
        app_a.create_mapped_toplevel(&mut comp, "app.alpha", "Alpha");
    bar.roundtrip(&mut comp);
    assert_eq!(bar.data.wlr_foreign_toplevels.len(), 1);
    let handle_a_id = *bar.data.wlr_foreign_toplevels.keys().next().unwrap();
    {
        let rec = &bar.data.wlr_foreign_toplevels[&handle_a_id];
        assert_eq!(rec.title, "Alpha");
        assert_eq!(rec.app_id, "app.alpha");
        assert!(rec.states.contains(&WlrForeignState::Activated));
        assert!(!rec.states.contains(&WlrForeignState::Fullscreen));
        assert!(!rec.states.contains(&WlrForeignState::Maximized));
        assert_eq!(rec.outputs.len(), 1);
        assert_eq!(rec.output_enter_count, 1);
        assert_eq!(rec.done_count, 1);
    }

    // 3. Title/app_id updates & monocle -> Maximized state.
    tl_a.set_title("Alpha Renamed".to_string());
    surf_a.commit();
    app_a.roundtrip(&mut comp);
    bar.roundtrip(&mut comp);
    assert_eq!(
        bar.data.wlr_foreign_toplevels[&handle_a_id].title,
        "Alpha Renamed"
    );

    comp.state_mut()
        .apply_core_action(CoreAction::SetLayout {
            selection: LayoutSelection::Monocle,
        })
        .unwrap();
    bar.roundtrip(&mut comp);
    assert!(
        bar.data.wlr_foreign_toplevels[&handle_a_id]
            .states
            .contains(&WlrForeignState::Maximized),
        "monocle layout must advertise State::Maximized on tiled toplevel"
    );
    comp.state_mut()
        .apply_core_action(CoreAction::SetLayout {
            selection: LayoutSelection::Tiled,
        })
        .unwrap();
    bar.roundtrip(&mut comp);
    assert!(
        !bar.data.wlr_foreign_toplevels[&handle_a_id]
            .states
            .contains(&WlrForeignState::Maximized)
    );

    // 4. set_fullscreen / unset_fullscreen actions + graceful no-op requests.
    let handle_a = bar.data.wlr_foreign_toplevels[&handle_a_id].handle.clone();
    handle_a.set_maximized();
    handle_a.unset_maximized();
    handle_a.set_minimized();
    handle_a.unset_minimized();
    let bar_surf = bar
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&bar.qh(), ());
    handle_a.set_rectangle(&bar_surf, 0, 0, 100, 24);
    handle_a.set_fullscreen(None);
    bar.roundtrip(&mut comp);
    assert!(
        bar.data.wlr_foreign_toplevels[&handle_a_id]
            .states
            .contains(&WlrForeignState::Fullscreen),
        "set_fullscreen must set State::Fullscreen"
    );

    handle_a.unset_fullscreen();
    bar.roundtrip(&mut comp);
    assert!(
        !bar.data.wlr_foreign_toplevels[&handle_a_id]
            .states
            .contains(&WlrForeignState::Fullscreen),
        "unset_fullscreen must clear State::Fullscreen"
    );

    // 5. Switch DP-1 away to workspace "3" -> window A leaves its output (`output_leave`),
    //    then map window B on workspace "3" so window B is active and window A is unviewed.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "3".to_string(),
        })
        .unwrap();
    bar.roundtrip(&mut comp);
    {
        let rec_a = &bar.data.wlr_foreign_toplevels[&handle_a_id];
        assert!(
            rec_a.outputs.is_empty(),
            "switching workspace away must emit output_leave for unviewed window"
        );
        assert!(rec_a.output_leave_count >= 1);
    }

    let mut app_b = TestClient::connect(&mut comp);
    let (surf_b, _xs_b, tl_b, _dec_b, _file_b, _pool_b, _buf_b) =
        app_b.create_mapped_toplevel(&mut comp, "app.beta", "Beta");
    bar.roundtrip(&mut comp);
    assert_eq!(bar.data.wlr_foreign_toplevels.len(), 2);
    let handle_b_id = *bar
        .data
        .wlr_foreign_toplevels
        .keys()
        .find(|&&id| id != handle_a_id)
        .unwrap();
    assert!(
        bar.data.wlr_foreign_toplevels[&handle_b_id]
            .states
            .contains(&WlrForeignState::Activated)
    );
    assert!(
        !bar.data.wlr_foreign_toplevels[&handle_a_id]
            .states
            .contains(&WlrForeignState::Activated)
    );

    // 6. Late-binding wlr client receives both active windows (and not pending_tl).
    let late_bar = TestClient::connect(&mut comp);
    assert_eq!(
        late_bar.data.wlr_foreign_toplevels.len(),
        2,
        "late-binding zwlr_foreign_toplevel_manager_v1 client must receive all active windows"
    );

    // 7. `activate` on unviewed window A brings its workspace back into view, re-emits
    //    `output_enter`, and focuses window A.
    let seat = bar.data.seat.as_ref().unwrap().clone();
    handle_a.activate(&seat);
    bar.roundtrip(&mut comp);
    {
        let rec_a = &bar.data.wlr_foreign_toplevels[&handle_a_id];
        assert!(
            rec_a.states.contains(&WlrForeignState::Activated),
            "activate must focus target window"
        );
        assert_eq!(
            rec_a.outputs.len(),
            1,
            "activate on unviewed window must bring workspace into view and emit output_enter"
        );
    }

    // 8. Session-lock security invariant: while locked, mutating requests (`activate`,
    //    `set_fullscreen`, `close`) are ignored.
    let mut locker = TestClient::connect(&mut comp);
    let lock = locker
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&locker.qh(), ());
    locker.roundtrip(&mut comp);
    bar.roundtrip(&mut comp);
    assert!(locker.data.lock_locked);

    let handle_b = bar.data.wlr_foreign_toplevels[&handle_b_id].handle.clone();
    handle_b.activate(&seat);
    handle_a.set_fullscreen(None);
    handle_a.close();
    bar.roundtrip(&mut comp);
    app_a.roundtrip(&mut comp);
    assert_eq!(
        app_a.data.toplevel_close_count, 0,
        "close must be ignored while session is locked"
    );
    assert!(
        !comp
            .state()
            .core
            .workspaces
            .values()
            .any(|ws| ws.fullscreen.is_some()),
        "set_fullscreen must be ignored while session is locked"
    );

    // Unlock session and verify `close` now delivers `xdg_toplevel.close`.
    lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);
    bar.roundtrip(&mut comp);
    assert!(
        bar.data.wlr_foreign_toplevels[&handle_a_id]
            .states
            .contains(&WlrForeignState::Activated),
        "activate while locked must not have changed focused window"
    );

    handle_a.close();
    bar.roundtrip(&mut comp);
    app_a.roundtrip(&mut comp);
    assert_eq!(
        app_a.data.toplevel_close_count, 1,
        "close request must send xdg_toplevel.close once unlocked"
    );

    // 9. Client destroying a handle for a still-mapped window must NOT re-announce it on
    //    subsequent syncs (title update / focus change).
    let handles_before_destroy = bar.data.wlr_foreign_toplevels.len();
    handle_b.destroy();
    bar.roundtrip(&mut comp);
    tl_b.set_title("Beta Still Mapped".to_string());
    surf_b.commit();
    app_b.roundtrip(&mut comp);
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "3".to_string(),
        })
        .unwrap();
    bar.roundtrip(&mut comp);
    assert_eq!(
        bar.data.wlr_foreign_toplevels.len(),
        handles_before_destroy,
        "client-destroyed zwlr_foreign_toplevel_handle_v1 must not be re-announced on subsequent syncs"
    );

    // 10. Destroy window A -> `closed` emitted; `stop()` -> `finished` emitted.
    dec_a.destroy();
    tl_a.destroy();
    xs_a.destroy();
    surf_a.destroy();
    app_a.roundtrip(&mut comp);
    bar.roundtrip(&mut comp);
    assert!(
        bar.data.wlr_foreign_toplevels[&handle_a_id].closed,
        "destroying window A must emit closed on zwlr_foreign_toplevel_handle_v1"
    );

    pending_tl.destroy();
    pending_xs.destroy();
    pending_surf.destroy();
    bar_surf.destroy();
    bar.data
        .wlr_foreign_toplevel_manager
        .as_ref()
        .unwrap()
        .stop();
    bar.roundtrip(&mut comp);
    assert!(bar.data.wlr_foreign_toplevel_finished);
}

#[derive(Default)]
struct GammaClientData {
    gamma_manager: Option<ZwlrGammaControlManagerV1>,
    outputs: Vec<WlOutput>,
    output_names: HashMap<u32, String>,
    gamma_sizes: Vec<u32>,
    failed_count: usize,
}

impl Dispatch<WlRegistry, ()> for GammaClientData {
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
                "zwlr_gamma_control_manager_v1" => {
                    state.gamma_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => {
                    let out = registry.bind(name, version.min(4), qh, name);
                    state.outputs.push(out);
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlOutput, u32> for GammaClientData {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        &global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            state.output_names.insert(global_name, name);
        }
    }
}

delegate_noop!(GammaClientData: ignore ZwlrGammaControlManagerV1);

impl Dispatch<ZwlrGammaControlV1, ()> for GammaClientData {
    fn event(
        state: &mut Self,
        _: &ZwlrGammaControlV1,
        event: zwlr_gamma_control_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_gamma_control_v1::Event::GammaSize { size } => {
                state.gamma_sizes.push(size);
            }
            zwlr_gamma_control_v1::Event::Failed => {
                state.failed_count += 1;
            }
            _ => {}
        }
    }
}

struct GammaClient {
    conn: Connection,
    queue: EventQueue<GammaClientData>,
    qh: QueueHandle<GammaClientData>,
    data: GammaClientData,
}

impl GammaClient {
    fn connect(comp: &mut HeadlessCompositor) -> Self {
        let stream = comp.connect_client().expect("connect gamma client");
        let conn = Connection::from_socket(stream).expect("Connection::from_socket");
        let mut queue = conn.new_event_queue::<GammaClientData>();
        let qh = queue.handle();
        let mut data = GammaClientData::default();
        let _registry = conn.display().get_registry(&qh, ());
        roundtrip_client(&conn, &mut queue, &mut data, comp, 4);
        Self {
            conn,
            queue,
            qh,
            data,
        }
    }

    fn roundtrip(&mut self, comp: &mut HeadlessCompositor) {
        roundtrip_client(&self.conn, &mut self.queue, &mut self.data, comp, 4);
    }

    fn try_roundtrip(&mut self, comp: &mut HeadlessCompositor) -> Option<u32> {
        let _ = self.conn.flush();
        comp.dispatch();
        if let Some(guard) = self.conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = self.queue.dispatch_pending(&mut self.data);
        self.conn.protocol_error().map(|err| err.code)
    }

    fn output_by_name(&self, name: &str) -> WlOutput {
        let idx = self
            .data
            .outputs
            .iter()
            .position(|out| {
                let global_name = *out.data::<u32>().expect("wl_output global name");
                self.data
                    .output_names
                    .get(&global_name)
                    .is_some_and(|n| n == name)
            })
            .expect("output with requested name must be bound");
        self.data.outputs[idx].clone()
    }
}

fn encode_gamma_lut(lut: &GammaLut) -> Vec<u8> {
    let mut bytes = Vec::with_capacity((lut.red.len() + lut.green.len() + lut.blue.len()) * 2);
    for &v in lut
        .red
        .iter()
        .chain(lut.green.iter())
        .chain(lut.blue.iter())
    {
        bytes.extend_from_slice(&v.to_ne_bytes());
    }
    bytes
}

fn write_gamma_fd(bytes: &[u8], rewind: bool) -> File {
    let path = unique_temp_path("gamma-lut", "bin");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create temp gamma fd");
    let _ = fs::remove_file(&path);
    file.write_all(bytes).expect("write gamma bytes");
    if rewind {
        file.seek(SeekFrom::Start(0)).expect("rewind gamma fd");
    }
    file
}

fn make_tinted_lut(size: u32, r_scale: f64, g_scale: f64, b_scale: f64) -> GammaLut {
    let id = GammaLut::identity(size);
    let scale = |ch: &[u16], factor: f64| -> Vec<u16> {
        ch.iter()
            .map(|&v| ((f64::from(v) * factor).round() as u32).min(u32::from(u16::MAX)) as u16)
            .collect()
    };
    GammaLut {
        red: scale(&id.red, r_scale),
        green: scale(&id.green, g_scale),
        blue: scale(&id.blue, b_scale),
    }
}

#[test]
fn wlr_gamma_control_applies_valid_and_non_rewound_lut_enforces_exclusivity_and_restores_identity()
{
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client_a = GammaClient::connect(&mut comp);
    let mut client_b = GammaClient::connect(&mut comp);

    let mgr_a = client_a
        .data
        .gamma_manager
        .clone()
        .expect("zwlr_gamma_control_manager_v1 must be advertised");
    let out_a = client_a.output_by_name("DP-1");
    let ctrl_a = mgr_a.get_gamma_control(&out_a, &client_a.qh, ());
    client_a.roundtrip(&mut comp);

    assert_eq!(client_a.data.gamma_sizes, vec![DEFAULT_HEADLESS_GAMMA_SIZE]);
    assert_eq!(client_a.data.failed_count, 0);

    // 1. Valid rewound LUT upload.
    let warm_lut = make_tinted_lut(DEFAULT_HEADLESS_GAMMA_SIZE, 1.0, 0.85, 0.65);
    let fd_rewound = write_gamma_fd(&encode_gamma_lut(&warm_lut), true);
    ctrl_a.set_gamma(fd_rewound.as_fd());
    client_a.roundtrip(&mut comp);

    assert_eq!(comp.state().output_gamma_lut(mid), Some(&warm_lut));
    assert!(comp.state().is_gamma_dirty(mid));
    let drained = comp.state_mut().take_dirty_gamma_monitors();
    assert!(drained.contains(&mid));
    assert!(!comp.state().is_gamma_dirty(mid));

    // 2. Valid non-rewound fd (seek cursor left at EOF).
    let cooler_lut = make_tinted_lut(DEFAULT_HEADLESS_GAMMA_SIZE, 0.9, 0.95, 1.0);
    let fd_non_rewound = write_gamma_fd(&encode_gamma_lut(&cooler_lut), false);
    ctrl_a.set_gamma(fd_non_rewound.as_fd());
    client_a.roundtrip(&mut comp);

    assert_eq!(comp.state().output_gamma_lut(mid), Some(&cooler_lut));
    assert!(comp.state().is_gamma_dirty(mid));
    let _ = comp.state_mut().take_dirty_gamma_monitors();

    // 3. Single-owner exclusivity: second client receives `failed` immediately without
    //    disturbing client A's active LUT.
    let mgr_b = client_b
        .data
        .gamma_manager
        .clone()
        .expect("zwlr_gamma_control_manager_v1 must be advertised to client B");
    let out_b = client_b.output_by_name("DP-1");
    let ctrl_b_rejected = mgr_b.get_gamma_control(&out_b, &client_b.qh, ());
    client_b.roundtrip(&mut comp);

    assert!(client_b.data.gamma_sizes.is_empty());
    assert_eq!(client_b.data.failed_count, 1);

    // Even if the failed controller sends set_gamma + destroy, client A's LUT is untouched.
    let rogue_fd = write_gamma_fd(&encode_gamma_lut(&warm_lut), true);
    ctrl_b_rejected.set_gamma(rogue_fd.as_fd());
    ctrl_b_rejected.destroy();
    client_b.roundtrip(&mut comp);
    assert_eq!(comp.state().output_gamma_lut(mid), Some(&cooler_lut));
    assert!(!comp.state().is_gamma_dirty(mid));

    // 4. Explicit destroy restores linear identity ramp and releases exclusivity.
    ctrl_a.destroy();
    client_a.roundtrip(&mut comp);
    assert_eq!(comp.state().output_gamma_lut(mid), None);
    assert_eq!(
        comp.state().effective_gamma_lut(mid),
        Some(GammaLut::identity(DEFAULT_HEADLESS_GAMMA_SIZE))
    );
    assert!(comp.state().is_gamma_dirty(mid));
    let _ = comp.state_mut().take_dirty_gamma_monitors();

    // 5. Client B can now acquire control; abrupt disconnect without `destroy` restores identity.
    let ctrl_b = mgr_b.get_gamma_control(&out_b, &client_b.qh, ());
    client_b.roundtrip(&mut comp);
    assert_eq!(client_b.data.gamma_sizes, vec![DEFAULT_HEADLESS_GAMMA_SIZE]);

    let fd_b = write_gamma_fd(&encode_gamma_lut(&warm_lut), true);
    ctrl_b.set_gamma(fd_b.as_fd());
    client_b.roundtrip(&mut comp);
    assert_eq!(comp.state().output_gamma_lut(mid), Some(&warm_lut));
    let _ = comp.state_mut().take_dirty_gamma_monitors();

    drop(ctrl_b);
    drop(client_b);
    comp.dispatch();

    assert_eq!(comp.state().output_gamma_lut(mid), None);
    assert_eq!(
        comp.state().effective_gamma_lut(mid),
        Some(GammaLut::identity(DEFAULT_HEADLESS_GAMMA_SIZE))
    );
    assert!(comp.state().is_gamma_dirty(mid));

    // A new client can immediately claim the output after client B disconnected.
    let mut client_c = GammaClient::connect(&mut comp);
    let mgr_c = client_c.data.gamma_manager.clone().unwrap();
    let out_c = client_c.output_by_name("DP-1");
    let _ctrl_c = mgr_c.get_gamma_control(&out_c, &client_c.qh, ());
    client_c.roundtrip(&mut comp);
    assert_eq!(client_c.data.gamma_sizes, vec![DEFAULT_HEADLESS_GAMMA_SIZE]);
    assert_eq!(client_c.data.failed_count, 0);
}

#[test]
fn wlr_gamma_control_rejects_truncated_and_oversized_fds_with_invalid_gamma() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let expected_bytes = (DEFAULT_HEADLESS_GAMMA_SIZE as usize) * 3 * 2;

    // 1. Truncated fd -> ProtocolError code 1 (InvalidGamma).
    let mut client_trunc = GammaClient::connect(&mut comp);
    let mgr1 = client_trunc.data.gamma_manager.clone().unwrap();
    let out1 = client_trunc.output_by_name("DP-1");
    let ctrl1 = mgr1.get_gamma_control(&out1, &client_trunc.qh, ());
    client_trunc.roundtrip(&mut comp);
    assert_eq!(
        client_trunc.data.gamma_sizes,
        vec![DEFAULT_HEADLESS_GAMMA_SIZE]
    );

    let trunc_fd = write_gamma_fd(&vec![0u8; expected_bytes - 2], true);
    ctrl1.set_gamma(trunc_fd.as_fd());
    let code = client_trunc
        .try_roundtrip(&mut comp)
        .expect("truncated gamma fd must trigger protocol error");
    assert_eq!(code, zwlr_gamma_control_v1::Error::InvalidGamma as u32);
    drop(client_trunc);
    comp.dispatch();
    assert_eq!(comp.state().output_gamma_lut(mid), None);

    // 2. Oversized fd (+1 trailing byte) -> ProtocolError code 1 (InvalidGamma).
    let mut client_over = GammaClient::connect(&mut comp);
    let mgr2 = client_over.data.gamma_manager.clone().unwrap();
    let out2 = client_over.output_by_name("DP-1");
    let ctrl2 = mgr2.get_gamma_control(&out2, &client_over.qh, ());
    client_over.roundtrip(&mut comp);
    assert_eq!(
        client_over.data.gamma_sizes,
        vec![DEFAULT_HEADLESS_GAMMA_SIZE]
    );

    let over_fd = write_gamma_fd(&vec![0u8; expected_bytes + 1], true);
    ctrl2.set_gamma(over_fd.as_fd());
    let code = client_over
        .try_roundtrip(&mut comp)
        .expect("oversized gamma fd must trigger protocol error");
    assert_eq!(code, zwlr_gamma_control_v1::Error::InvalidGamma as u32);
    drop(client_over);
    comp.dispatch();
    assert_eq!(comp.state().output_gamma_lut(mid), None);

    // 3. Subsequent valid client succeeds cleanly after prior protocol errors.
    let mut client_ok = GammaClient::connect(&mut comp);
    let mgr3 = client_ok.data.gamma_manager.clone().unwrap();
    let out3 = client_ok.output_by_name("DP-1");
    let ctrl3 = mgr3.get_gamma_control(&out3, &client_ok.qh, ());
    client_ok.roundtrip(&mut comp);
    let lut = make_tinted_lut(DEFAULT_HEADLESS_GAMMA_SIZE, 1.0, 0.9, 0.8);
    let ok_fd = write_gamma_fd(&encode_gamma_lut(&lut), true);
    ctrl3.set_gamma(ok_fd.as_fd());
    client_ok.roundtrip(&mut comp);
    assert_eq!(comp.state().output_gamma_lut(mid), Some(&lut));
}

#[test]
fn wlr_gamma_control_emits_failed_on_output_removal_and_zero_gamma_size() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid_dp = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let mid_hdmi = comp.add_output("HDMI-A-1", (1920, 1080), 1.0, (1920, 0));
    comp.set_output_gamma_size(mid_hdmi, 0);

    let mut client = GammaClient::connect(&mut comp);
    let mgr = client.data.gamma_manager.clone().unwrap();

    // 1. Output with gamma_size == 0 immediately receives `failed`.
    let out_hdmi = client.output_by_name("HDMI-A-1");
    let _ctrl_hdmi = mgr.get_gamma_control(&out_hdmi, &client.qh, ());
    client.roundtrip(&mut comp);
    assert!(client.data.gamma_sizes.is_empty());
    assert_eq!(client.data.failed_count, 1);

    // 2. Active controller on DP-1 receives `failed` when DP-1 is hot-unplugged.
    let out_dp = client.output_by_name("DP-1");
    let ctrl_dp = mgr.get_gamma_control(&out_dp, &client.qh, ());
    client.roundtrip(&mut comp);
    assert_eq!(client.data.gamma_sizes, vec![DEFAULT_HEADLESS_GAMMA_SIZE]);

    let lut = make_tinted_lut(DEFAULT_HEADLESS_GAMMA_SIZE, 1.0, 0.8, 0.6);
    let fd = write_gamma_fd(&encode_gamma_lut(&lut), true);
    ctrl_dp.set_gamma(fd.as_fd());
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().output_gamma_lut(mid_dp), Some(&lut));

    assert!(comp.remove_output(mid_dp));
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.failed_count, 2,
        "output hot-unplug must emit failed on active zwlr_gamma_control_v1"
    );
    assert_eq!(comp.state().output_gamma_lut(mid_dp), None);
    assert!(!comp.state().is_gamma_dirty(mid_dp));
}

#[derive(Default)]
struct DndClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    data_device_manager: Option<WlDataDeviceManager>,
    session_lock_manager: Option<ExtSessionLockManagerV1>,
    outputs: Vec<WlOutput>,
    last_configure_serial: Option<u32>,
    last_button_serial: Option<u32>,
    surface_entered_outputs: HashMap<wayland_client::backend::ObjectId, usize>,
    // Target-side DnD events
    offered_mimes: Vec<String>,
    offered_source_actions: Option<wayland_client::protocol::wl_data_device_manager::DndAction>,
    active_offer: Option<wayland_client::protocol::wl_data_offer::WlDataOffer>,
    dnd_enter_serial: Option<u32>,
    dnd_motion_count: u32,
    dnd_drop_count: u32,
    dnd_leave_count: u32,
    // Source-side DnD events
    source_payload: Vec<u8>,
    source_target_mimes: Vec<Option<String>>,
    source_chosen_actions: Vec<wayland_client::protocol::wl_data_device_manager::DndAction>,
    source_drop_performed: bool,
    source_finished: bool,
    source_cancelled: bool,
}

impl Dispatch<WlRegistry, ()> for DndClientData {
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
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "wl_data_device_manager" => {
                    state.data_device_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    state.session_lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => {
                    state
                        .outputs
                        .push(registry.bind(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for DndClientData {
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
            && caps.contains(wl_seat::Capability::Pointer)
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<WlPointer, ()> for DndClientData {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = event
        {
            state.last_button_serial = Some(serial);
        }
    }
}

impl Dispatch<WlSurface, ()> for DndClientData {
    fn event(
        state: &mut Self,
        surface: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_surface::Event::Enter { .. } = event {
            *state
                .surface_entered_outputs
                .entry(surface.id())
                .or_insert(0) += 1;
        }
    }
}

impl Dispatch<XdgWmBase, ()> for DndClientData {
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

impl Dispatch<XdgSurface, ()> for DndClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.last_configure_serial = Some(serial);
            xdg_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<wayland_client::protocol::wl_data_device::WlDataDevice, ()> for DndClientData {
    fn event(
        state: &mut Self,
        _: &wayland_client::protocol::wl_data_device::WlDataDevice,
        event: wayland_client::protocol::wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::protocol::wl_data_device::Event;
        match event {
            Event::DataOffer { id } => {
                state.active_offer = Some(id);
            }
            Event::Enter { serial, id, .. } => {
                state.dnd_enter_serial = Some(serial);
                if let Some(offer) = id {
                    state.active_offer = Some(offer);
                }
            }
            Event::Motion { .. } => {
                state.dnd_motion_count += 1;
            }
            Event::Drop => {
                state.dnd_drop_count += 1;
            }
            Event::Leave => {
                state.dnd_leave_count += 1;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        DndClientData,
        wayland_client::protocol::wl_data_device::WlDataDevice,
        [
            wayland_client::protocol::wl_data_device::EVT_DATA_OFFER_OPCODE => (
                wayland_client::protocol::wl_data_offer::WlDataOffer,
                ()
            )
        ]
    );
}

impl Dispatch<wayland_client::protocol::wl_data_offer::WlDataOffer, ()> for DndClientData {
    fn event(
        state: &mut Self,
        _: &wayland_client::protocol::wl_data_offer::WlDataOffer,
        event: wayland_client::protocol::wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::protocol::wl_data_offer::Event;
        match event {
            Event::Offer { mime_type } => {
                state.offered_mimes.push(mime_type);
            }
            Event::SourceActions {
                source_actions: WEnum::Value(actions),
            } => {
                state.offered_source_actions = Some(actions);
            }
            _ => {}
        }
    }
}

impl Dispatch<wayland_client::protocol::wl_data_source::WlDataSource, ()> for DndClientData {
    fn event(
        state: &mut Self,
        _: &wayland_client::protocol::wl_data_source::WlDataSource,
        event: wayland_client::protocol::wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::protocol::wl_data_source::Event;
        match event {
            Event::Target { mime_type } => {
                state.source_target_mimes.push(mime_type);
            }
            Event::Send { fd, .. } => {
                let mut file = File::from(fd);
                let _ = file.write_all(&state.source_payload);
            }
            Event::Cancelled => {
                state.source_cancelled = true;
            }
            Event::DndDropPerformed => {
                state.source_drop_performed = true;
            }
            Event::DndFinished => {
                state.source_finished = true;
            }
            Event::Action {
                dnd_action: WEnum::Value(action),
            } => {
                state.source_chosen_actions.push(action);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for DndClientData {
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

delegate_noop!(DndClientData: ignore WlCompositor);
delegate_noop!(DndClientData: ignore WlShm);
delegate_noop!(DndClientData: ignore WlShmPool);
delegate_noop!(DndClientData: ignore WlBuffer);
delegate_noop!(DndClientData: ignore WlOutput);
delegate_noop!(DndClientData: ignore WlDataDeviceManager);
delegate_noop!(DndClientData: ignore ExtSessionLockManagerV1);
delegate_noop!(DndClientData: ignore ExtSessionLockV1);
delegate_noop!(DndClientData: ignore XdgToplevel);

struct DndTestClient {
    conn: Connection,
    queue: EventQueue<DndClientData>,
    qh: QueueHandle<DndClientData>,
    data: DndClientData,
}

impl DndTestClient {
    fn connect(comp: &mut HeadlessCompositor) -> Self {
        let stream = comp.connect_client().expect("DndTestClient socket failed");
        let conn = Connection::from_socket(stream).expect("DndTestClient connect failed");
        let queue = conn.new_event_queue::<DndClientData>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            qh,
            data: DndClientData::default(),
        };
        client.roundtrip(comp);
        client.roundtrip(comp);
        client
    }

    fn roundtrip(&mut self, comp: &mut HeadlessCompositor) {
        roundtrip_client(&self.conn, &mut self.queue, &mut self.data, comp, 4);
    }

    fn map_window(
        &mut self,
        comp: &mut HeadlessCompositor,
        width: i32,
        height: i32,
    ) -> (WlSurface, XdgSurface, XdgToplevel, WlShmPool, WlBuffer) {
        let wl_comp = self.data.compositor.as_ref().unwrap().clone();
        let wm_base = self.data.wm_base.as_ref().unwrap().clone();
        let shm = self.data.shm.as_ref().unwrap().clone();
        let surface = wl_comp.create_surface(&self.qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &self.qh, ());
        let toplevel = xdg_surface.get_toplevel(&self.qh, ());
        surface.commit();
        self.roundtrip(comp);

        let (pool, buf) = create_shm_buffer(&shm, &self.qh, width, height);
        surface.attach(Some(&buf), 0, 0);
        surface.damage_buffer(0, 0, width, height);
        surface.commit();
        self.roundtrip(comp);

        (surface, xdg_surface, toplevel, pool, buf)
    }
}

#[test]
fn dnd_wayland_lifecycle_icon_motion_negotiation_and_drop() {
    use wayland_client::protocol::wl_data_device_manager::DndAction;

    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1000, 600), 1.0, (0, 0));

    let mut src_client = DndTestClient::connect(&mut comp);
    let mut dst_client = DndTestClient::connect(&mut comp);
    src_client.data.source_payload = b"hello dnd payload".to_vec();

    let src_mgr = src_client.data.data_device_manager.clone().unwrap();
    let src_seat = src_client.data.seat.clone().unwrap();
    let src_dev = src_mgr.get_data_device(&src_seat, &src_client.qh, ());

    let dst_mgr = dst_client.data.data_device_manager.clone().unwrap();
    let dst_seat = dst_client.data.seat.clone().unwrap();
    let _dst_dev = dst_mgr.get_data_device(&dst_seat, &dst_client.qh, ());

    // Map two tiled windows side-by-side: src on left (0..500), dst on right (500..1000).
    let (src_surf, _sx, _st, _sp, _sb) = src_client.map_window(&mut comp, 480, 580);
    let (_dst_surf, _dx, _dt, _dp, _db) = dst_client.map_window(&mut comp, 480, 580);
    src_client.roundtrip(&mut comp);
    dst_client.roundtrip(&mut comp);

    // Move pointer onto source window and press BTN_LEFT to obtain a valid drag serial.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((250.0, 300.0)),
        InputTime::from_millis(10),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(11),
    );
    src_client.roundtrip(&mut comp);
    let press_serial = src_client
        .data
        .last_button_serial
        .expect("source client must receive pointer button press serial");

    // Create data source + drag icon surface with offset (10, 12) and initiate drag.
    let data_source = src_mgr.create_data_source(&src_client.qh, ());
    data_source.offer("text/plain".to_string());
    data_source.set_actions(DndAction::Copy | DndAction::Move);

    let wl_comp = src_client.data.compositor.as_ref().unwrap().clone();
    let shm = src_client.data.shm.as_ref().unwrap().clone();
    let icon_surf = wl_comp.create_surface(&src_client.qh, ());
    let (_icon_pool, icon_buf) = create_shm_buffer(&shm, &src_client.qh, 24, 24);
    icon_surf.attach(Some(&icon_buf), 0, 0);
    icon_surf.offset(10, 12);
    icon_surf.damage_buffer(0, 0, 24, 24);
    icon_surf.commit();

    src_dev.start_drag(
        Some(&data_source),
        &src_surf,
        Some(&icon_surf),
        press_serial,
    );
    src_client.roundtrip(&mut comp);

    let active_icon = comp
        .state()
        .dnd_icon
        .as_ref()
        .expect("dnd_icon must be tracked during active drag");
    assert_eq!(active_icon.offset, Point::from((10, 12)));
    assert!(
        src_client
            .data
            .surface_entered_outputs
            .get(&icon_surf.id())
            .copied()
            .unwrap_or(0)
            >= 1,
        "drag-icon surface must receive wl_output enter"
    );

    // An offset-only commit (no new buffer, no frame callback) must accumulate `dnd_icon.offset`
    // and schedule a redraw.
    comp.state_mut().redraw_requested.clear();
    icon_surf.offset(-3, 5);
    icon_surf.commit();
    src_client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().dnd_icon.as_ref().unwrap().offset,
        Point::from((7, 17)),
        "offset-only commit on active drag-icon must accumulate buffer_delta"
    );
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "offset-only commit on active drag-icon must request output redraw"
    );

    // Move pointer over target window -> target receives data_offer + enter.
    comp.state_mut().redraw_requested.clear();
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((750.0, 300.0)),
        InputTime::from_millis(20),
    );
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "pointer motion during drag must request output redraw"
    );
    dst_client.roundtrip(&mut comp);

    let enter_serial = dst_client
        .data
        .dnd_enter_serial
        .expect("target client must receive wl_data_device.enter");
    assert!(
        dst_client
            .data
            .offered_mimes
            .iter()
            .any(|m| m == "text/plain"),
        "target must receive offered MIME type, got {:?}",
        dst_client.data.offered_mimes
    );
    assert_eq!(
        dst_client.data.offered_source_actions,
        Some(DndAction::Copy | DndAction::Move)
    );

    // Target accepts MIME type and chooses Copy action.
    let offer = dst_client
        .data
        .active_offer
        .clone()
        .expect("target must have active wl_data_offer");
    offer.accept(enter_serial, Some("text/plain".to_string()));
    offer.set_actions(DndAction::Copy, DndAction::Copy);
    dst_client.roundtrip(&mut comp);
    src_client.roundtrip(&mut comp);

    assert!(
        src_client
            .data
            .source_chosen_actions
            .contains(&DndAction::Copy)
    );

    // Motion inside target delivers wl_data_device.motion.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((760.0, 310.0)),
        InputTime::from_millis(30),
    );
    dst_client.roundtrip(&mut comp);
    assert!(
        dst_client.data.dnd_motion_count >= 1,
        "target must receive wl_data_device.motion"
    );

    // Release BTN_LEFT -> drop performed and dnd_icon cleared.
    comp.state_mut().redraw_requested.clear();
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(40),
    );
    assert!(
        comp.state().dnd_icon.is_none(),
        "dnd_icon must be cleared on drop"
    );
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "clearing dnd_icon on drop must request redraw"
    );

    dst_client.roundtrip(&mut comp);
    src_client.roundtrip(&mut comp);
    assert_eq!(dst_client.data.dnd_drop_count, 1);
    assert_eq!(dst_client.data.dnd_leave_count, 1);
    assert!(src_client.data.source_drop_performed);

    // Transfer payload over pipe and finish drop.
    let (mut read_end, write_end) = UnixStream::pair().expect("UnixStream::pair failed");
    offer.receive("text/plain".to_string(), write_end.as_fd());
    drop(write_end);
    dst_client.roundtrip(&mut comp);
    src_client.roundtrip(&mut comp);

    let mut received = String::new();
    read_end
        .read_to_string(&mut received)
        .expect("reading DnD payload failed");
    assert_eq!(received, "hello dnd payload");

    offer.finish();
    dst_client.roundtrip(&mut comp);
    src_client.roundtrip(&mut comp);
    assert!(src_client.data.source_finished);
}

#[test]
fn dnd_session_lock_cancels_active_grab_clears_icon_and_blocks_new_drag() {
    use wayland_client::protocol::wl_data_device_manager::DndAction;

    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1000, 600), 1.0, (0, 0));

    let mut src_client = DndTestClient::connect(&mut comp);
    let mut dst_client = DndTestClient::connect(&mut comp);
    let mut lock_client = DndTestClient::connect(&mut comp);

    let src_mgr = src_client.data.data_device_manager.clone().unwrap();
    let src_seat = src_client.data.seat.clone().unwrap();
    let src_dev = src_mgr.get_data_device(&src_seat, &src_client.qh, ());

    let dst_mgr = dst_client.data.data_device_manager.clone().unwrap();
    let dst_seat = dst_client.data.seat.clone().unwrap();
    let _dst_dev = dst_mgr.get_data_device(&dst_seat, &dst_client.qh, ());

    let (src_surf, _sx, _st, _sp, _sb) = src_client.map_window(&mut comp, 480, 580);
    let (_dst_surf, _dx, _dt, _dp, _db) = dst_client.map_window(&mut comp, 480, 580);
    src_client.roundtrip(&mut comp);
    dst_client.roundtrip(&mut comp);

    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((250.0, 300.0)),
        InputTime::from_millis(10),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(11),
    );
    src_client.roundtrip(&mut comp);
    let press_serial = src_client.data.last_button_serial.unwrap();

    let data_source = src_mgr.create_data_source(&src_client.qh, ());
    data_source.offer("text/plain".to_string());
    data_source.set_actions(DndAction::Copy);

    let wl_comp = src_client.data.compositor.as_ref().unwrap().clone();
    let shm = src_client.data.shm.as_ref().unwrap().clone();
    let icon_surf = wl_comp.create_surface(&src_client.qh, ());
    let (_icon_pool, icon_buf) = create_shm_buffer(&shm, &src_client.qh, 16, 16);
    icon_surf.attach(Some(&icon_buf), 0, 0);
    icon_surf.damage_buffer(0, 0, 16, 16);
    icon_surf.commit();

    src_dev.start_drag(
        Some(&data_source),
        &src_surf,
        Some(&icon_surf),
        press_serial,
    );
    src_client.roundtrip(&mut comp);
    assert!(comp.state().dnd_icon.is_some());

    // Enter target surface so target holds an active offer.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((750.0, 300.0)),
        InputTime::from_millis(20),
    );
    dst_client.roundtrip(&mut comp);
    assert!(dst_client.data.dnd_enter_serial.is_some());

    // Lock the session mid-drag via ext-session-lock-v1.
    let lock_mgr = lock_client.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&lock_client.qh, ());
    lock_client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());

    src_client.roundtrip(&mut comp);
    dst_client.roundtrip(&mut comp);

    assert!(
        comp.state().dnd_icon.is_none(),
        "session lock must cancel active DnD grab and clear dnd_icon"
    );
    assert!(
        !comp.state().seat.get_pointer().unwrap().is_grabbed(),
        "session lock must unset active Smithay pointer DnD grab"
    );
    assert!(
        src_client.data.source_cancelled,
        "session lock must cancel active wl_data_source"
    );
    assert_eq!(
        dst_client.data.dnd_leave_count, 1,
        "session lock must send wl_data_device.leave to DnD target"
    );

    // Attempting a new start_drag while locked (even with a valid pointer serial on the lock
    // surface) must be rejected by WaylandDndGrabHandler::dnd_requested and keep dnd_icon None.
    let lock_wl_comp = lock_client.data.compositor.as_ref().unwrap().clone();
    let lock_shm = lock_client.data.shm.as_ref().unwrap().clone();
    let lock_out = lock_client.data.outputs[0].clone();
    let lock_surf = lock_wl_comp.create_surface(&lock_client.qh, ());
    let _lock_surface = lock.get_lock_surface(&lock_surf, &lock_out, &lock_client.qh, ());
    lock_client.roundtrip(&mut comp);
    let (_lp, lock_buf) = create_shm_buffer(&lock_shm, &lock_client.qh, 1000, 600);
    lock_surf.attach(Some(&lock_buf), 0, 0);
    lock_surf.damage_buffer(0, 0, 1000, 600);
    lock_surf.commit();
    lock_client.roundtrip(&mut comp);

    let lock_dd_mgr = lock_client.data.data_device_manager.clone().unwrap();
    let lock_seat = lock_client.data.seat.clone().unwrap();
    let lock_dev = lock_dd_mgr.get_data_device(&lock_seat, &lock_client.qh, ());

    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((300.0, 300.0)),
        InputTime::from_millis(30),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(31),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(32),
    );
    lock_client.roundtrip(&mut comp);
    let locked_serial = lock_client
        .data
        .last_button_serial
        .expect("lock surface must receive pointer button serial");

    let locked_source = lock_dd_mgr.create_data_source(&lock_client.qh, ());
    locked_source.offer("text/plain".to_string());
    locked_source.set_actions(DndAction::Copy);
    let locked_icon = lock_wl_comp.create_surface(&lock_client.qh, ());
    let (_lip, locked_icon_buf) = create_shm_buffer(&lock_shm, &lock_client.qh, 16, 16);
    locked_icon.attach(Some(&locked_icon_buf), 0, 0);
    locked_icon.damage_buffer(0, 0, 16, 16);
    locked_icon.commit();

    lock_dev.start_drag(
        Some(&locked_source),
        &lock_surf,
        Some(&locked_icon),
        locked_serial,
    );
    lock_client.roundtrip(&mut comp);
    assert!(
        lock_client.data.source_cancelled,
        "start_drag while session-locked must cancel the data source"
    );
    assert!(
        comp.state().dnd_icon.is_none(),
        "start_drag while session-locked must not set dnd_icon"
    );

    // Cleanly unlock.
    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
    assert!(!comp.state().is_session_locked());
}

#[test]
fn ring_shell_lifecycle_foreign_toplevel_and_close_while_hidden() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client_a = TestClient::connect(&mut comp);
    let (surf_a, _xa, _tla, _da, _fsa, _pa, _ba) =
        client_a.create_mapped_toplevel(&mut comp, "app.a", "AppA");
    client_a.roundtrip(&mut comp);
    let wid_a = comp.state().core.derived_focused_window().unwrap();

    let mut client_b = TestClient::connect(&mut comp);
    let (surf_b, xdg_b, tl_b, dec_b, _fsb, _pb, _bb) =
        client_b.create_mapped_toplevel(&mut comp, "app.b", "AppB");
    client_b.roundtrip(&mut comp);
    let wid_b = comp.state().core.derived_focused_window().unwrap();
    assert_ne!(wid_a, wid_b);

    let mut bar = TestClient::connect(&mut comp);
    bar.roundtrip(&mut comp);

    assert_eq!(client_b.data.keyboard_focus.as_ref(), Some(&surf_b));

    // Deliver a click to Client B and open a grabbed xdg_popup rooted on B.
    let (b_cx, b_cy) = {
        let (_, rect) = comp.state().window_content_rect(wid_b).unwrap();
        (
            f64::from(rect.x + rect.width / 2),
            f64::from(rect.y + rect.height / 2),
        )
    };
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((b_cx, b_cy)),
        InputTime::from_millis(10),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(11),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(12),
    );
    client_b.roundtrip(&mut comp);
    let grab_serial = client_b
        .data
        .last_pointer_button_serial
        .expect("Client B must receive button serial");

    let qh_b = client_b.qh();
    let wm_base_b = client_b.data.wm_base.clone().unwrap();
    let wl_comp_b = client_b.data.compositor.clone().unwrap();
    let seat_b = client_b.data.seat.clone().unwrap();
    let positioner = wm_base_b.create_positioner(&qh_b, ());
    positioner.set_size(120, 80);
    positioner.set_anchor_rect(10, 10, 20, 20);
    let popup_surf = wl_comp_b.create_surface(&qh_b, ());
    let popup_xdg = wm_base_b.get_xdg_surface(&popup_surf, &qh_b, true);
    let popup = popup_xdg.get_popup(Some(&xdg_b), &positioner, &qh_b, ());
    popup.grab(&seat_b, grab_serial);
    popup_surf.commit();
    client_b.roundtrip(&mut comp);
    assert!(
        !comp.state().focus_arbiter.popup_grab_stack.is_empty(),
        "popup grab must be active before moving window to the Ring"
    );

    // 1. Move B into the Ring: dismisses popup grab, unsets Activated, excludes from hit-test & focus,
    //    and reports output_leave + Minimized in zwlr_foreign_toplevel_management_v1.
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggleWindow { target: None })
        .unwrap();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    bar.roundtrip(&mut comp);

    assert!(
        client_b.data.popup_done_count >= 1,
        "moving window to the Ring must dismiss active popup grab with popup_done"
    );
    assert!(comp.state().core.windows[wid_b].workspace.is_none());
    assert!(comp.state().core.is_in_ring(wid_b));
    assert!(comp.state().core.ring_monitor.is_none());
    assert_eq!(comp.state().core.derived_focused_window(), Some(wid_a));
    assert_eq!(client_a.data.keyboard_focus.as_ref(), Some(&surf_a));
    assert!(
        !client_b
            .data
            .last_toplevel_configure
            .states
            .contains(&xdg_toplevel::State::Activated),
        "Ring-hidden window must not retain xdg_toplevel Activated state"
    );

    // Hit-test across the output must never hit the hidden Ring window.
    let hit = pointer::hit_test(comp.state(), Point::from((b_cx, b_cy))).unwrap();
    assert_eq!(
        hit.window_id,
        Some(wid_a),
        "hidden Ring window must be excluded from pointer hit-testing"
    );

    let b_foreign = bar
        .data
        .wlr_foreign_toplevels
        .values()
        .find(|r| r.app_id == "app.b")
        .expect("bar must track app.b");
    assert!(
        b_foreign.outputs.is_empty() && b_foreign.output_leave_count >= 1,
        "Ring-hidden window must leave outputs in foreign-toplevel"
    );
    assert!(
        b_foreign.states.contains(&WlrForeignState::Minimized),
        "Ring-hidden window must advertise Minimized state"
    );
    assert!(
        !b_foreign.states.contains(&WlrForeignState::Activated),
        "Ring-hidden window must not advertise Activated state"
    );

    // 2. Switch to workspace "2" and activate B via zwlr_foreign_toplevel_handle_v1.activate:
    //    reveals B in the Ring on the focused monitor and focuses it.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    bar.roundtrip(&mut comp);

    let b_handle = bar
        .data
        .wlr_foreign_toplevels
        .values()
        .find(|r| r.app_id == "app.b")
        .unwrap()
        .handle
        .clone();
    let bar_seat = bar.data.seat.clone().unwrap();
    b_handle.activate(&bar_seat);
    bar.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    assert!(comp.state().core.is_in_ring(wid_b));
    assert_eq!(
        comp.state().core.ring_monitor,
        comp.state().core.focused_monitor
    );
    assert_eq!(comp.state().core.derived_focused_window(), Some(wid_b));
    assert_eq!(client_b.data.keyboard_focus.as_ref(), Some(&surf_b));
    assert!(comp.state().core.windows[wid_b].workspace.is_none());

    let b_foreign_shown = bar
        .data
        .wlr_foreign_toplevels
        .values()
        .find(|r| r.app_id == "app.b")
        .unwrap();
    assert!(
        !b_foreign_shown.outputs.is_empty(),
        "visible Ring window must re-enter output in foreign-toplevel"
    );
    assert!(
        !b_foreign_shown.states.contains(&WlrForeignState::Minimized),
        "visible Ring window must clear Minimized state"
    );
    assert!(
        b_foreign_shown.states.contains(&WlrForeignState::Activated),
        "visible Ring window must advertise Activated state"
    );

    // 3. Hide the Ring, then reveal B again via verified xdg_activation_v1 from workspace "1".
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggle)
        .unwrap();
    assert!(comp.state().core.ring_monitor.is_none());
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    client_a.roundtrip(&mut comp);
    assert_eq!(client_a.data.keyboard_focus.as_ref(), Some(&surf_a));

    let act_a = client_a.data.xdg_activation.clone().unwrap();
    let tok = act_a.get_activation_token(&client_a.qh(), ());
    tok.set_surface(&surf_a);
    tok.commit();
    client_a.roundtrip(&mut comp);
    let token_str = client_a.data.activation_tokens.pop().unwrap();
    let act_b = client_b.data.xdg_activation.clone().unwrap();
    act_b.activate(token_str, &surf_b);
    client_b.roundtrip(&mut comp);
    client_a.roundtrip(&mut comp);

    assert!(comp.state().core.is_in_ring(wid_b));
    assert_eq!(
        comp.state().core.ring_monitor,
        comp.state().core.focused_monitor
    );
    assert_eq!(comp.state().core.derived_focused_window(), Some(wid_b));
    assert_eq!(client_b.data.keyboard_focus.as_ref(), Some(&surf_b));

    // 4. Hide the Ring and close/destroy B while hidden -> cleanly removed everywhere.
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggle)
        .unwrap();
    assert!(comp.state().core.ring_monitor.is_none());
    assert!(comp.state().core.is_in_ring(wid_b));

    dec_b.destroy();
    tl_b.destroy();
    xdg_b.destroy();
    surf_b.destroy();
    client_b.roundtrip(&mut comp);
    bar.roundtrip(&mut comp);

    assert!(comp.state().core.ring.is_empty());
    assert!(!comp.state().core.windows.contains_key(wid_b));
    assert!(!comp.state().mapped_windows.contains_key(&wid_b));
    assert!(!comp.state().surface_to_window.values().any(|&w| w == wid_b));
    let b_foreign_closed = bar
        .data
        .wlr_foreign_toplevels
        .values()
        .find(|r| r.app_id == "app.b")
        .unwrap();
    assert!(
        b_foreign_closed.closed,
        "destroying a hidden Ring window must emit foreign-toplevel closed"
    );
}

#[test]
fn xdg_activation_unverified_urgency_and_ext_workspace_urgent_state() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Client A on workspace "1", Client B on workspace "2" (focused).
    let mut client_a = TestClient::connect(&mut comp);
    let (surf_a, _xa, _tla, _da, _fsa, _pa, _ba) =
        client_a.create_mapped_toplevel(&mut comp, "app.a", "AppA");
    client_a.roundtrip(&mut comp);
    let wid_a = comp.state().core.derived_focused_window().unwrap();

    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();

    let mut client_b = TestClient::connect(&mut comp);
    let (surf_b, _xb, _tlb, _db, _fsb, _pb, _bb) =
        client_b.create_mapped_toplevel(&mut comp, "app.b", "AppB");
    client_b.roundtrip(&mut comp);
    let wid_b = comp.state().core.derived_focused_window().unwrap();
    assert_ne!(wid_a, wid_b);

    let mut bar = TestClient::connect(&mut comp);
    bar.roundtrip(&mut comp);

    let ws_state_by_name = |bar: &TestClient, name: &str| -> ExtWorkspaceState {
        bar.data
            .ext_workspaces
            .values()
            .find(|(_, n, _, removed)| n == name && !removed)
            .map(|(_, _, st, _)| *st)
            .expect("workspace must be advertised")
    };
    assert!(!ws_state_by_name(&bar, "1").contains(ExtWorkspaceState::Urgent));
    assert!(!ws_state_by_name(&bar, "2").contains(ExtWorkspaceState::Urgent));

    // 1. Unfocused Client A creates an unverified token (no serial, unfocused) and activates itself:
    //    must NOT steal focus, MUST mark A urgent and advertise Urgent on workspace "1".
    let act_a = client_a.data.xdg_activation.clone().unwrap();
    let tok_unverified = act_a.get_activation_token(&client_a.qh(), ());
    tok_unverified.set_surface(&surf_a);
    tok_unverified.commit();
    client_a.roundtrip(&mut comp);
    let token_str = client_a.data.activation_tokens.pop().unwrap();
    act_a.activate(token_str, &surf_a);
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    bar.roundtrip(&mut comp);

    assert_eq!(
        comp.state().core.derived_focused_window(),
        Some(wid_b),
        "unverified xdg_activation must not steal focus"
    );
    assert!(
        comp.state().core.windows[wid_a].urgent,
        "unverified xdg_activation must mark target window urgent"
    );
    assert!(
        ws_state_by_name(&bar, "1").contains(ExtWorkspaceState::Urgent),
        "ext_workspace_manager_v1 must advertise Urgent for workspace with urgent window"
    );
    assert!(
        !ws_state_by_name(&bar, "2").contains(ExtWorkspaceState::Urgent),
        "focused workspace without urgent windows must not advertise Urgent"
    );

    // 2. Switching to workspace "1" focuses A -> auto-clears urgency on A and workspace "1".
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    bar.roundtrip(&mut comp);
    assert_eq!(comp.state().core.derived_focused_window(), Some(wid_a));
    assert!(
        !comp.state().core.windows[wid_a].urgent,
        "focusing an urgent window must auto-clear urgency"
    );
    assert!(
        !ws_state_by_name(&bar, "1").contains(ExtWorkspaceState::Urgent),
        "ext_workspace_manager_v1 must clear Urgent when urgency clears"
    );

    // 3. Switch back to workspace "2" and lock session: unverified activation while locked is suppressed.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    client_a.roundtrip(&mut comp);
    let tok_before_lock = act_a.get_activation_token(&client_a.qh(), ());
    tok_before_lock.set_surface(&surf_a);
    tok_before_lock.commit();
    client_a.roundtrip(&mut comp);
    let token_before_lock_str = client_a.data.activation_tokens.pop().unwrap();

    let mut lock_client = TestClient::connect(&mut comp);
    lock_client.roundtrip(&mut comp);
    let lock_mgr = lock_client.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&lock_client.qh(), ());
    lock_client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());

    act_a.activate(token_before_lock_str, &surf_a);
    client_a.roundtrip(&mut comp);
    assert!(
        !comp.state().core.windows[wid_a].urgent,
        "unverified xdg_activation must be suppressed while session is locked"
    );

    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
    assert!(!comp.state().is_session_locked());

    // 4. Verified token from focused Client B targeting A focuses A directly without setting urgency.
    let act_b = client_b.data.xdg_activation.clone().unwrap();
    let tok_verified = act_b.get_activation_token(&client_b.qh(), ());
    tok_verified.set_surface(&surf_b);
    tok_verified.commit();
    client_b.roundtrip(&mut comp);
    let verified_str = client_b.data.activation_tokens.pop().unwrap();
    act_a.activate(verified_str, &surf_a);
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    assert_eq!(
        comp.state().core.derived_focused_window(),
        Some(wid_a),
        "verified xdg_activation must switch workspace and focus target window"
    );
    assert!(!comp.state().core.windows[wid_a].urgent);
}

#[test]
fn xdg_foreign_v2_export_import_pre_and_post_map_parenting() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut parent_client = TestClient::connect(&mut comp);
    let mut child_client = TestClient::connect(&mut comp);
    assert!(parent_client.data.globals.contains("zxdg_exporter_v2"));
    assert!(child_client.data.globals.contains("zxdg_importer_v2"));

    // 1. Parent client maps a toplevel and exports it via zxdg_exporter_v2.
    let (surf_p, _xp, _tlp, _dp, _fsp, _pp, _bp) =
        parent_client.create_mapped_toplevel(&mut comp, "org.example.Parent", "Parent");
    parent_client.roundtrip(&mut comp);
    let wid_p = comp.state().core.derived_focused_window().unwrap();

    let exporter = parent_client.data.xdg_exporter.clone().unwrap();
    let exported = exporter.export_toplevel(&surf_p, &parent_client.qh(), ());
    parent_client.roundtrip(&mut comp);
    let handle = parent_client
        .data
        .exported_handles
        .pop()
        .expect("zxdg_exported_v2 must emit handle");
    assert!(!handle.is_empty());

    // 2. Pre-map parenting: child client imports handle and sets parent BEFORE initial commit.
    let importer = child_client.data.xdg_importer.clone().unwrap();
    let imported_pre = importer.import_toplevel(handle.clone(), &child_client.qh(), ());

    let qh_c = child_client.qh();
    let comp_c = child_client.data.compositor.clone().unwrap();
    let wm_c = child_client.data.wm_base.clone().unwrap();
    let surf_c1 = comp_c.create_surface(&qh_c, ());
    let xdg_c1 = wm_c.get_xdg_surface(&surf_c1, &qh_c, false);
    let tl_c1 = xdg_c1.get_toplevel(&qh_c, ());
    tl_c1.set_app_id("org.example.PortalDialog".to_string());
    tl_c1.set_title("Open File".to_string());
    imported_pre.set_parent_of(&surf_c1);
    surf_c1.commit();
    child_client.roundtrip(&mut comp);

    let (_pool_c1, buf_c1) = child_client.create_shm_buffer(320, 200);
    surf_c1.attach(Some(&buf_c1), 0, 0);
    surf_c1.commit();
    child_client.roundtrip(&mut comp);

    let wid_c1 = comp.state().core.derived_focused_window().unwrap();
    assert_ne!(wid_c1, wid_p);
    let win_c1 = &comp.state().core.windows[wid_c1];
    assert_eq!(
        win_c1.meta.transient_for,
        Some(wid_p),
        "pre-map xdg_foreign_v2 set_parent_of must resolve transient_for to parent WindowId"
    );
    assert_eq!(
        win_c1.meta.window_type,
        WindowType::Dialog,
        "pre-map xdg_foreign_v2 child must classify as WindowType::Dialog"
    );
    assert!(
        win_c1.floating,
        "pre-map xdg_foreign_v2 dialog must float automatically"
    );

    // 3. Post-map parenting: child maps a normal toplevel first, then sets foreign parent later.
    let (surf_c2, _xc2, _tlc2, _dc2, _fsc2, _pc2, _bc2) =
        child_client.create_mapped_toplevel(&mut comp, "org.example.LateChild", "Late");
    child_client.roundtrip(&mut comp);
    let wid_c2 = comp.state().core.derived_focused_window().unwrap();
    assert_ne!(wid_c2, wid_c1);
    assert_eq!(comp.state().core.windows[wid_c2].meta.transient_for, None);
    assert_eq!(
        comp.state().core.windows[wid_c2].meta.window_type,
        WindowType::Normal
    );

    let imported_post = importer.import_toplevel(handle, &child_client.qh(), ());
    imported_post.set_parent_of(&surf_c2);
    child_client.roundtrip(&mut comp);

    assert_eq!(
        comp.state().core.windows[wid_c2].meta.transient_for,
        Some(wid_p),
        "post-map xdg_foreign_v2 set_parent_of must update transient_for via parent_changed"
    );
    assert_eq!(
        comp.state().core.windows[wid_c2].meta.window_type,
        WindowType::Dialog,
        "post-map xdg_foreign_v2 set_parent_of must update window_type to Dialog"
    );

    // 4. Revoking the export clears transient_for via parent_changed and rejects new imports.
    exported.destroy();
    parent_client.roundtrip(&mut comp);
    child_client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().core.windows[wid_c2].meta.transient_for,
        None,
        "revoking export must clear transient_for via parent_changed"
    );
    let _imported_revoked =
        importer.import_toplevel("revoked-handle".to_string(), &child_client.qh(), ());
    child_client.roundtrip(&mut comp);
    assert!(
        child_client.data.imported_destroyed_count >= 1,
        "importing an unknown/revoked handle must emit zxdg_imported_v2::destroyed"
    );
}

#[test]
fn xdg_dialog_v1_modal_and_dialog_hints_float_as_dialog() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    assert!(client.data.globals.contains("xdg_wm_dialog_v1"));
    let wm_dialog = client.data.xdg_wm_dialog.clone().unwrap();
    let wl_comp = client.data.compositor.clone().unwrap();
    let wm_base = client.data.wm_base.clone().unwrap();
    let qh = client.qh();

    // 1. Pre-map Modal hint -> floating Dialog.
    let surf_modal = wl_comp.create_surface(&qh, ());
    let xdg_modal = wm_base.get_xdg_surface(&surf_modal, &qh, false);
    let tl_modal = xdg_modal.get_toplevel(&qh, ());
    let dialog_modal = wm_dialog.get_xdg_dialog(&tl_modal, &qh, ());
    dialog_modal.set_modal();
    surf_modal.commit();
    client.roundtrip(&mut comp);
    let (_pool_m, buf_m) = client.create_shm_buffer(300, 200);
    surf_modal.attach(Some(&buf_m), 0, 0);
    surf_modal.commit();
    client.roundtrip(&mut comp);

    let wid_modal = comp.state().core.derived_focused_window().unwrap();
    assert_eq!(
        comp.state().core.windows[wid_modal].meta.window_type,
        WindowType::Dialog
    );
    assert!(comp.state().core.windows[wid_modal].floating);

    // 2. Pre-map non-modal Dialog hint -> floating Dialog.
    let surf_dlg = wl_comp.create_surface(&qh, ());
    let xdg_dlg = wm_base.get_xdg_surface(&surf_dlg, &qh, false);
    let tl_dlg = xdg_dlg.get_toplevel(&qh, ());
    let _dialog_nonmodal = wm_dialog.get_xdg_dialog(&tl_dlg, &qh, ());
    surf_dlg.commit();
    client.roundtrip(&mut comp);
    let (_pool_d, buf_d) = client.create_shm_buffer(300, 200);
    surf_dlg.attach(Some(&buf_d), 0, 0);
    surf_dlg.commit();
    client.roundtrip(&mut comp);

    let wid_dlg = comp.state().core.derived_focused_window().unwrap();
    assert_ne!(wid_dlg, wid_modal);
    assert_eq!(
        comp.state().core.windows[wid_dlg].meta.window_type,
        WindowType::Dialog
    );
    assert!(comp.state().core.windows[wid_dlg].floating);

    // 3. Post-map dialog_hint_changed updates metadata dynamically.
    let (_surf_n, _xn, tl_n, _dn, _fsn, _pn, _bn) =
        client.create_mapped_toplevel(&mut comp, "org.example.Normal", "Normal");
    client.roundtrip(&mut comp);
    let wid_n = comp.state().core.derived_focused_window().unwrap();
    assert_eq!(
        comp.state().core.windows[wid_n].meta.window_type,
        WindowType::Normal
    );
    assert!(!comp.state().core.windows[wid_n].floating);

    let dialog_n = wm_dialog.get_xdg_dialog(&tl_n, &qh, ());
    dialog_n.set_modal();
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().core.windows[wid_n].meta.window_type,
        WindowType::Dialog,
        "post-map xdg_dialog_v1 must update WindowType via dialog_hint_changed"
    );

    dialog_n.destroy();
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().core.windows[wid_n].meta.window_type,
        WindowType::Normal,
        "destroying xdg_dialog_v1 must restore WindowType::Normal via dialog_hint_changed"
    );
}

#[test]
fn ext_data_control_v1_clipboard_set_and_read_roundtrip() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut writer = TestClient::connect(&mut comp);
    let mut reader = TestClient::connect(&mut comp);
    let mut wlr_reader = TestClient::connect(&mut comp);
    assert!(writer.data.globals.contains("ext_data_control_manager_v1"));

    writer.data.ext_data_control_payload = b"hello from ext-data-control-v1".to_vec();

    let qh_w = writer.qh();
    let w_mgr = writer.data.ext_data_control_manager.clone().unwrap();
    let w_seat = writer.data.seat.clone().unwrap();
    let w_dev = w_mgr.get_data_device(&w_seat, &qh_w, ());
    let w_src = w_mgr.create_data_source(&qh_w, ());
    w_src.offer("text/plain;charset=utf-8".to_string());
    w_dev.set_selection(Some(&w_src));

    let qh_r = reader.qh();
    let r_mgr = reader.data.ext_data_control_manager.clone().unwrap();
    let r_seat = reader.data.seat.clone().unwrap();
    let _r_dev = r_mgr.get_data_device(&r_seat, &qh_r, ());

    // Also verify coexistence with zwlr_data_control_manager_v1 via Smithay's unified SelectionHandler.
    let qh_wlr = wlr_reader.qh();
    let wlr_mgr = wlr_reader.data.data_control_manager.clone().unwrap();
    let wlr_seat = wlr_reader.data.seat.clone().unwrap();
    let _wlr_dev = wlr_mgr.get_data_device(&wlr_seat, &qh_wlr, ());

    writer.roundtrip(&mut comp);
    reader.roundtrip(&mut comp);
    wlr_reader.roundtrip(&mut comp);

    assert!(
        reader
            .data
            .ext_data_control_offer_mimes
            .iter()
            .any(|m| m == "text/plain;charset=utf-8"),
        "ext_data_control reader must see offered MIME type, got {:?}",
        reader.data.ext_data_control_offer_mimes
    );
    assert!(
        wlr_reader
            .data
            .data_control_offer_mimes
            .iter()
            .any(|m| m == "text/plain;charset=utf-8"),
        "zwlr_data_control reader must also see selection offered via ext_data_control_v1"
    );

    let offer = reader
        .data
        .ext_data_control_offer
        .clone()
        .expect("reader must receive ext_data_control selection offer");

    let (mut read_end, write_end) = UnixStream::pair().expect("UnixStream::pair failed");
    offer.receive("text/plain;charset=utf-8".to_string(), write_end.as_fd());
    drop(write_end);

    reader.roundtrip(&mut comp);
    writer.roundtrip(&mut comp);

    let mut received = String::new();
    read_end
        .read_to_string(&mut received)
        .expect("reading ext_data_control clipboard payload failed");
    assert_eq!(received, "hello from ext-data-control-v1");
}

#[test]
fn wp_security_context_v1_sandboxed_client_hides_privileged_globals() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut host = TestClient::connect(&mut comp);

    let privileged_globals = [
        "wp_security_context_manager_v1",
        "zwlr_layer_shell_v1",
        "ext_session_lock_manager_v1",
        "zwlr_screencopy_manager_v1",
        "ext_output_image_capture_source_manager_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "ext_image_copy_capture_manager_v1",
        "zwlr_export_dmabuf_manager_v1",
        "zwlr_output_manager_v1",
        "zwlr_output_power_manager_v1",
        "zwlr_gamma_control_manager_v1",
        "zwlr_data_control_manager_v1",
        "ext_data_control_manager_v1",
        "zwlr_foreign_toplevel_manager_v1",
        "ext_foreign_toplevel_list_v1",
        "ext_workspace_manager_v1",
        "zwp_input_method_manager_v2",
        "zwp_virtual_keyboard_manager_v1",
        "zwlr_virtual_pointer_manager_v1",
    ];
    for global in privileged_globals {
        assert!(
            host.data.globals.contains(global),
            "unsandboxed host client must see privileged global `{global}`"
        );
    }

    // Create a sandboxed listener socket via wp_security_context_manager_v1.
    let socket_path = unique_temp_path("leaf-secctx", "sock");
    let listener = UnixListener::bind(&socket_path).expect("failed to bind sandbox socket");
    let (close_read, close_write) = UnixStream::pair().expect("UnixStream::pair failed");

    let sec_mgr = host.data.security_context_manager.clone().unwrap();
    let sec_ctx = sec_mgr.create_listener(listener.as_fd(), close_read.as_fd(), &host.qh(), ());
    sec_ctx.set_sandbox_engine("flatpak".to_string());
    sec_ctx.set_app_id("org.example.SandboxedApp".to_string());
    sec_ctx.set_instance_id("inst-42".to_string());
    sec_ctx.commit();
    sec_ctx.destroy();
    drop(listener);
    drop(close_read);
    host.roundtrip(&mut comp);

    // Connect a second client over the sandboxed listener socket.
    let sandbox_stream =
        UnixStream::connect(&socket_path).expect("failed to connect to sandboxed listener");
    let mut sandboxed = TestClient::from_stream(sandbox_stream, &mut comp);

    // Unprivileged desktop globals must remain available to sandboxed apps.
    for allowed in [
        "wl_compositor",
        "wl_shm",
        "xdg_wm_base",
        "wp_single_pixel_buffer_manager_v1",
        "wp_alpha_modifier_v1",
        "zxdg_exporter_v2",
        "zxdg_importer_v2",
        "xdg_wm_dialog_v1",
        "zwp_text_input_manager_v3",
    ] {
        assert!(
            sandboxed.data.globals.contains(allowed),
            "sandboxed client must still see unprivileged global `{allowed}`"
        );
    }

    // Privileged globals MUST NOT be advertised to the sandboxed client.
    for forbidden in privileged_globals {
        assert!(
            !sandboxed.data.globals.contains(forbidden),
            "sandboxed client MUST NOT see privileged global `{forbidden}`"
        );
    }

    // Sandboxed client can still map a normal toplevel window cleanly.
    let (_surf, _xdg, _tl, _dec, _fs, _pool, _buf) =
        sandboxed.create_mapped_toplevel(&mut comp, "org.example.SandboxedApp", "Sandboxed");
    sandboxed.roundtrip(&mut comp);
    assert_eq!(comp.state().core.windows.len(), 1);

    // Closing close_fd tears down the listener cleanly.
    drop(close_write);
    comp.dispatch();
    let _ = fs::remove_file(&socket_path);
}

#[test]
fn ime_text_input_lifecycle_surrounding_text_preedit_commit_and_popup() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (800, 600), 1.0, (0, 0));

    // Mock IME client binds zwp_input_method_manager_v2.
    let mut ime = TestClient::connect(&mut comp);
    let ime_mgr = ime
        .data
        .input_method_manager
        .clone()
        .expect("zwp_input_method_manager_v2 must be advertised");
    let ime_seat = ime.data.seat.clone().unwrap();
    let input_method = ime_mgr.get_input_method(&ime_seat, &ime.qh(), ());
    ime.roundtrip(&mut comp);

    // Text client maps a toplevel and binds zwp_text_input_v3.
    let mut app = TestClient::connect(&mut comp);
    let (app_surf, _xdg, _tl, _dec, _fs, _pool, _buf) =
        app.create_mapped_toplevel(&mut comp, "org.example.Editor", "Editor");
    let ti_mgr = app
        .data
        .text_input_manager
        .clone()
        .expect("zwp_text_input_manager_v3 must be advertised");
    let app_seat = app.data.seat.clone().unwrap();
    let text_input = ti_mgr.get_text_input(&app_seat, &app.qh(), ());
    app.roundtrip(&mut comp);

    assert_eq!(
        app.data.text_input_entered.as_ref().map(Proxy::id),
        Some(app_surf.id()),
        "focused text client must receive zwp_text_input_v3.enter"
    );

    // App enables text input, sets surrounding text and cursor rectangle, and commits.
    text_input.enable();
    text_input.set_surrounding_text("hello world".to_string(), 5, 5);
    text_input.set_cursor_rectangle(40, 30, 2, 18);
    text_input.commit();
    app.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    assert_eq!(ime.data.ime_activate_count, 1);
    assert_eq!(
        ime.data.ime_surrounding_texts,
        vec![("hello world".to_string(), 5, 5)]
    );
    assert!(ime.data.ime_done_count >= 1);
    let done_serial = ime.data.ime_done_count;

    // Mock IME creates a candidate popup surface.
    let ime_comp = ime.data.compositor.clone().unwrap();
    let ime_shm = ime.data.shm.clone().unwrap();
    let popup_surf = ime_comp.create_surface(&ime.qh(), ());
    let _ime_popup = input_method.get_input_popup_surface(&popup_surf, &ime.qh(), ());
    let (_popup_pool, popup_buf) = create_shm_buffer(&ime_shm, &ime.qh(), 100, 32);
    popup_surf.attach(Some(&popup_buf), 0, 0);
    popup_surf.damage_buffer(0, 0, 100, 32);
    popup_surf.commit();
    ime.roundtrip(&mut comp);

    assert_eq!(
        comp.state().ime_popups.len(),
        1,
        "IME popup must be tracked in LeafState::ime_popups"
    );
    let tracked = &comp.state().ime_popups[0];
    let parent = tracked
        .get_parent()
        .expect("IME popup must resolve its parent surface");
    assert!(parent.location.size.w > 0 && parent.location.size.h > 0);
    assert_eq!(
        (
            tracked.text_input_rectangle().loc.x,
            tracked.text_input_rectangle().loc.y,
            tracked.text_input_rectangle().size.w,
            tracked.text_input_rectangle().size.h,
        ),
        (40, 30, 2, 18)
    );

    // Updating cursor rectangle repositions the IME popup and notifies it.
    comp.state_mut().redraw_requested.clear();
    text_input.set_cursor_rectangle(100, 60, 2, 18);
    text_input.commit();
    app.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    assert_eq!(
        ime.data.ime_popup_rects.last().copied(),
        Some((100, 60, 2, 18))
    );
    assert!(
        comp.state().redraw_requested.contains(&mid),
        "repositioning IME popup must request redraw on host monitor"
    );

    // Mock IME sends preedit + commit string back to the focused app.
    let current_ime_serial = ime.data.ime_done_count;
    assert!(current_ime_serial >= done_serial);
    input_method.set_preedit_string("nihao".to_string(), 0, 5);
    input_method.commit_string("你好".to_string());
    input_method.commit(current_ime_serial);
    ime.roundtrip(&mut comp);
    app.roundtrip(&mut comp);

    assert_eq!(
        app.data.text_input_preedits,
        vec![(Some("nihao".to_string()), 0, 5)]
    );
    assert_eq!(app.data.text_input_commits, vec![Some("你好".to_string())]);
    assert!(
        !app.data.text_input_done_serials.is_empty(),
        "text client must receive zwp_text_input_v3.done"
    );

    // Disabling text input deactivates the IME and dismisses the popup.
    let deactivates_before = ime.data.ime_deactivate_count;
    text_input.disable();
    text_input.commit();
    app.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    assert_eq!(ime.data.ime_deactivate_count, deactivates_before + 1);
    assert!(
        comp.state().ime_popups.is_empty(),
        "deactivating IME must dismiss tracked IME popup"
    );
}

#[test]
fn ime_keyboard_grab_forwarding_and_compositor_keybind_vt_precedence() {
    let mut config = Config::default();
    config
        .modes
        .get_mut("default")
        .expect("default mode must exist")
        .binds
        .push(Keybind {
            chord: KeyChord {
                modifiers: vec![Modifier::Super],
                key: "Return".to_string(),
                raw: "Mod4+Return".to_string(),
            },
            allow_when_locked: false,
            allow_when_inhibited: false,
            repeat: false,
            action: ShellAction::Core(CoreAction::FocusWorkspace {
                name: "2".to_string(),
            }),
        });

    let mut comp = HeadlessCompositor::new(config);
    let mid = comp.add_output("DP-1", (800, 600), 1.0, (0, 0));

    let mut ime = TestClient::connect(&mut comp);
    let ime_mgr = ime.data.input_method_manager.clone().unwrap();
    let ime_seat = ime.data.seat.clone().unwrap();
    let input_method = ime_mgr.get_input_method(&ime_seat, &ime.qh(), ());
    ime.roundtrip(&mut comp);

    let mut app = TestClient::connect(&mut comp);
    let _app_kb = app.data.seat.clone().unwrap().get_keyboard(&app.qh(), ());
    let (_app_surf, _xdg, _tl, _dec, _fs, _pool, _buf) =
        app.create_mapped_toplevel(&mut comp, "org.example.App", "App");
    let ti_mgr = app.data.text_input_manager.clone().unwrap();
    let text_input = ti_mgr.get_text_input(&app.data.seat.clone().unwrap(), &app.qh(), ());
    app.roundtrip(&mut comp);

    text_input.enable();
    text_input.commit();
    app.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    // Mock IME grabs the seat keyboard.
    let _grab = input_method.grab_keyboard(&ime.qh(), ());
    ime.roundtrip(&mut comp);
    assert!(comp.state().seat.input_method().keyboard_grabbed());
    assert!(ime.data.ime_grab_keymap_count >= 1);
    assert!(ime.data.ime_grab_repeat_info.is_some());

    // Normal key ('a': evdev 30 -> xkb 38) forwards to the IME grab, not the app's wl_keyboard.
    app.data.keyboard_keys.clear();
    ime.data.ime_grab_keys.clear();
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(30 + 8),
        KeyState::Pressed,
        InputTime::from_millis(10),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(30 + 8),
        KeyState::Released,
        InputTime::from_millis(20),
    );
    ime.roundtrip(&mut comp);
    app.roundtrip(&mut comp);

    assert_eq!(
        ime.data.ime_grab_keys,
        vec![
            (30, wl_keyboard::KeyState::Pressed),
            (30, wl_keyboard::KeyState::Released),
        ],
        "unmatched keys must be forwarded to the IME keyboard grab"
    );
    assert!(
        app.data.keyboard_keys.is_empty(),
        "focused app wl_keyboard must not receive keys while IME holds keyboard grab"
    );

    // Compositor keybind (Super_L: evdev 125, Return: evdev 28) takes precedence over IME grab.
    ime.data.ime_grab_keys.clear();
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(125 + 8),
        KeyState::Pressed,
        InputTime::from_millis(30),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(28 + 8),
        KeyState::Pressed,
        InputTime::from_millis(40),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(28 + 8),
        KeyState::Released,
        InputTime::from_millis(50),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(125 + 8),
        KeyState::Released,
        InputTime::from_millis(60),
    );
    ime.roundtrip(&mut comp);

    let active_ws = comp.state().core.monitors[mid].active_workspace;
    assert_eq!(
        comp.state().core.workspaces[active_ws].name,
        "2",
        "compositor keybind must execute even while IME holds keyboard grab"
    );
    assert!(
        !ime.data.ime_grab_keys.iter().any(|&(k, _)| k == 28),
        "intercepted compositor keybind key must not leak to IME keyboard grab"
    );

    // VT switch (Ctrl_L: evdev 29 + Alt_L: evdev 56 + F2: evdev 60 -> XF86Switch_VT_2) takes
    // precedence over IME grab.
    ime.data.ime_grab_keys.clear();
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(29 + 8),
        KeyState::Pressed,
        InputTime::from_millis(70),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(56 + 8),
        KeyState::Pressed,
        InputTime::from_millis(80),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(60 + 8),
        KeyState::Pressed,
        InputTime::from_millis(90),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(60 + 8),
        KeyState::Released,
        InputTime::from_millis(100),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(56 + 8),
        KeyState::Released,
        InputTime::from_millis(110),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(29 + 8),
        KeyState::Released,
        InputTime::from_millis(120),
    );
    ime.roundtrip(&mut comp);

    assert_eq!(
        comp.state().pending_vt_switch,
        Some(2),
        "VT switch chord must intercept before IME keyboard grab"
    );
    assert!(
        !ime.data.ime_grab_keys.iter().any(|&(k, _)| k == 60),
        "VT switch key must not leak to IME keyboard grab"
    );
}

#[test]
fn ime_session_lock_suppresses_text_input_and_unsets_keyboard_grab() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (800, 600), 1.0, (0, 0));

    let mut ime = TestClient::connect(&mut comp);
    let ime_mgr = ime.data.input_method_manager.clone().unwrap();
    let ime_seat = ime.data.seat.clone().unwrap();
    let input_method = ime_mgr.get_input_method(&ime_seat, &ime.qh(), ());
    ime.roundtrip(&mut comp);

    let mut app = TestClient::connect(&mut comp);
    let (_app_surf, _xdg, _tl, _dec, _fs, _pool, _buf) =
        app.create_mapped_toplevel(&mut comp, "org.example.App", "App");
    let ti_mgr = app.data.text_input_manager.clone().unwrap();
    let text_input = ti_mgr.get_text_input(&app.data.seat.clone().unwrap(), &app.qh(), ());
    app.roundtrip(&mut comp);

    text_input.enable();
    text_input.commit();
    app.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    let _grab = input_method.grab_keyboard(&ime.qh(), ());
    ime.roundtrip(&mut comp);
    assert!(comp.state().seat.input_method().keyboard_grabbed());

    // Lock the session with a dedicated lock client and map its lock surface.
    let mut locker = TestClient::connect(&mut comp);
    let lock_mgr = locker.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&locker.qh(), ());
    let lock_surf = locker
        .data
        .compositor
        .clone()
        .unwrap()
        .create_surface(&locker.qh(), ());
    let lock_output = locker.data.outputs[0].clone();
    let _lock_surface = lock.get_lock_surface(&lock_surf, &lock_output, &locker.qh(), ());
    locker.roundtrip(&mut comp);
    assert!(locker.data.lock_locked);

    let (_lock_pool, lock_buf) =
        create_shm_buffer(locker.data.shm.as_ref().unwrap(), &locker.qh(), 800, 600);
    lock_surf.attach(Some(&lock_buf), 0, 0);
    lock_surf.commit();
    locker.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);
    app.roundtrip(&mut comp);

    // Text input must be left/cleared and IME deactivated when locked.
    assert!(
        comp.state().seat.text_input().focus().is_none(),
        "lock surface must never hold text_input focus"
    );
    assert!(app.data.text_input_leave_count >= 1);
    assert!(ime.data.ime_deactivate_count >= 1);

    // Even if lock client creates a text_input, it must not receive enter or activate the IME.
    let locker_ti = locker
        .data
        .text_input_manager
        .clone()
        .unwrap()
        .get_text_input(&locker.data.seat.clone().unwrap(), &locker.qh(), ());
    locker_ti.enable();
    locker_ti.commit();
    locker.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);
    assert_eq!(locker.data.text_input_enter_count, 0);
    assert_eq!(ime.data.ime_activate_count, 1);

    // Keystrokes while locked must go to the lock surface and NEVER to the IME keyboard grab.
    locker.data.keyboard_keys.clear();
    ime.data.ime_grab_keys.clear();
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(48 + 8), // 'b'
        KeyState::Pressed,
        InputTime::from_millis(200),
    );
    locker.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    assert_eq!(
        locker.data.keyboard_keys,
        vec![(48, wl_keyboard::KeyState::Pressed)],
        "lock surface must receive password keystrokes"
    );
    assert!(
        ime.data.ime_grab_keys.is_empty(),
        "IME keyboard grab MUST NOT receive keystrokes while session is locked"
    );

    // Even if the IME re-requests grab_keyboard while locked, defensive unset_grab protects
    // subsequent lock-screen keystrokes.
    let _grab2 = input_method.grab_keyboard(&ime.qh(), ());
    ime.roundtrip(&mut comp);
    locker.data.keyboard_keys.clear();
    ime.data.ime_grab_keys.clear();
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(46 + 8), // 'c'
        KeyState::Pressed,
        InputTime::from_millis(210),
    );
    locker.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    assert_eq!(
        locker.data.keyboard_keys,
        vec![(46, wl_keyboard::KeyState::Pressed)]
    );
    assert!(
        ime.data.ime_grab_keys.is_empty(),
        "IME grab re-acquired while locked must be unset before forwarding keys"
    );

    // Unlock and confirm text_input focus returns to the app surface.
    lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);
    app.roundtrip(&mut comp);
    assert!(
        app.data.text_input_entered.is_some(),
        "app must regain text_input focus after session unlock"
    );
}

#[test]
fn ime_popup_hit_test_routes_to_ime_without_stealing_focus_and_accumulates_subsurface_offset() {
    use smithay::wayland::input_method::InputMethodHandler;

    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (800, 600), 1.0, (0, 0));

    // Mock IME client binds zwp_input_method_manager_v2.
    let mut ime = TestClient::connect(&mut comp);
    let ime_mgr = ime
        .data
        .input_method_manager
        .clone()
        .expect("zwp_input_method_manager_v2 must be advertised");
    let ime_seat = ime.data.seat.clone().unwrap();
    let input_method = ime_mgr.get_input_method(&ime_seat, &ime.qh(), ());
    ime.roundtrip(&mut comp);

    // Text client maps a toplevel with a subsurface positioned at (30, 45).
    let mut app = TestClient::connect(&mut comp);
    let (app_surf, _xdg, _tl, _dec, _fs, _pool, _buf) =
        app.create_mapped_toplevel(&mut comp, "org.example.SubEditor", "SubEditor");
    let app_win_id = comp
        .state()
        .core
        .derived_focused_window()
        .expect("app window focused");
    let app_comp = app.data.compositor.clone().unwrap();
    let app_subcomp = app.data.subcompositor.clone().unwrap();
    let app_shm = app.data.shm.clone().unwrap();
    let sub_surf = app_comp.create_surface(&app.qh(), ());
    let sub = app_subcomp.get_subsurface(&sub_surf, &app_surf, &app.qh(), ());
    sub.set_position(30, 45);
    let (_sub_pool, sub_buf) = create_shm_buffer(&app_shm, &app.qh(), 200, 100);
    sub_surf.attach(Some(&sub_buf), 0, 0);
    sub_surf.commit();
    app_surf.commit();
    app.roundtrip(&mut comp);

    // Verify `parent_geometry` accumulates subsurface offset (30, 45) relative to root surface.
    let root_wl = comp
        .state()
        .mapped_windows
        .get(&app_win_id)
        .and_then(leaf::state::ManagedWindow::wl_surface)
        .expect("root wl_surface");
    let root_geo = comp.state().parent_geometry(&root_wl);
    let mut found_sub = None;
    smithay::wayland::compositor::with_surface_tree_downward(
        &root_wl,
        (),
        |s, _, ()| {
            if *s != root_wl && found_sub.is_none() {
                found_sub = Some(s.clone());
            }
            smithay::wayland::compositor::TraversalAction::DoChildren(())
        },
        |_, _, ()| {},
        |_, _, ()| true,
    );
    let sub_server_surface = found_sub.expect("child subsurface must exist in surface tree");
    let sub_geo = comp.state().parent_geometry(&sub_server_surface);
    assert_eq!(
        (
            sub_geo.loc.x - root_geo.loc.x,
            sub_geo.loc.y - root_geo.loc.y
        ),
        (30, 45),
        "parent_geometry must accumulate SubsurfaceCachedState::location"
    );

    // Enable text input and create an IME candidate popup surface.
    let ti_mgr = app.data.text_input_manager.clone().unwrap();
    let app_seat = app.data.seat.clone().unwrap();
    let text_input = ti_mgr.get_text_input(&app_seat, &app.qh(), ());
    app.roundtrip(&mut comp);
    text_input.enable();
    text_input.set_cursor_rectangle(40, 30, 2, 18);
    text_input.commit();
    app.roundtrip(&mut comp);
    ime.roundtrip(&mut comp);

    let ime_comp = ime.data.compositor.clone().unwrap();
    let ime_shm = ime.data.shm.clone().unwrap();
    let popup_surf = ime_comp.create_surface(&ime.qh(), ());
    let _ime_popup = input_method.get_input_popup_surface(&popup_surf, &ime.qh(), ());
    let (_popup_pool, popup_buf) = create_shm_buffer(&ime_shm, &ime.qh(), 120, 40);
    popup_surf.attach(Some(&popup_buf), 0, 0);
    popup_surf.damage_buffer(0, 0, 120, 40);
    popup_surf.commit();
    ime.roundtrip(&mut comp);

    let popup_loc = leaf::handlers::input_method::resolve_ime_popup_placement(
        comp.state(),
        &comp.state().ime_popups[0],
        mid,
    )
    .expect("IME popup must resolve placement on DP-1");

    // Hit-testing inside the IME popup must return `window_id: None`, `is_popup: true`, and
    // target the IME popup's surface (not the app window underneath).
    let click_pos =
        smithay::utils::Point::from((f64::from(popup_loc.x) + 20.0, f64::from(popup_loc.y) + 15.0));
    let hit = pointer::hit_test(comp.state(), click_pos).expect("hit inside IME popup");
    assert!(hit.is_popup, "IME popup hit must have is_popup = true");
    assert_eq!(
        hit.window_id, None,
        "IME popup hit must have window_id = None so it does not steal tiling focus"
    );
    let hit_surface = hit
        .surface
        .and_then(|(t, _)| t.wl_surface())
        .expect("IME popup hit must resolve to a WlSurface");
    assert_eq!(
        hit_surface,
        *comp.state().ime_popups[0].wl_surface(),
        "IME popup hit must resolve to the IME popup surface"
    );

    // Moving and clicking on the IME popup must keep tiling focus on `app_win_id`.
    pointer::handle_pointer_motion_at(comp.state_mut(), click_pos, InputTime::from_millis(10));
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        smithay::backend::input::ButtonState::Pressed,
        InputTime::from_millis(20),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        smithay::backend::input::ButtonState::Released,
        InputTime::from_millis(30),
    );
    assert_eq!(
        comp.state().core.derived_focused_window(),
        Some(app_win_id),
        "clicking IME candidate popup must not steal tiling focus from the editor"
    );
}

#[test]
fn ext_workspace_destroy_tombstone_prevents_reannouncement() {
    use leaf::handlers::ext_workspace;

    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Map a window on workspace "1", then switch to workspace "2" so both "1" and "2" are active.
    let mut app = TestClient::connect(&mut comp);
    let (_s1, _x1, _tl1, _d1, _fs1, _p1, _b1) =
        app.create_mapped_toplevel(&mut comp, "app.ws1", "WS1");
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();

    let mut bar = TestClient::connect(&mut comp);
    bar.roundtrip(&mut comp);
    assert_eq!(bar.data.ext_workspaces.len(), 2);

    // Client destroys the handle for workspace "2" while workspace "2" remains active.
    let (ws2_key, ws2_handle) = bar
        .data
        .ext_workspaces
        .iter()
        .find(|(_, (_, name, _, removed))| !removed && name == "2")
        .map(|(k, (h, _, _, _))| (*k, h.clone()))
        .expect("workspace 2 handle must exist");
    ws2_handle.destroy();
    bar.data.ext_workspaces.remove(&ws2_key);
    bar.roundtrip(&mut comp);

    let count_after_destroy = bar.data.ext_workspaces.len();
    assert_eq!(count_after_destroy, 1);

    // Triggering subsequent syncs while workspace "2" stays active must NOT re-announce it.
    ext_workspace::sync_ext_workspaces(comp.state_mut());
    bar.roundtrip(&mut comp);
    assert_eq!(
        bar.data.ext_workspaces.len(),
        1,
        "destroyed ext_workspace handle must stay tombstoned while workspace remains active"
    );

    // Switching back to workspace "1" removes empty workspace "2" (clearing the tombstone).
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    bar.roundtrip(&mut comp);
    assert_eq!(bar.data.ext_workspaces.len(), 1);

    // Re-entering workspace "2" after it left active_ids must announce a fresh handle.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    bar.roundtrip(&mut comp);
    assert!(
        bar.data
            .ext_workspaces
            .values()
            .any(|(_, name, _, removed)| !removed && name == "2"),
        "workspace 2 should be re-announced once it leaves active_ids and becomes active again"
    );
}

#[test]
fn xdg_shell_fullscreen_noop_ring_and_locked_always_configure() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (_surf, _xdg, tl, _dec, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "app.fs", "FS");
    client.roundtrip(&mut comp);
    let wid = comp.state().core.derived_focused_window().unwrap();

    // 1. No-op `unset_fullscreen` when not fullscreen must still emit a configure.
    let before = client.data.toplevel_configures.len();
    tl.unset_fullscreen();
    client.roundtrip(&mut comp);
    assert!(
        client.data.toplevel_configures.len() > before,
        "no-op unset_fullscreen must still send xdg_surface.configure"
    );

    // 2. Enter fullscreen, then send no-op `set_fullscreen` -> must still emit a configure.
    tl.set_fullscreen(None);
    client.roundtrip(&mut comp);
    let ws_id = comp.state().core.windows[wid].workspace.unwrap();
    assert_eq!(comp.state().core.workspaces[ws_id].fullscreen, Some(wid));

    let before = client.data.toplevel_configures.len();
    tl.set_fullscreen(None);
    client.roundtrip(&mut comp);
    assert!(
        client.data.toplevel_configures.len() > before,
        "no-op set_fullscreen when already fullscreen must still send xdg_surface.configure"
    );

    // 3. While session-locked, `unset_fullscreen` must NOT mutate fullscreen state and MUST configure.
    comp.state_mut().session_lock = SessionLockState::LockedClientDied;
    let before = client.data.toplevel_configures.len();
    tl.unset_fullscreen();
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().core.workspaces[ws_id].fullscreen,
        Some(wid),
        "unset_fullscreen must be ignored while session is locked"
    );
    assert!(
        client.data.toplevel_configures.len() > before,
        "locked unset_fullscreen must still send xdg_surface.configure"
    );

    // Unlock and exit fullscreen.
    comp.state_mut().session_lock = SessionLockState::Unlocked;
    tl.unset_fullscreen();
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().core.workspaces[ws_id].fullscreen, None);

    // 4. While session-locked, `set_fullscreen` must NOT mutate fullscreen state and MUST configure.
    comp.state_mut().session_lock = SessionLockState::LockedClientDied;
    let before = client.data.toplevel_configures.len();
    tl.set_fullscreen(None);
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().core.workspaces[ws_id].fullscreen,
        None,
        "set_fullscreen must be ignored while session is locked"
    );
    assert!(
        client.data.toplevel_configures.len() > before,
        "locked set_fullscreen must still send xdg_surface.configure"
    );

    // 5. Hidden Ring window `set_fullscreen` (returns Err in core) must still configure.
    comp.state_mut().session_lock = SessionLockState::Unlocked;
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggleWindow { target: None })
        .unwrap();
    assert!(comp.state().core.is_in_ring(wid));
    let before = client.data.toplevel_configures.len();
    tl.set_fullscreen(None);
    client.roundtrip(&mut comp);
    assert!(
        client.data.toplevel_configures.len() > before,
        "rejected set_fullscreen on hidden Ring window must still send xdg_surface.configure"
    );
}

#[test]
fn dispatch_destroyed_cleans_up_protocol_resources_on_client_disconnect() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // 1. Abrupt disconnect of a client holding `ext_workspace_manager_v1` and a pending
    //    `zwlr_screencopy_frame_v1`.
    {
        let mut client = TestClient::connect(&mut comp);
        client.roundtrip(&mut comp);
        assert_eq!(comp.state().ext_workspace_state.instance_count(), 1);

        let sc_mgr = client
            .data
            .screencopy_manager
            .clone()
            .expect("zwlr_screencopy_manager_v1 must be bound");
        let wl_out = client.data.outputs[0].clone();
        let frame = sc_mgr.capture_output(0, &wl_out, &client.qh(), ());
        client.roundtrip(&mut comp);
        let (_pool, buf) = client.create_shm_buffer(1920, 1080);
        frame.copy(&buf);
        client.roundtrip(&mut comp);
        assert_eq!(comp.state().pending_screencopies.len(), 1);
        // Drop `client` abruptly without sending Stop / Destroy.
    }
    comp.dispatch();
    assert_eq!(
        comp.state().ext_workspace_state.instance_count(),
        0,
        "ext_workspace_manager_v1 instance must be removed on abrupt client disconnect"
    );
    assert!(
        comp.state().pending_screencopies.is_empty(),
        "pending_screencopies must be cleaned up on abrupt client disconnect"
    );

    // 2. Abrupt disconnect of a client holding `zwlr_output_manager_v1`, a queued udev
    //    `zwlr_output_configuration_v1`, and a `zwlr_output_power_v1` handle.
    comp.state_mut().udev_backend_active = true;
    {
        let stream = comp.connect_client().unwrap();
        let conn = Connection::from_socket(stream).unwrap();
        let mut queue = conn.new_event_queue::<OutputMgmtClientData>();
        let qh = queue.handle();
        let mut data = OutputMgmtClientData::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);

        assert_eq!(comp.state().output_management_state.manager_count(), 1);

        let mgr = data.wlr_output_manager.clone().unwrap();
        let power_mgr = data.wlr_power_manager.clone().unwrap();
        let wl_out = data.wl_outputs[0].clone();
        let _power = power_mgr.get_output_power(&wl_out, &qh, ());

        let head = data.heads.values().next().unwrap().0.clone();
        let cfg = mgr.create_configuration(data.last_serial.unwrap(), &qh, ());
        let _cfg_head = cfg.enable_head(&head, &qh, ());
        cfg.test();
        pump_output_mgmt(&mut comp, &conn, &mut queue, &mut data);

        assert_eq!(comp.state().pending_output_configs.len(), 1);
        assert_eq!(comp.state().output_power_manager_state.control_count(), 1);
        // Drop connection abruptly without Destroy / Stop.
    }
    comp.dispatch();
    assert_eq!(
        comp.state().output_management_state.manager_count(),
        0,
        "zwlr_output_manager_v1 instance must be removed on abrupt client disconnect"
    );
    assert!(
        comp.state().pending_output_configs.is_empty(),
        "pending_output_configs must be cleaned up on abrupt client disconnect"
    );
    assert_eq!(
        comp.state().output_power_manager_state.control_count(),
        0,
        "zwlr_output_power_v1 controls must be cleaned up on abrupt client disconnect"
    );
}

#[test]
fn xdg_toplevel_v6_suspended_across_visibility_transitions_without_duplicate_configures() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client_a = TestClient::connect(&mut comp);
    let mut client_b = TestClient::connect(&mut comp);

    let (_sa, _xa, tl_a, da, _fa, _pa, _ba) =
        client_a.create_mapped_toplevel(&mut comp, "app.a", "Win A");
    let (_sb, _xb, tl_b, db, _fb, _pb, _bb) =
        client_b.create_mapped_toplevel(&mut comp, "app.b", "Win B");
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    let is_suspended = |client: &TestClient| {
        client
            .data
            .toplevel_configures
            .last()
            .is_some_and(|c| c.states.contains(&xdg_toplevel::State::Suspended))
    };

    assert!(
        !is_suspended(&client_a),
        "visible win A must not start suspended"
    );
    assert!(
        !is_suspended(&client_b),
        "visible win B must not start suspended"
    );

    // 1. Workspace switch -> both windows on WS 1 become Suspended; repeated reconcile emits 0 duplicates.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        is_suspended(&client_a),
        "win A on unviewed workspace must be Suspended"
    );
    assert!(
        is_suspended(&client_b),
        "win B on unviewed workspace must be Suspended"
    );

    let a_cfg_count = client_a.data.toplevel_configures.len();
    let b_cfg_count = client_b.data.toplevel_configures.len();
    comp.state_mut().reconcile_suspended_states();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert_eq!(
        client_a.data.toplevel_configures.len(),
        a_cfg_count,
        "reconcile with unchanged visibility must not emit duplicate configure for win A"
    );
    assert_eq!(
        client_b.data.toplevel_configures.len(),
        b_cfg_count,
        "reconcile with unchanged visibility must not emit duplicate configure for win B"
    );

    // Switch back to WS 1 -> Suspended cleared.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        !is_suspended(&client_a),
        "win A must clear Suspended when returning to WS 1"
    );
    assert!(
        !is_suspended(&client_b),
        "win B must clear Suspended when returning to WS 1"
    );

    // 2. Monocle mode -> occluded sibling becomes Suspended; focused stays unsuspended.
    // Win B is currently focused (most recently mapped); toggling monocle hides Win A.
    comp.state_mut()
        .apply_core_action(CoreAction::SetLayout {
            selection: LayoutSelection::Toggle,
        })
        .unwrap();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        is_suspended(&client_a),
        "monocle-occluded win A must be Suspended"
    );
    assert!(
        !is_suspended(&client_b),
        "monocle-visible win B must not be Suspended"
    );

    let a_cfg_count = client_a.data.toplevel_configures.len();
    comp.state_mut().reconcile_suspended_states();
    client_a.roundtrip(&mut comp);
    assert_eq!(
        client_a.data.toplevel_configures.len(),
        a_cfg_count,
        "repeated monocle reconcile must not emit duplicate configure"
    );

    comp.state_mut()
        .apply_core_action(CoreAction::SetLayout {
            selection: LayoutSelection::Toggle,
        })
        .unwrap();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        !is_suspended(&client_a),
        "exiting monocle must clear Suspended on win A"
    );

    // 3. Fullscreen -> occluded sibling becomes Suspended; fullscreen window stays unsuspended.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        is_suspended(&client_a),
        "fullscreen-occluded win A must be Suspended"
    );
    assert!(
        !is_suspended(&client_b),
        "fullscreen win B must not be Suspended"
    );

    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        !is_suspended(&client_a),
        "exiting fullscreen must clear Suspended on win A"
    );

    // 4. Ring -> hidden window becomes Suspended; toggling Ring visible clears Suspended.
    comp.state_mut()
        .apply_core_action(CoreAction::RingToggleWindow { target: None })
        .unwrap();
    client_b.roundtrip(&mut comp);
    assert!(
        is_suspended(&client_b),
        "window hidden in the Ring must be Suspended"
    );

    let b_cfg_count = client_b.data.toplevel_configures.len();
    comp.state_mut().reconcile_suspended_states();
    client_b.roundtrip(&mut comp);
    assert_eq!(
        client_b.data.toplevel_configures.len(),
        b_cfg_count,
        "repeated Ring reconcile must not emit duplicate configure"
    );

    comp.state_mut()
        .apply_core_action(CoreAction::RingToggle)
        .unwrap();
    client_b.roundtrip(&mut comp);
    assert!(
        !is_suspended(&client_b),
        "visible Ring window must clear Suspended"
    );

    // 5. DPMS Off / On -> all windows on DP-1 become Suspended when Off, clear when On.
    assert!(comp.state_mut().set_output_power("DP-1", false));
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        is_suspended(&client_a),
        "win A on DPMS-off output must be Suspended"
    );
    assert!(
        is_suspended(&client_b),
        "win B on DPMS-off output must be Suspended"
    );

    let a_cfg_count = client_a.data.toplevel_configures.len();
    assert!(comp.state_mut().set_output_power("DP-1", false));
    client_a.roundtrip(&mut comp);
    assert_eq!(
        client_a.data.toplevel_configures.len(),
        a_cfg_count,
        "no-op DPMS Off must not emit duplicate configure"
    );

    assert!(comp.state_mut().set_output_power("DP-1", true));
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        !is_suspended(&client_a),
        "win A on DPMS-on output must clear Suspended"
    );
    assert!(
        !is_suspended(&client_b),
        "win B on DPMS-on output must clear Suspended"
    );

    // 6. Session lock / unlock -> all desktop toplevels become Suspended when locked, clear on unlock.
    let mut lock_client = TestClient::connect(&mut comp);
    let lock_mgr = lock_client
        .data
        .session_lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1 must be advertised");
    let lock = lock_mgr.lock(&lock_client.qh(), ());
    lock_client.roundtrip(&mut comp);
    assert!(lock_client.data.lock_locked);
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        is_suspended(&client_a),
        "win A must be Suspended while session is locked"
    );
    assert!(
        is_suspended(&client_b),
        "win B must be Suspended while session is locked"
    );

    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        !is_suspended(&client_a),
        "win A must clear Suspended on session unlock"
    );
    assert!(
        !is_suspended(&client_b),
        "win B must clear Suspended on session unlock"
    );

    // 7. Destroying toplevels prunes `window_suspended_state`.
    assert_eq!(comp.state().window_suspended_state.len(), 2);
    da.destroy();
    db.destroy();
    tl_a.destroy();
    tl_b.destroy();
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(
        comp.state().window_suspended_state.is_empty(),
        "destroying toplevels must prune window_suspended_state"
    );
}

#[test]
fn xdg_toplevel_pre_v6_never_receives_suspended_or_redundant_configures() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect_with_xdg_version(&mut comp, 5);
    let (_s, _x, _tl, _d, _f, _p, _b) =
        client.create_mapped_toplevel(&mut comp, "legacy.app", "Legacy v5");
    client.roundtrip(&mut comp);

    assert!(
        comp.state().window_suspended_state.is_empty(),
        "pre-v6 client must never be tracked in window_suspended_state"
    );
    let baseline = client.data.toplevel_configures.len();

    // Workspace switch away, DPMS off/on, and session lock/unlock must not emit redundant
    // Suspended configures to a v5 client.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    assert!(comp.state_mut().set_output_power("DP-1", false));
    assert!(comp.state_mut().set_output_power("DP-1", true));
    let mut lock_client = TestClient::connect(&mut comp);
    let lock = lock_client
        .data
        .session_lock_manager
        .clone()
        .unwrap()
        .lock(&lock_client.qh(), ());
    lock_client.roundtrip(&mut comp);
    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
    client.roundtrip(&mut comp);

    assert_eq!(
        client.data.toplevel_configures.len(),
        baseline,
        "pre-v6 client must not receive redundant configures on visibility transitions"
    );
    assert!(
        client
            .data
            .toplevel_configures
            .iter()
            .all(|cfg| !cfg.states.contains(&xdg_toplevel::State::Suspended)),
        "pre-v6 client must never receive xdg_toplevel::State::Suspended"
    );
    assert!(comp.state().window_suspended_state.is_empty());
}

#[test]
fn idle_inhibit_dpms_visibility_and_per_surface_refcounting() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (win_wl, _x, _t, _d, _f, _p, _b) =
        client.create_mapped_toplevel(&mut comp, "mpv", "video player");

    let qh = client.qh();
    let notifier = client.data.idle_notifier.clone().unwrap();
    let seat = client.data.seat.clone().unwrap();
    let _notif = notifier.get_idle_notification(150, &seat, &qh, ());
    let inhibit_mgr = client.data.idle_inhibit_manager.clone().unwrap();

    // 1. Per-surface refcounting: 2 inhibits + 1 uninhibit stays inhibited; 2nd uninhibit clears.
    let inh1 = inhibit_mgr.create_inhibitor(&win_wl, &qh, ());
    let inh2 = inhibit_mgr.create_inhibitor(&win_wl, &qh, ());
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state()
            .idle_inhibiting_surfaces
            .values()
            .map(|(_, count)| *count)
            .collect::<Vec<_>>(),
        vec![2],
        "two inhibitors on the same surface must record refcount == 2"
    );

    inh1.destroy();
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state()
            .idle_inhibiting_surfaces
            .values()
            .map(|(_, count)| *count)
            .collect::<Vec<_>>(),
        vec![1],
        "destroying one inhibitor must decrement refcount to 1"
    );

    // Wait past the 150ms timeout -> must remain suppressed because refcount is still 1.
    thread::sleep(Duration::from_millis(220));
    client.roundtrip(&mut comp);
    assert!(
        client.data.idle_events.is_empty(),
        "2 inhibits + 1 uninhibit must keep idle notification suppressed"
    );

    // Destroy 2nd inhibitor -> refcount hits 0, entry removed, `idled` fires.
    inh2.destroy();
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            client.roundtrip(&mut comp);
            client.data.idle_events.len() == 1
        }),
        "destroying 2nd inhibitor must clear inhibition and allow idled"
    );
    assert_eq!(client.data.idle_events, vec!["idled"]);
    assert!(comp.state().idle_inhibiting_surfaces.is_empty());

    // Resume via synthetic pointer activity.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((100.0, 100.0)),
        InputTime::from_millis(10),
    );
    client.roundtrip(&mut comp);
    assert_eq!(client.data.idle_events, vec!["idled", "resumed"]);

    // 2. DPMS Off immediately clears idle inhibition; DPMS On restores it.
    let inh3 = inhibit_mgr.create_inhibitor(&win_wl, &qh, ());
    client.roundtrip(&mut comp);
    thread::sleep(Duration::from_millis(220));
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.idle_events,
        vec!["idled", "resumed"],
        "visible inhibitor on DPMS-on output must suppress idled"
    );

    assert!(comp.state_mut().set_output_power("DP-1", false));
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            client.roundtrip(&mut comp);
            client.data.idle_events.len() >= 3
        }),
        "toggling DPMS off must immediately clear idle inhibition and allow idled"
    );
    assert_eq!(client.data.idle_events, vec!["idled", "resumed", "idled"]);

    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((120.0, 120.0)),
        InputTime::from_millis(20),
    );
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.idle_events,
        vec!["idled", "resumed", "idled", "resumed"]
    );

    assert!(comp.state_mut().set_output_power("DP-1", true));
    thread::sleep(Duration::from_millis(220));
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.idle_events,
        vec!["idled", "resumed", "idled", "resumed"],
        "toggling DPMS back on must restore idle inhibition for visible inhibiting surface"
    );
    inh3.destroy();
    client.roundtrip(&mut comp);

    // 3. Layer-shell and session-lock surface visibility must respect DPMS power.
    let bar_wl = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let bar_layer = client.data.layer_shell.as_ref().unwrap().get_layer_surface(
        &bar_wl,
        None,
        ClientLayer::Top,
        "dpms-bar".to_string(),
        &qh,
        (),
    );
    bar_layer.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    bar_layer.set_size(0, 32);
    bar_wl.commit();
    client.roundtrip(&mut comp);
    let (_bar_pool, bar_buf) = client.create_shm_buffer(1920, 32);
    bar_wl.attach(Some(&bar_buf), 0, 0);
    bar_wl.commit();
    client.roundtrip(&mut comp);

    let server_layer_surf = comp
        .state()
        .outputs
        .values()
        .find_map(|out| {
            let map = smithay::desktop::layer_map_for_output(out);
            map.layers().next().map(|l| l.wl_surface().clone())
        })
        .expect("layer surface must be mapped on DP-1");
    assert!(
        comp.state().is_surface_visible(&server_layer_surf),
        "layer surface must be visible when DP-1 is powered on"
    );
    assert!(comp.state_mut().set_output_power("DP-1", false));
    assert!(
        !comp.state().is_surface_visible(&server_layer_surf),
        "layer surface must not be visible when DP-1 is powered off"
    );
    assert!(comp.state_mut().set_output_power("DP-1", true));

    let mut lock_client = TestClient::connect(&mut comp);
    let lock_qh = lock_client.qh();
    let lock = lock_client
        .data
        .session_lock_manager
        .clone()
        .unwrap()
        .lock(&lock_qh, ());
    let lock_wl = lock_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&lock_qh, ());
    let wl_out = lock_client.data.outputs[0].clone();
    let _lock_surf = lock.get_lock_surface(&lock_wl, &wl_out, &lock_qh, ());
    lock_client.roundtrip(&mut comp);
    let (_lock_pool, lock_buf) = lock_client.create_shm_buffer(1920, 1080);
    lock_wl.attach(Some(&lock_buf), 0, 0);
    lock_wl.commit();
    lock_client.roundtrip(&mut comp);

    let server_lock_surf = comp
        .state()
        .outputs
        .values()
        .find_map(|out| {
            comp.state()
                .lock_surface_for_output(out)
                .map(|ls| ls.wl_surface().clone())
        })
        .expect("lock surface must exist on DP-1");
    assert!(
        comp.state().is_surface_visible(&server_lock_surf),
        "lock surface must be visible when DP-1 is powered on"
    );
    assert!(comp.state_mut().set_output_power("DP-1", false));
    assert!(
        !comp.state().is_surface_visible(&server_lock_surf),
        "lock surface must not be visible when DP-1 is powered off"
    );
    assert!(comp.state_mut().set_output_power("DP-1", true));
    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);

    // 4. Disconnecting a client with multiple inhibitors on a surface prunes the entry cleanly.
    {
        let mut temp_client = TestClient::connect(&mut comp);
        let tqh = temp_client.qh();
        let (temp_wl, _tx, _tt, _td, _tf, _tp, _tb) =
            temp_client.create_mapped_toplevel(&mut comp, "temp.vid", "Temp");
        let temp_mgr = temp_client.data.idle_inhibit_manager.clone().unwrap();
        let _ti1 = temp_mgr.create_inhibitor(&temp_wl, &tqh, ());
        let _ti2 = temp_mgr.create_inhibitor(&temp_wl, &tqh, ());
        temp_client.roundtrip(&mut comp);
        assert_eq!(comp.state().idle_inhibiting_surfaces.len(), 1);
    }
    comp.dispatch();
    comp.state_mut().update_idle_inhibit_state();
    assert!(
        comp.state().idle_inhibiting_surfaces.is_empty(),
        "dead inhibiting surface must be pruned cleanly without leaking refcounts"
    );
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            client.roundtrip(&mut comp);
            client.data.idle_events.len() >= 5
        }),
        "after dead inhibiting client disconnects, idle notification must fire idled"
    );
}

#[test]
fn xdg_activation_startup_spawn_exports_token_cleans_up_on_failure_and_respects_lock() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let ws1 = comp.state().core.workspace_by_name("1").unwrap();

    // 1. Successful spawn mints a startup token bound to ws1 and exports XDG_ACTIVATION_TOKEN.
    let out_path = unique_temp_path("leaf-startup-token", "txt");
    let _ = fs::remove_file(&out_path);
    let script = format!(
        "printf '%s' \"$XDG_ACTIVATION_TOKEN\" > '{}'",
        out_path.display()
    );
    let argv = vec!["sh".to_string(), "-c".to_string(), script];
    leaf::input::spawn_command_in_dir(comp.state_mut(), &argv, None)
        .expect("spawn_command_in_dir should succeed");

    assert_eq!(
        comp.state().startup_activation_tokens.len(),
        1,
        "successful spawn must record one startup activation token"
    );
    let (minted_tok, &bound_ws) = comp
        .state()
        .startup_activation_tokens
        .iter()
        .next()
        .unwrap();
    let minted_str = minted_tok.as_str().to_string();
    assert_eq!(bound_ws, ws1);

    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            comp.dispatch();
            fs::read_to_string(&out_path)
                .map(|s| s == minted_str)
                .unwrap_or(false)
        }),
        "spawned child must inherit XDG_ACTIVATION_TOKEN matching the minted compositor token"
    );
    let _ = fs::remove_file(&out_path);

    // 2. Failed spawn immediately cleans up the minted token from both xdg_activation_state and
    //    startup_activation_tokens.
    let tokens_before = comp.state().xdg_activation_state.tokens().count();
    let startup_before = comp.state().startup_activation_tokens.len();
    let bad_argv = vec!["/nonexistent-leaf-startup-test-binary-xyz".to_string()];
    assert!(
        leaf::input::spawn_command_in_dir(comp.state_mut(), &bad_argv, None).is_err(),
        "spawning a non-existent binary must fail"
    );
    assert_eq!(
        comp.state().xdg_activation_state.tokens().count(),
        tokens_before,
        "failed spawn must immediately remove minted token from xdg_activation_state"
    );
    assert_eq!(
        comp.state().startup_activation_tokens.len(),
        startup_before,
        "failed spawn must immediately remove minted token from startup_activation_tokens"
    );

    // 3. While session is locked, spawn_command_in_dir must not mint a token or export
    //    XDG_ACTIVATION_TOKEN.
    let mut lock_client = TestClient::connect(&mut comp);
    let lock_qh = lock_client.qh();
    let lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&lock_qh, ());
    lock_client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());

    let locked_path = unique_temp_path("leaf-startup-token-locked", "txt");
    let _ = fs::remove_file(&locked_path);
    let locked_script = format!(
        "printf 'val=%s' \"${{XDG_ACTIVATION_TOKEN:-}}\" > '{}'",
        locked_path.display()
    );
    let locked_argv = vec!["sh".to_string(), "-c".to_string(), locked_script];
    leaf::input::spawn_command_in_dir(comp.state_mut(), &locked_argv, None)
        .expect("spawn while locked still executes command without minting activation token");
    assert_eq!(
        comp.state().startup_activation_tokens.len(),
        startup_before,
        "session-locked spawn must not mint a startup activation token"
    );
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            comp.dispatch();
            fs::read_to_string(&locked_path)
                .map(|s| s == "val=")
                .unwrap_or(false)
        }),
        "session-locked child must not receive XDG_ACTIVATION_TOKEN"
    );
    let _ = fs::remove_file(&locked_path);

    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
}

#[test]
fn xdg_activation_pre_commit_and_post_map_startup_placement_rules_ttl_and_cleanup() {
    use std::time::Instant;

    use leaf_core::{RuleAction, RuleMatcher, WindowRule};
    use smithay::wayland::xdg_activation::XdgActivationTokenData;

    let cfg = Config {
        window_rules: vec![
            WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("^ruled-ws$".to_string()),
                    ..Default::default()
                },
                action: RuleAction {
                    workspace: Some("3".to_string()),
                    ..Default::default()
                },
                one_shot: false,
            },
            WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("^ruled-sp$".to_string()),
                    ..Default::default()
                },
                action: RuleAction {
                    ring: Some(true),
                    ..Default::default()
                },
                one_shot: false,
            },
        ],
        ..Default::default()
    };
    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let ws1 = comp.state().core.workspace_by_name("1").unwrap();

    // Anchor window on workspace "1" so ws1 stays alive when switching to "2".
    let (_w1_wl, _x1, _t1, _d1, _f1, _p1, _b1) =
        client.create_mapped_toplevel(&mut comp, "ws1-anchor", "WS1");

    // Switch to workspace "2" and map a focused window there.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    let ws2 = comp.state().core.workspace_by_name("2").unwrap();
    let (w2_wl, _x2, _t2, _d2, _f2, _p2, _b2) =
        client.create_mapped_toplevel(&mut comp, "ws2-focused", "WS2");
    client.roundtrip(&mut comp);
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&w2_wl));
    let w2_id = comp.state().core.derived_focused_window().unwrap();

    // Helper to seed a compositor startup token bound to `ws` with a custom age.
    let seed_startup_token = |comp: &mut HeadlessCompositor, ws, age: Duration| -> String {
        let data = XdgActivationTokenData {
            timestamp: Instant::now() - age,
            ..XdgActivationTokenData::default()
        };
        let (tok, _) = comp
            .state_mut()
            .xdg_activation_state
            .create_external_token(data);
        let tok = tok.clone();
        let tok_str = tok.as_str().to_string();
        comp.state_mut().startup_activation_tokens.insert(tok, ws);
        tok_str
    };

    // Helper to create an uncommitted xdg_toplevel (before Stage-1 empty commit).
    let create_uncommitted_toplevel = |client: &mut TestClient, app_id: &str| {
        let qh = client.qh();
        let wl_surface = client
            .data
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let xdg_surface =
            client
                .data
                .wm_base
                .as_ref()
                .unwrap()
                .get_xdg_surface(&wl_surface, &qh, false);
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_string());
        toplevel.set_title(app_id.to_string());
        (wl_surface, xdg_surface, toplevel)
    };

    // Helper to finish Stage-1 + Stage-2 on an uncommitted toplevel.
    let finish_two_stage_map =
        |client: &mut TestClient, comp: &mut HeadlessCompositor, wl_surface: &WlSurface| {
            wl_surface.commit();
            client.roundtrip(comp);
            let w = client.data.last_toplevel_configure.width.max(1);
            let h = client.data.last_toplevel_configure.height.max(1);
            let (pool, buf) = client.create_shm_buffer(w, h);
            wl_surface.attach(Some(&buf), 0, 0);
            wl_surface.commit();
            client.roundtrip(comp);
            (pool, buf)
        };

    let act = client.data.xdg_activation.clone().unwrap();

    // 1. Pre-commit startup activation with 30s-old token (> 10s client TTL, < 60s startup TTL):
    //    window lands on ws1 without stealing focus from ws2.
    let tok_30s = seed_startup_token(&mut comp, ws1, Duration::from_secs(30));
    let (pre_wl, _pre_xdg, _pre_tl) = create_uncommitted_toplevel(&mut client, "precommit-app");
    act.activate(tok_30s, &pre_wl);
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().pending_surface_activations.len(),
        1,
        "pre-commit activate must queue PendingSurfaceActivation"
    );
    let (_pre_pool, _pre_buf) = finish_two_stage_map(&mut client, &mut comp, &pre_wl);
    assert!(
        comp.state().pending_surface_activations.is_empty(),
        "Stage-1/Stage-2 must consume queued startup activation"
    );
    let pre_win = comp
        .state()
        .core
        .windows
        .values()
        .find(|w| w.meta.app_id.as_deref() == Some("precommit-app"))
        .expect("precommit-app must be mapped");
    assert_eq!(
        pre_win.workspace,
        Some(ws1),
        "30s-old startup token must place pre-commit window on originating workspace ws1"
    );
    assert!(!pre_win.explicit_workspace_rule);
    assert_eq!(
        comp.state().core.derived_focused_window(),
        Some(w2_id),
        "startup placement on unviewed ws1 must not steal focus from ws2"
    );
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&w2_wl));

    // 2. Expired startup token (65s old > 60s startup TTL) is ignored; window lands on active ws2.
    let tok_expired = seed_startup_token(&mut comp, ws1, Duration::from_secs(65));
    let (exp_wl, _exp_xdg, _exp_tl) = create_uncommitted_toplevel(&mut client, "expired-app");
    act.activate(tok_expired, &exp_wl);
    client.roundtrip(&mut comp);
    assert!(
        comp.state().pending_surface_activations.is_empty(),
        "expired startup token must not queue activation"
    );
    let (_exp_pool, _exp_buf) = finish_two_stage_map(&mut client, &mut comp, &exp_wl);
    let exp_win = comp
        .state()
        .core
        .windows
        .values()
        .find(|w| w.meta.app_id.as_deref() == Some("expired-app"))
        .expect("expired-app must be mapped");
    assert_eq!(
        exp_win.workspace,
        Some(ws2),
        "expired startup token must fall back to active workspace ws2"
    );

    // Re-focus w2_id on ws2 before testing post-map startup token placement.
    comp.state_mut()
        .apply_core_event(leaf_core::CoreEvent::PointerFocusWindow { window_id: w2_id });
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().core.derived_focused_window(), Some(w2_id));

    // 3. Post-map startup token moves plain window to ws1 without stealing focus from ws2.
    let (post_wl, _post_xdg, _post_tl, _post_d, _post_f, _post_p, _post_b) =
        client.create_mapped_toplevel(&mut comp, "postmap-app", "PostMap");
    client.roundtrip(&mut comp);
    let tok_post = seed_startup_token(&mut comp, ws1, Duration::from_secs(2));
    act.activate(tok_post, &post_wl);
    client.roundtrip(&mut comp);
    let post_win = comp
        .state()
        .core
        .windows
        .values()
        .find(|w| w.meta.app_id.as_deref() == Some("postmap-app"))
        .expect("postmap-app must exist");
    assert_eq!(
        post_win.workspace,
        Some(ws1),
        "post-map startup token must move plain window to originating workspace ws1"
    );
    assert_eq!(
        comp.state().core.monitors[comp.state().core.focused_monitor.unwrap()].active_workspace,
        ws2,
        "post-map startup token must not switch the active workspace away from ws2"
    );
    assert_eq!(
        comp.state().core.derived_focused_window(),
        Some(w2_id),
        "focus must remain on ws2 after moving postmap-app to ws1"
    );

    // 4. Explicit window-rule `workspace "3"` takes precedence over startup token (both pre-commit
    //    and post-map).
    let tok_rule_ws_pre = seed_startup_token(&mut comp, ws1, Duration::from_secs(1));
    let (rws_wl, _rws_xdg, _rws_tl) = create_uncommitted_toplevel(&mut client, "ruled-ws");
    act.activate(tok_rule_ws_pre, &rws_wl);
    client.roundtrip(&mut comp);
    let (_rws_pool, _rws_buf) = finish_two_stage_map(&mut client, &mut comp, &rws_wl);
    let ws3 = comp.state().core.workspace_by_name("3").unwrap();
    let rws_win_id = comp
        .state()
        .core
        .windows
        .values()
        .find(|w| w.meta.app_id.as_deref() == Some("ruled-ws"))
        .expect("ruled-ws must exist")
        .id;
    assert_eq!(comp.state().core.windows[rws_win_id].workspace, Some(ws3));
    assert!(comp.state().core.windows[rws_win_id].explicit_workspace_rule);

    let tok_rule_ws_post = seed_startup_token(&mut comp, ws1, Duration::from_secs(1));
    act.activate(tok_rule_ws_post, &rws_wl);
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().core.windows[rws_win_id].workspace,
        Some(ws3),
        "post-map startup token must not override explicit_workspace_rule"
    );

    // 5. Explicit window-rule `ring #true` takes precedence over startup token (pre-commit
    //    and post-map).
    let tok_rule_sp_pre = seed_startup_token(&mut comp, ws1, Duration::from_secs(1));
    let (rsp_wl, _rsp_xdg, _rsp_tl) = create_uncommitted_toplevel(&mut client, "ruled-sp");
    act.activate(tok_rule_sp_pre, &rsp_wl);
    client.roundtrip(&mut comp);
    let (_rsp_pool, _rsp_buf) = finish_two_stage_map(&mut client, &mut comp, &rsp_wl);
    let rsp_win_id = comp
        .state()
        .core
        .windows
        .values()
        .find(|w| w.meta.app_id.as_deref() == Some("ruled-sp"))
        .expect("ruled-sp must exist")
        .id;
    assert_eq!(comp.state().core.windows[rsp_win_id].workspace, None);
    assert!(comp.state().core.is_in_ring(rsp_win_id));

    let tok_rule_sp_post = seed_startup_token(&mut comp, ws1, Duration::from_secs(1));
    act.activate(tok_rule_sp_post, &rsp_wl);
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().core.windows[rsp_win_id].workspace,
        None,
        "post-map startup token must not pull Ring window out of the Ring"
    );

    // 6. `toplevel_destroyed` cleans up queued pre-commit activations without leaking.
    let tok_destroy = seed_startup_token(&mut comp, ws1, Duration::from_secs(1));
    let (dst_wl, dst_xdg, dst_tl) = create_uncommitted_toplevel(&mut client, "destroyed-app");
    act.activate(tok_destroy, &dst_wl);
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().pending_surface_activations.len(), 1);
    dst_tl.destroy();
    dst_xdg.destroy();
    dst_wl.destroy();
    client.roundtrip(&mut comp);
    assert!(
        comp.state().pending_surface_activations.is_empty(),
        "toplevel_destroyed must clean up queued pending_surface_activations"
    );

    // 7. Session-locked request_activation ignores startup tokens without queuing or moving.
    let mut lock_client = TestClient::connect(&mut comp);
    let lock_qh = lock_client.qh();
    let lock = lock_client
        .data
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&lock_qh, ());
    lock_client.roundtrip(&mut comp);
    assert!(comp.state().is_session_locked());

    let tok_locked = seed_startup_token(&mut comp, ws1, Duration::from_secs(1));
    let (lck_wl, _lck_xdg, _lck_tl) = create_uncommitted_toplevel(&mut client, "locked-app");
    act.activate(tok_locked, &lck_wl);
    client.roundtrip(&mut comp);
    assert!(
        comp.state().pending_surface_activations.is_empty(),
        "request_activation must be ignored while session is locked"
    );

    lock.unlock_and_destroy();
    lock_client.roundtrip(&mut comp);
}

#[test]
fn floating_size_hints_clamping_configure_keyboard_and_pointer_agree() {
    use leaf_core::{Direction, NodeSelector, Rect, Size};

    let mut cfg = Config::default();
    cfg.theme.border_width = 4;
    let mut comp = HeadlessCompositor::new(cfg);
    let _mid = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (wl, _xdg, tl, _dec, _file, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "float.hints", "Hints");
    client.roundtrip(&mut comp);
    let win_id = comp.state().core.derived_focused_window().unwrap();

    // Float the window with outer frame 408x308 (content 400x300 at border_width = 4).
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(win_id)),
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: Rect::new(100, 100, 408, 308),
        })
        .unwrap();
    client.roundtrip(&mut comp);

    // Client commits min_size = 300x200, max_size = 500x400 (content dimensions).
    tl.set_min_size(300, 200);
    tl.set_max_size(500, 400);
    wl.commit();
    client.roundtrip(&mut comp);

    assert_eq!(
        comp.state().core.windows[win_id].min_size,
        Some(Size::new(300, 200))
    );
    assert_eq!(
        comp.state().core.windows[win_id].max_size,
        Some(Size::new(500, 400))
    );

    // 1. Configure clamping: setting a floating rect smaller than min still configures >= 300x200.
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: Rect::new(100, 100, 120, 100),
        })
        .unwrap();
    client.roundtrip(&mut comp);
    assert_eq!(client.data.last_toplevel_configure.width, 300);
    assert_eq!(client.data.last_toplevel_configure.height, 200);

    // Restore to 408x308 (content 400x300).
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: Rect::new(100, 100, 408, 308),
        })
        .unwrap();
    client.roundtrip(&mut comp);

    // 2. Keyboard resize: shrink East by -500 -> clamps outer frame width to 308 (300 + 2*4).
    comp.state_mut()
        .apply_core_action(CoreAction::Resize {
            direction: Direction::East,
            delta_px: -500,
            target: Some(NodeSelector::Window(win_id)),
        })
        .unwrap();
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().core.windows[win_id].floating_rect.width, 308);
    assert_eq!(client.data.last_toplevel_configure.width, 300);

    // Grow East by +500 -> clamps outer frame width to 508 (500 + 2*4).
    comp.state_mut()
        .apply_core_action(CoreAction::Resize {
            direction: Direction::East,
            delta_px: 500,
            target: Some(NodeSelector::Window(win_id)),
        })
        .unwrap();
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().core.windows[win_id].floating_rect.width, 508);
    assert_eq!(client.data.last_toplevel_configure.width, 500);

    // 3. Interactive pointer resize (client BottomRight resize_request) agrees to the exact pixel
    // (outer frame 308..=508, 208..=408; content 300..=500, 200..=400).
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: Rect::new(100, 100, 408, 308),
        })
        .unwrap();
    client.roundtrip(&mut comp);

    let seat = client.data.seat.as_ref().unwrap().clone();
    let start_x = 450.0;
    let start_y = 350.0;
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((start_x, start_y)),
        InputTime::from_millis(1),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(2),
    );
    client.roundtrip(&mut comp);
    let serial = client.data.last_pointer_button_serial.unwrap();
    tl.resize(&seat, serial, xdg_toplevel::ResizeEdge::BottomRight);
    client.roundtrip(&mut comp);

    // Drag far right & down (+400, +400) -> clamps to max outer frame 508x408.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((start_x + 400.0, start_y + 400.0)),
        InputTime::from_millis(3),
    );
    assert_eq!(
        comp.state().core.windows[win_id].floating_rect,
        Rect::new(100, 100, 508, 408)
    );
    // Drag far left & up (-400, -400) -> clamps to min outer frame 308x208.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((start_x - 400.0, start_y - 400.0)),
        InputTime::from_millis(4),
    );
    assert_eq!(
        comp.state().core.windows[win_id].floating_rect,
        Rect::new(100, 100, 308, 208)
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(5),
    );
    client.roundtrip(&mut comp);
    assert_eq!(client.data.last_toplevel_configure.width, 300);
    assert_eq!(client.data.last_toplevel_configure.height, 200);
}

#[test]
fn window_rule_inhibit_idle_toggles_ext_idle_notifier_and_respects_dpms_and_unmap() {
    use leaf_core::{InhibitIdleRule, NodeSelector, RuleAction, RuleMatcher, WindowRule};

    let mut cfg = Config::default();
    cfg.window_rules.push(WindowRule {
        matcher: RuleMatcher {
            app_id: Some("^video\\.player$".into()),
            ..Default::default()
        },
        action: RuleAction {
            inhibit_idle: Some(InhibitIdleRule::Visible),
            ..Default::default()
        },
        one_shot: false,
    });
    cfg.window_rules.push(WindowRule {
        matcher: RuleMatcher {
            app_id: Some("^fs\\.game$".into()),
            ..Default::default()
        },
        action: RuleAction {
            inhibit_idle: Some(InhibitIdleRule::Fullscreen),
            ..Default::default()
        },
        one_shot: false,
    });
    let mut comp = HeadlessCompositor::new(cfg);
    let _mid = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let qh = client.qh();
    let notifier = client
        .data
        .idle_notifier
        .clone()
        .expect("ext_idle_notifier_v1 must be advertised");
    let seat = client.data.seat.clone().expect("wl_seat must exist");
    // 1. Map `video.player` (inhibit-idle "visible") before arming the idle notification so slow
    //    CI mapping cannot race the timer; idle notification must stay suppressed.
    let (vid_wl, vid_xdg, vid_tl, vid_dec, _vf, _vp, _vb) =
        client.create_mapped_toplevel(&mut comp, "video.player", "Video");
    let _notification = notifier.get_idle_notification(150, &seat, &qh, ());
    client.roundtrip(&mut comp);
    std::thread::sleep(Duration::from_millis(220));
    client.roundtrip(&mut comp);
    assert!(
        client.data.idle_events.is_empty(),
        "visible inhibit-idle window must suppress ext_idle_notifier_v1 idled"
    );

    // 2. DPMS off on DP-1 -> window is no longer visible, so idled must fire!
    assert!(comp.state_mut().set_output_power("DP-1", false));
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            client.roundtrip(&mut comp);
            client.data.idle_events.last() == Some(&"idled")
        }),
        "DPMS-off must release visible inhibit-idle rule and allow idled"
    );

    // Restore DPMS on and reset idle activity.
    assert!(comp.state_mut().set_output_power("DP-1", true));
    comp.state_mut().notify_idle_activity();
    client.roundtrip(&mut comp);
    let events_after_resume = client.data.idle_events.len();

    // 3. Unmap `video.player` -> inhibition clears cleanly and idled fires.
    vid_dec.destroy();
    vid_tl.destroy();
    vid_xdg.destroy();
    vid_wl.destroy();
    client.roundtrip(&mut comp);
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            client.roundtrip(&mut comp);
            client.data.idle_events.len() > events_after_resume
                && client.data.idle_events.last() == Some(&"idled")
        }),
        "unmapping inhibit-idle window must clear inhibition and allow idled"
    );

    // 4. `inhibit-idle "fullscreen"` inhibits only while fullscreen.
    comp.state_mut().notify_idle_activity();
    let (_game_wl, _gx, _gt, _gd, _gf, _gp, _gb) =
        client.create_mapped_toplevel(&mut comp, "fs.game", "Game");
    client.roundtrip(&mut comp);
    let game_wid = comp.state().core.derived_focused_window().unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(game_wid)),
        })
        .unwrap();
    comp.state_mut().notify_idle_activity();
    client.roundtrip(&mut comp);
    let events_in_fs = client.data.idle_events.len();
    std::thread::sleep(Duration::from_millis(220));
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.idle_events.len(),
        events_in_fs,
        "fullscreen inhibit-idle window must suppress idled while fullscreen"
    );

    // Exit fullscreen -> inhibition releases and idled fires.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(game_wid)),
        })
        .unwrap();
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            client.roundtrip(&mut comp);
            client.data.idle_events.len() > events_in_fs
                && client.data.idle_events.last() == Some(&"idled")
        }),
        "exiting fullscreen must release fullscreen inhibit-idle rule"
    );
}

#[test]
fn request_redraw_for_rect_scopes_multi_monitor_damage_and_move_unmap() {
    use leaf_core::Rect;

    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let dp2 = comp.add_output("DP-2", (1920, 1080), 1.0, (1920, 0));

    // 1. Rect wholly inside DP-1 marks only DP-1.
    comp.state_mut().redraw_requested.clear();
    comp.state_mut()
        .request_redraw_for_rect(Rect::new(100, 100, 300, 200));
    assert!(comp.state().redraw_requested.contains(&dp1));
    assert!(
        !comp.state().redraw_requested.contains(&dp2),
        "DP-2 must not be marked dirty for a rect wholly inside DP-1"
    );

    // 2. Rect wholly inside DP-2 marks only DP-2.
    comp.state_mut().redraw_requested.clear();
    comp.state_mut()
        .request_redraw_for_rect(Rect::new(2000, 50, 400, 300));
    assert!(!comp.state().redraw_requested.contains(&dp1));
    assert!(comp.state().redraw_requested.contains(&dp2));

    // 3. Rect straddling the DP-1 / DP-2 seam marks both monitors.
    comp.state_mut().redraw_requested.clear();
    comp.state_mut()
        .request_redraw_for_rect(Rect::new(1800, 100, 300, 200));
    assert!(comp.state().redraw_requested.contains(&dp1));
    assert!(comp.state().redraw_requested.contains(&dp2));

    // 4. Non-empty offscreen rect marks zero monitors.
    comp.state_mut().redraw_requested.clear();
    comp.state_mut()
        .request_redraw_for_rect(Rect::new(5000, 5000, 100, 100));
    assert!(comp.state().redraw_requested.is_empty());

    // 5. Empty rect falls back to marking all connected monitors.
    comp.state_mut().redraw_requested.clear();
    comp.state_mut()
        .request_redraw_for_rect(Rect::new(0, 0, 0, 0));
    assert!(comp.state().redraw_requested.contains(&dp1));
    assert!(comp.state().redraw_requested.contains(&dp2));

    // 6. Simulated OR move from DP-1 -> DP-2 damages both vacated and target monitors,
    //    and subsequent unmap on DP-2 damages only DP-2.
    let prev_rect = Rect::new(50, 50, 200, 150);
    let moved_rect = Rect::new(2100, 50, 200, 150);
    comp.state_mut().redraw_requested.clear();
    comp.state_mut().request_redraw_for_rect(prev_rect);
    comp.state_mut().request_redraw_for_rect(moved_rect);
    assert!(comp.state().redraw_requested.contains(&dp1));
    assert!(comp.state().redraw_requested.contains(&dp2));

    comp.state_mut().redraw_requested.clear();
    comp.state_mut().request_redraw_for_rect(moved_rect);
    assert!(!comp.state().redraw_requested.contains(&dp1));
    assert!(comp.state().redraw_requested.contains(&dp2));
}

#[test]
fn untracked_surface_commit_does_not_mark_unaffected_monitors_dirty() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let dp2 = comp.add_output("DP-2", (1920, 1080), 1.0, (1920, 0));

    let mut client = TestClient::connect(&mut comp);
    let compositor = client.data.compositor.clone().unwrap();
    let shm = client.data.shm.clone().unwrap();

    // Create a bare untracked wl_surface (no role), attach a buffer, damage, and commit.
    let untracked = compositor.create_surface(&client.qh(), ());
    let (_pool, buf) = create_shm_buffer(&shm, &client.qh(), 120, 80);
    comp.state_mut().redraw_requested.clear();
    untracked.attach(Some(&buf), 0, 0);
    untracked.damage_buffer(0, 0, 120, 80);
    untracked.commit();
    client.roundtrip(&mut comp);

    assert!(
        !comp.state().redraw_requested.contains(&dp2),
        "untracked surface commit must not mark Monitor 2 dirty"
    );
    assert!(
        !comp.state().redraw_requested.contains(&dp1),
        "unmapped untracked surface commit must not spuriously mark Monitor 1 dirty"
    );

    // Confirm a mapped window on DP-1 still marks DP-1 dirty without touching DP-2.
    let (wl_surf, _xdg, _tl, _dec, _fs, _wpool, wbuf) =
        client.create_mapped_toplevel(&mut comp, "org.example.Scoped", "Scoped");
    comp.state_mut().redraw_requested.clear();
    wl_surf.attach(Some(&wbuf), 0, 0);
    wl_surf.damage_buffer(0, 0, 100, 100);
    wl_surf.commit();
    client.roundtrip(&mut comp);

    assert!(comp.state().redraw_requested.contains(&dp1));
    assert!(
        !comp.state().redraw_requested.contains(&dp2),
        "window commit on DP-1 must not mark DP-2 dirty"
    );
}

#[test]
fn wp_pointer_warp_v1_rejected_under_active_pointer_lock() {
    use leaf::input::pointer;
    use smithay::backend::input::InputTime;
    use smithay::utils::Point;

    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (surf, _xdg, _tl, _dec, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "org.example.LockWarp", "LockWarp");

    // Move pointer into the window so it has both keyboard and pointer focus.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((300.0, 200.0)),
        InputTime::from_millis(10),
    );
    client.roundtrip(&mut comp);

    let enter_serial = client
        .data
        .pointer_enter_serial
        .expect("client must receive wl_pointer.enter");
    let pc = client
        .data
        .pointer_constraints
        .as_ref()
        .expect("zwp_pointer_constraints_v1 must be bound")
        .clone();
    let ptr = client
        .data
        .pointer
        .as_ref()
        .expect("wl_pointer must be bound")
        .clone();
    let warp = client
        .data
        .pointer_warp
        .as_ref()
        .expect("wp_pointer_warp_v1 must be bound")
        .clone();

    // Activate a pointer lock on `surf`.
    let qh = client.qh();
    let locked = pc.lock_pointer(&surf, &ptr, None, ConstraintLifetime::Persistent, &qh, ());
    surf.commit();
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.pointer_locked_count, 1,
        "zwp_locked_pointer_v1 must activate"
    );

    // Attempt to warp while locked -> must be rejected with zero pointer motion.
    let loc_before = comp.state().pointer.location;
    client.data.pointer_motion_coords.clear();
    warp.warp_pointer(&surf, &ptr, 600.0, 400.0, enter_serial);
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().pointer.location,
        loc_before,
        "wp_pointer_warp_v1 must be rejected while zwp_locked_pointer_v1 is active"
    );
    assert!(
        client.data.pointer_motion_coords.is_empty(),
        "rejected warp under pointer lock must not emit wl_pointer.motion"
    );

    // Destroy lock -> warp must now succeed.
    locked.destroy();
    client.roundtrip(&mut comp);
    warp.warp_pointer(&surf, &ptr, 600.0, 400.0, enter_serial);
    client.roundtrip(&mut comp);
    assert!(
        (comp.state().pointer.location.x - 600.0).abs() < 20.0
            && (comp.state().pointer.location.y - 400.0).abs() < 20.0,
        "warp must succeed after pointer lock is destroyed, got {:?}",
        comp.state().pointer.location
    );
}

#[test]
fn wp_pointer_warp_v1_respects_confined_pointer_surface_and_region() {
    use leaf::input::pointer;
    use smithay::backend::input::InputTime;
    use smithay::utils::Point;

    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    // Same client owns two tiled windows side-by-side: left [0..640) and right [640..1280).
    let mut client = TestClient::connect(&mut comp);
    let (surf_left, _xdg1, _tl1, _dec1, _fs1, _pool1, _buf1) =
        client.create_mapped_toplevel(&mut comp, "org.example.ConfineWarp", "Left");
    let (surf_right, _xdg2, _tl2, _dec2, _fs2, _pool2, _buf2) =
        client.create_mapped_toplevel(&mut comp, "org.example.ConfineWarp", "Right");

    // Focus keyboard on left window and move pointer into the confinement sub-region [100..300, 100..250).
    comp.state_mut()
        .apply_core_action(CoreAction::Focus {
            direction: leaf_core::FocusDirection::West,
        })
        .expect("focusing left tiled window must succeed");
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((150.0, 150.0)),
        InputTime::from_millis(10),
    );
    client.roundtrip(&mut comp);

    let enter_serial = client
        .data
        .pointer_enter_serial
        .expect("client must receive wl_pointer.enter");
    let pc = client
        .data
        .pointer_constraints
        .as_ref()
        .expect("zwp_pointer_constraints_v1 must be bound")
        .clone();
    let ptr = client
        .data
        .pointer
        .as_ref()
        .expect("wl_pointer must be bound")
        .clone();
    let warp = client
        .data
        .pointer_warp
        .as_ref()
        .expect("wp_pointer_warp_v1 must be bound")
        .clone();
    let compositor = client.data.compositor.as_ref().unwrap().clone();
    let qh = client.qh();

    // Confine pointer to sub-region [100..300) x [100..250) on `surf_left`.
    let region = compositor.create_region(&qh, ());
    region.add(100, 100, 200, 150);
    let _confined = pc.confine_pointer(
        &surf_left,
        &ptr,
        Some(&region),
        ConstraintLifetime::Persistent,
        &qh,
        (),
    );
    surf_left.commit();
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.pointer_confined_count, 1,
        "zwp_confined_pointer_v1 must activate on surf_left"
    );

    // 1. Warp targeting the other surface of the SAME client (`surf_right`) must be rejected.
    let loc_before = comp.state().pointer.location;
    warp.warp_pointer(&surf_right, &ptr, 100.0, 100.0, enter_serial);
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().pointer.location,
        loc_before,
        "warp to a different surface of the same client must be rejected under Confined"
    );

    // 2. Warp targeting `surf_left` inside surface bounds but OUTSIDE the confinement region
    //    (e.g. 500, 400) must be clamped inside [100..300) x [100..250) and never escape.
    warp.warp_pointer(&surf_left, &ptr, 500.0, 400.0, enter_serial);
    client.roundtrip(&mut comp);
    let clamped = comp.state().pointer.location;
    assert!(
        clamped.x >= 100.0 && clamped.x < 300.0 && clamped.y >= 100.0 && clamped.y < 250.0,
        "confined warp outside confinement region must clamp inside [100..300)x[100..250), got {clamped:?}"
    );

    // 3. Warp targeting `surf_left` INSIDE the confinement region lands at the requested coordinate.
    warp.warp_pointer(&surf_left, &ptr, 220.0, 180.0, enter_serial);
    client.roundtrip(&mut comp);
    let inside = comp.state().pointer.location;
    assert!(
        (inside.x - 220.0).abs() < 0.01 && (inside.y - 180.0).abs() < 0.01,
        "confined warp inside confinement region must land at (220, 180), got {inside:?}"
    );
}

#[test]
fn wp_pointer_warp_v1_resolves_nested_popup_and_csd_geometry_offsets() {
    use leaf::input::pointer;
    use smithay::backend::input::InputTime;
    use smithay::utils::Point;
    use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor, Gravity};

    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.theme.border_width = 0;
    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (_top_surf, top_xdg, _top_tl, _dec, _fs, _pool, _buf) =
        client.create_mapped_toplevel(&mut comp, "org.example.NestedPopupWarp", "Parent");

    let compositor = client.data.compositor.as_ref().unwrap().clone();
    let wm_base = client.data.wm_base.as_ref().unwrap().clone();
    let shm = client.data.shm.as_ref().unwrap().clone();
    let qh = client.qh();

    // Parent window occupies (0, 0, 1280, 720).
    // Popup 1 positioned at (100, 80) relative to parent, size 240x160.
    let pop1_surf = compositor.create_surface(&qh, ());
    let pop1_xdg = wm_base.get_xdg_surface(&pop1_surf, &qh, true);
    let pos1 = wm_base.create_positioner(&qh, ());
    pos1.set_size(240, 160);
    pos1.set_anchor_rect(100, 80, 1, 1);
    pos1.set_anchor(Anchor::TopLeft);
    pos1.set_gravity(Gravity::BottomRight);
    let _pop1 = pop1_xdg.get_popup(Some(&top_xdg), &pos1, &qh, ());
    pop1_surf.commit();
    client.roundtrip(&mut comp);
    let (_p1_pool, p1_buf) = create_shm_buffer(&shm, &qh, 240, 160);
    pop1_surf.attach(Some(&p1_buf), 0, 0);
    pop1_surf.commit();
    client.roundtrip(&mut comp);

    // Popup 2 nested inside Popup 1 at (40, 30) relative to Popup 1, with non-zero CSD
    // window_geometry loc = (10, 12) and size = 180x120 (buffer 200x144).
    // Expected global origin of Popup 2's window geometry: (100 + 40, 80 + 30) = (140, 110).
    // Expected global origin of Popup 2's wl_surface: (140 - 10, 110 - 12) = (130, 98).
    let pop2_surf = compositor.create_surface(&qh, ());
    let pop2_xdg = wm_base.get_xdg_surface(&pop2_surf, &qh, true);
    let pos2 = wm_base.create_positioner(&qh, ());
    pos2.set_size(180, 120);
    pos2.set_anchor_rect(40, 30, 1, 1);
    pos2.set_anchor(Anchor::TopLeft);
    pos2.set_gravity(Gravity::BottomRight);
    let _pop2 = pop2_xdg.get_popup(Some(&pop1_xdg), &pos2, &qh, ());
    pop2_xdg.set_window_geometry(10, 12, 180, 120);
    pop2_surf.commit();
    client.roundtrip(&mut comp);
    let (_p2_pool, p2_buf) = create_shm_buffer(&shm, &qh, 200, 144);
    pop2_surf.attach(Some(&p2_buf), 0, 0);
    pop2_xdg.set_window_geometry(10, 12, 180, 120);
    pop2_surf.commit();
    client.roundtrip(&mut comp);

    // Move pointer into Popup 2 so client has pointer focus and a valid enter serial.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((160.0, 130.0)),
        InputTime::from_millis(20),
    );
    client.roundtrip(&mut comp);

    let enter_serial = client
        .data
        .pointer_enter_serial
        .expect("client must receive wl_pointer.enter on nested popup");
    let ptr = client.data.pointer.as_ref().unwrap().clone();
    let warp = client.data.pointer_warp.as_ref().unwrap().clone();

    // Warp to surface-local (60, 52) on Popup 2 (which is (50, 40) inside its CSD geometry):
    // global = surface_origin (130, 98) + (60, 52) = (190, 150).
    warp.warp_pointer(&pop2_surf, &ptr, 60.0, 52.0, enter_serial);
    client.roundtrip(&mut comp);
    let warped = comp.state().pointer.location;
    assert!(
        (warped.x - 190.0).abs() < 0.01 && (warped.y - 150.0).abs() < 0.01,
        "warp to nested popup with CSD loc=(10,12) must land at exact cumulative global (190, 150), got {warped:?}"
    );
}

#[test]
fn xwayland_enabled_reload_true_false_true_preserves_startup_flag() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    // Simulate XWayland having been enabled at session startup.
    comp.state_mut().xwayland_enabled = true;
    assert!(comp.state().config.xwayland.enabled);

    // Reload with xwayland.enabled = false -> must NOT latch state.xwayland_enabled to false.
    let mut disabled_cfg = comp.state().config.clone();
    disabled_cfg.xwayland.enabled = false;
    leaf::config_reload::apply_config(comp.state_mut(), disabled_cfg)
        .expect("reload disabling xwayland.enabled must succeed");
    assert!(!comp.state().config.xwayland.enabled);
    assert!(
        comp.state().xwayland_enabled,
        "reloading xwayland.enabled to false must preserve startup state.xwayland_enabled == true"
    );

    // Reload back to xwayland.enabled = true -> state.xwayland_enabled must still be true.
    let mut reenabled_cfg = comp.state().config.clone();
    reenabled_cfg.xwayland.enabled = true;
    leaf::config_reload::apply_config(comp.state_mut(), reenabled_cfg)
        .expect("reload re-enabling xwayland.enabled must succeed");
    assert!(comp.state().config.xwayland.enabled);
    assert!(
        comp.state().xwayland_enabled,
        "reloading xwayland.enabled back to true must keep state.xwayland_enabled == true"
    );
}

#[test]
fn empty_monitor_ffm_ignores_above_workspace_layer_and_popup() {
    let mut cfg = Config::default();
    cfg.general.focus_follows_mouse = true;
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (800, 600), 1.0, (0, 0));
    let hdmi = comp.add_output("HDMI-A-1", (800, 600), 1.0, (800, 0));

    // Map a window on DP-1 so DP-1 is focused.
    let mut app = TestClient::connect(&mut comp);
    let (_app_surf, _app_xdg, _app_tl, _app_dec, _app_fs, _app_pool, _app_buf) =
        app.create_mapped_toplevel(&mut comp, "app.ffm", "FFM");
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));

    // Map a Top layer surface on unfocused HDMI-A-1 (top bar: 800x40 at global x=800..1600, y=0..40).
    let mut bar = TestClient::connect(&mut comp);
    let layer_shell = bar
        .data
        .layer_shell
        .clone()
        .expect("zwlr_layer_shell_v1 must be advertised");
    let hdmi_wl_out = bar.data.outputs[1].clone();
    let bar_surf = bar
        .data
        .compositor
        .clone()
        .unwrap()
        .create_surface(&bar.qh(), ());
    let bar_layer = layer_shell.get_layer_surface(
        &bar_surf,
        Some(&hdmi_wl_out),
        ClientLayer::Top,
        "bar".to_string(),
        &bar.qh(),
        (),
    );
    bar_layer.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    bar_layer.set_size(800, 40);
    bar_surf.commit();
    bar.roundtrip(&mut comp);
    assert!(!bar.data.layer_configures.is_empty());
    let (_bar_pool, bar_buf) = bar.create_shm_buffer(800, 40);
    bar_surf.attach(Some(&bar_buf), 0, 0);
    bar_surf.damage_buffer(0, 0, 800, 40);
    bar_surf.commit();
    bar.roundtrip(&mut comp);

    // Move pointer inside DP-1 first, then onto the Top layer surface on HDMI-A-1.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((400.0, 300.0)),
        InputTime::from_millis(10),
    );
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));

    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((900.0, 20.0)),
        InputTime::from_millis(20),
    );
    assert_eq!(
        comp.state().core.focused_monitor,
        Some(dp1),
        "hovering a Top layer surface on an unfocused empty monitor must not trigger empty-monitor FFM"
    );

    // Open an xdg_popup from the Top bar on HDMI-A-1 (e.g. tray menu at global x=850..1050, y=40..160).
    let bar_wm_base = bar.data.wm_base.clone().unwrap();
    let pos = bar_wm_base.create_positioner(&bar.qh(), ());
    pos.set_size(200, 120);
    pos.set_anchor_rect(50, 40, 1, 1);
    pos.set_anchor(Anchor::TopLeft);
    pos.set_gravity(Gravity::BottomRight);
    let pop_surf = bar
        .data
        .compositor
        .clone()
        .unwrap()
        .create_surface(&bar.qh(), ());
    let pop_xdg = bar_wm_base.get_xdg_surface(&pop_surf, &bar.qh(), true);
    let popup = pop_xdg.get_popup(None, &pos, &bar.qh(), ());
    bar_layer.get_popup(&popup);
    pop_surf.commit();
    bar.roundtrip(&mut comp);
    let (_pop_pool, pop_buf) = bar.create_shm_buffer(200, 120);
    pop_surf.attach(Some(&pop_buf), 0, 0);
    pop_surf.damage_buffer(0, 0, 200, 120);
    pop_surf.commit();
    bar.roundtrip(&mut comp);

    // Return to DP-1, then hover the popup hanging below the bar on HDMI-A-1.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((400.0, 300.0)),
        InputTime::from_millis(30),
    );
    let pop_hit = pointer::hit_test(comp.state(), Point::from((900.0, 100.0)))
        .expect("pointer must hit bar popup");
    assert!(pop_hit.is_popup, "hit at (900, 100) must land on xdg_popup");
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((900.0, 100.0)),
        InputTime::from_millis(40),
    );
    assert_eq!(
        comp.state().core.focused_monitor,
        Some(dp1),
        "hovering an xdg_popup over an unfocused empty monitor must not trigger empty-monitor FFM"
    );

    // Moving onto genuinely empty desktop space on HDMI-A-1 DOES focus HDMI-A-1.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((400.0, 300.0)),
        InputTime::from_millis(50),
    );
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((1200.0, 400.0)),
        InputTime::from_millis(60),
    );
    assert_eq!(
        comp.state().core.focused_monitor,
        Some(hdmi),
        "hovering empty desktop space on an unfocused monitor must still trigger empty-monitor FFM"
    );
}

#[test]
fn dpms_off_lock_and_layer_surfaces_receive_fallback_frame_callbacks_with_no_windows() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    assert!(comp.state().mapped_windows.is_empty());

    // Map a Top layer surface on DP-1 with zero mapped windows.
    let mut bar = TestClient::connect(&mut comp);
    let layer_shell = bar
        .data
        .layer_shell
        .clone()
        .expect("zwlr_layer_shell_v1 must be advertised");
    let wl_out = bar.data.outputs[0].clone();
    let bar_surf = bar
        .data
        .compositor
        .clone()
        .unwrap()
        .create_surface(&bar.qh(), ());
    let bar_layer = layer_shell.get_layer_surface(
        &bar_surf,
        Some(&wl_out),
        ClientLayer::Top,
        "bar".to_string(),
        &bar.qh(),
        (),
    );
    bar_layer.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    bar_layer.set_size(1280, 32);
    bar_surf.commit();
    bar.roundtrip(&mut comp);
    assert!(!bar.data.layer_configures.is_empty());
    let (_bar_pool, bar_buf) = bar.create_shm_buffer(1280, 32);
    bar_surf.attach(Some(&bar_buf), 0, 0);
    bar_surf.damage_buffer(0, 0, 1280, 32);
    let _bar_cb = bar_surf.frame(&bar.qh(), ());
    bar_surf.commit();
    bar.roundtrip(&mut comp);

    // When DP-1 is active, no fallback timer is needed.
    assert!(
        !render::has_occluded_or_unviewed_windows(comp.state(), |m| m == dp1),
        "active output with only visible layer surface must not need fallback timer"
    );
    // When DP-1 is inactive (DPMS-off), fallback timer MUST be armed even with 0 mapped windows.
    assert!(
        render::has_occluded_or_unviewed_windows(comp.state(), |_| false),
        "DPMS-off output with a layer-shell surface must arm fallback frame timer even with 0 mapped windows"
    );

    let active_monitors = HashSet::new();
    let fallback_output = Output::new(
        "leaf-fallback".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "leaf".into(),
            model: "fallback".into(),
            serial_number: "0".into(),
        },
    );
    render::send_fallback_frame_callbacks(
        comp.state(),
        &active_monitors,
        &fallback_output,
        Duration::from_millis(1000),
    );
    bar.roundtrip(&mut comp);
    assert_eq!(
        bar.data.frame_done_count, 1,
        "layer-shell surface on DPMS-off output must receive fallback frame callback"
    );

    // Destroy the layer surface and lock the session with a lock surface on DP-1.
    bar_layer.destroy();
    bar_surf.destroy();
    bar.roundtrip(&mut comp);
    assert!(!render::has_occluded_or_unviewed_windows(
        comp.state(),
        |_| false
    ));

    let mut locker = TestClient::connect(&mut comp);
    let lock_mgr = locker
        .data
        .session_lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let lock = lock_mgr.lock(&locker.qh(), ());
    locker.roundtrip(&mut comp);
    assert!(locker.data.lock_locked);
    assert_eq!(
        comp.state().lock_surface_count(),
        0,
        "lock_surface_count must be 0 before get_lock_surface()"
    );
    let lock_out = locker.data.outputs[0].clone();
    let lock_surf = locker
        .data
        .compositor
        .clone()
        .unwrap()
        .create_surface(&locker.qh(), ());
    let _lock_surface = lock.get_lock_surface(&lock_surf, &lock_out, &locker.qh(), ());
    locker.roundtrip(&mut comp);
    assert_eq!(
        comp.state().lock_surface_count(),
        1,
        "lock_surface_count must increment when get_lock_surface() attaches a lock surface"
    );

    let (_lock_pool, lock_buf) = locker.create_shm_buffer(1280, 720);
    lock_surf.attach(Some(&lock_buf), 0, 0);
    let _lock_cb = lock_surf.frame(&locker.qh(), ());
    lock_surf.commit();
    locker.roundtrip(&mut comp);

    assert!(
        !render::has_occluded_or_unviewed_windows(comp.state(), |m| m == dp1),
        "active output with lock surface and 0 mapped windows does not need fallback timer"
    );
    assert!(
        render::has_occluded_or_unviewed_windows(comp.state(), |_| false),
        "DPMS-off output with lock surface must arm fallback frame timer even with 0 mapped windows"
    );

    render::send_fallback_frame_callbacks(
        comp.state(),
        &active_monitors,
        &fallback_output,
        Duration::from_millis(3000),
    );
    locker.roundtrip(&mut comp);
    assert_eq!(
        locker.data.frame_done_count, 1,
        "lock surface on DPMS-off output must receive fallback frame callback"
    );

    lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);
}

#[test]
fn hud_shell_lifecycle_workspace_persistence_fullscreen_occlusion_and_ipc() {
    use leaf_core::NodeSelector;
    use leaf_ipc::ResponseData;

    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let sock_path = unique_temp_path("hud-ipc", "sock");
    let _ = fs::remove_file(&sock_path);
    comp.start_ipc(sock_path.clone())
        .expect("failed to start IPC server");
    let mut ipc_stream = UnixStream::connect(&sock_path).expect("failed to connect IPC client");
    comp.dispatch();

    // Map tiled window A and tiled window B.
    let mut client_a = TestClient::connect(&mut comp);
    let (surf_a, _xa, _tla, _da, _fsa, _pa, _ba) =
        client_a.create_mapped_toplevel(&mut comp, "app.a", "AppA");
    client_a.roundtrip(&mut comp);
    let wid_a = comp.state().core.derived_focused_window().unwrap();

    let mut client_b = TestClient::connect(&mut comp);
    let (surf_b, _xb, _tlb, _db, _fsb, _pb, _bb) =
        client_b.create_mapped_toplevel(&mut comp, "app.b", "AppB");
    client_b.roundtrip(&mut comp);
    let wid_b = comp.state().core.derived_focused_window().unwrap();
    assert_ne!(wid_a, wid_b);

    // 1. Pin tiled window B to the HUD via IPC (`leafctl hud toggle-window`).
    //    Default `hud_show_on_add = true` auto-shows HUD and keeps B focused.
    let resp = ipc_roundtrip(
        &mut comp,
        &mut ipc_stream,
        &Request::Action(ShellAction::Core(CoreAction::HudToggleWindow {
            target: None,
        })),
    );
    assert!(resp.ok, "HudToggleWindow via IPC must succeed: {resp:?}");
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    assert!(comp.state().core.is_hud_window(wid_b));
    assert!(comp.state().core.hud_visible);
    assert_eq!(comp.state().core.hud_focused, Some(wid_b));
    assert_eq!(comp.state().core.derived_focused_window(), Some(wid_b));
    assert_eq!(client_b.data.keyboard_focus.as_ref(), Some(&surf_b));
    assert_eq!(
        comp.state().core.windows[wid_b].hud_output.as_deref(),
        Some("DP-1")
    );

    // Query HUD via IPC (`leafctl query hud`).
    let hud_query = ipc_roundtrip(&mut comp, &mut ipc_stream, &Request::Query(Query::Hud));
    assert!(hud_query.ok, "Query::Hud must succeed: {hud_query:?}");
    match hud_query.data {
        Some(ResponseData::Hud(snap)) => {
            assert!(snap.visible);
            assert_eq!(snap.focused_window, Some(wid_b));
            assert_eq!(snap.windows.len(), 1);
            assert_eq!(snap.windows[0].id, wid_b);
            assert!(snap.windows[0].in_hud);
            assert_eq!(snap.windows[0].hud_output.as_deref(), Some("DP-1"));
        }
        other => panic!("expected ResponseData::Hud, got {other:?}"),
    }

    // 2. Hide HUD via IPC (`leafctl hud toggle`): focus falls back to workspace window A.
    let resp = ipc_roundtrip(
        &mut comp,
        &mut ipc_stream,
        &Request::Action(ShellAction::Core(CoreAction::HudToggle)),
    );
    assert!(resp.ok);
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(!comp.state().core.hud_visible);
    assert_eq!(comp.state().core.hud_focused, None);
    assert_eq!(comp.state().core.derived_focused_window(), Some(wid_a));
    assert_eq!(client_a.data.keyboard_focus.as_ref(), Some(&surf_a));
    assert!(
        render::has_occluded_or_unviewed_windows(comp.state(), |m| m == dp1),
        "hidden HUD window must arm fallback frame timer"
    );

    // 3. Show HUD via IPC (`leafctl hud toggle`): MUST NOT steal focus from A!
    let resp = ipc_roundtrip(
        &mut comp,
        &mut ipc_stream,
        &Request::Action(ShellAction::Core(CoreAction::HudToggle)),
    );
    assert!(resp.ok);
    client_a.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);
    assert!(comp.state().core.hud_visible);
    assert_eq!(comp.state().core.hud_focused, None);
    assert_eq!(comp.state().core.derived_focused_window(), Some(wid_a));
    assert_eq!(client_a.data.keyboard_focus.as_ref(), Some(&surf_a));
    assert!(
        !render::has_occluded_or_unviewed_windows(comp.state(), |m| m == dp1),
        "visible HUD + tiled window on active output need no fallback frame timer"
    );

    // 4. Focus HUD window B via pointer click, then switch workspace -> HUD persists on DP-1
    //    while `hud_focused` drops cleanly.
    let (b_cx, b_cy) = {
        let (_, rect) = comp.state().window_content_rect(wid_b).unwrap();
        (
            f64::from(rect.x + rect.width / 2),
            f64::from(rect.y + rect.height / 2),
        )
    };
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((b_cx, b_cy)),
        InputTime::from_millis(10),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(11),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(12),
    );
    client_b.roundtrip(&mut comp);
    assert_eq!(comp.state().core.hud_focused, Some(wid_b));
    assert_eq!(client_b.data.keyboard_focus.as_ref(), Some(&surf_b));

    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    assert!(
        comp.state().core.hud_visible,
        "HUD must remain visible across workspace switches"
    );
    assert_eq!(
        comp.state().core.hud_focused,
        None,
        "switching workspaces must drop hud_focused"
    );
    assert_eq!(
        comp.state().core.monitor_for_window(wid_b),
        Some(dp1),
        "HUD window must still be present on DP-1 on workspace 2"
    );

    // 5. Switch back to workspace "1" and fullscreen A -> HUD window B is occluded:
    //    `request_window_redraw(wid_b)` MUST NOT mark DP-1 dirty (preserving direct scanout),
    //    and `has_occluded_or_unviewed_windows` MUST return true so B gets throttled callbacks.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    comp.state_mut().redraw_requested.clear();
    comp.state_mut().request_window_redraw(wid_b);
    assert!(
        !comp.state().redraw_requested.contains(&dp1),
        "fullscreen-occluded HUD window must suppress redraws to preserve direct scanout"
    );
    assert!(
        render::has_occluded_or_unviewed_windows(comp.state(), |m| m == dp1),
        "fullscreen-occluded HUD window must arm throttled fallback frame callbacks"
    );

    // Exit fullscreen and unpin HUD window B -> drops into workspace "1" floating at exact rect,
    // and pinning a floating window back into HUD works symmetrically.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    let hud_rect = comp.state().core.windows[wid_b].floating_rect;
    comp.state_mut()
        .apply_core_action(CoreAction::HudToggleWindow {
            target: Some(NodeSelector::Window(wid_b)),
        })
        .unwrap();
    assert!(!comp.state().core.is_hud_window(wid_b));
    assert!(comp.state().core.windows[wid_b].floating);
    assert_eq!(comp.state().core.windows[wid_b].floating_rect, hud_rect);
    assert!(!comp.state().core.hud_visible);

    // Re-pin floating window B into HUD: preserves exact floating_rect.
    comp.state_mut()
        .apply_core_action(CoreAction::HudToggleWindow {
            target: Some(NodeSelector::Window(wid_b)),
        })
        .unwrap();
    assert!(comp.state().core.is_hud_window(wid_b));
    assert_eq!(comp.state().core.windows[wid_b].floating_rect, hud_rect);

    let _ = fs::remove_file(&sock_path);
}

#[test]
fn hud_multimonitor_hotplug_cross_monitor_drag_grab_cancel_and_protocols() {
    use leaf_core::{Direction, MonitorTarget, Rect, RuleAction, RuleMatcher, WindowRule};
    use smithay::wayland::xdg_activation::XdgActivationTokenData;

    let mut cfg = Config::default();
    cfg.window_rules.push(WindowRule {
        matcher: RuleMatcher {
            app_id: Some("^app\\.hudrule$".to_string()),
            ..Default::default()
        },
        action: RuleAction {
            hud: Some(true),
            ..Default::default()
        },
        one_shot: false,
    });
    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let dp2 = comp.add_output("DP-2", (1920, 1080), 1.0, (1920, 0));

    let mut bar = TestClient::connect(&mut comp);
    bar.roundtrip(&mut comp);

    // Map tiled window A on DP-1 and pin a second window B into HUD anchored on DP-2.
    let mut client_a = TestClient::connect(&mut comp);
    let (_surf_a, _xa, _tla, _da, _fsa, _pa, _ba) =
        client_a.create_mapped_toplevel(&mut comp, "app.a", "AppA");
    client_a.roundtrip(&mut comp);

    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Direction(Direction::East),
        })
        .unwrap();
    assert_eq!(comp.state().core.focused_monitor, Some(dp2));

    let mut client_b = TestClient::connect(&mut comp);
    let (surf_b, _xb, _tlb, _db, _fsb, _pb, _bb) =
        client_b.create_mapped_toplevel(&mut comp, "app.b", "AppB");
    client_b.roundtrip(&mut comp);
    let wid_b = comp.state().core.derived_focused_window().unwrap();

    comp.state_mut()
        .apply_core_action(CoreAction::HudToggleWindow { target: None })
        .unwrap();
    client_b.roundtrip(&mut comp);
    bar.roundtrip(&mut comp);

    assert!(comp.state().core.is_hud_window(wid_b));
    assert_eq!(
        comp.state().core.windows[wid_b].hud_output.as_deref(),
        Some("DP-2")
    );
    assert_eq!(comp.state().core.monitor_for_window(wid_b), Some(dp2));

    // 1. Disconnect DP-2 -> HUD window falls back deterministically to DP-1 while preserving
    //    `hud_output = Some("DP-2")`. Reconnecting DP-2 restores it automatically.
    comp.remove_output(dp2);
    assert_eq!(
        comp.state().core.windows[wid_b].hud_output.as_deref(),
        Some("DP-2")
    );
    assert_eq!(comp.state().core.monitor_for_window(wid_b), Some(dp1));

    let dp2_reconnected = comp.add_output("DP-2", (1920, 1080), 1.0, (1920, 0));
    assert_eq!(
        comp.state().core.monitor_for_window(wid_b),
        Some(dp2_reconnected),
        "reconnecting DP-2 must automatically restore HUD window to DP-2"
    );

    // 2. Cross-monitor `Mod4 + left-drag` of HUD window B from DP-2 -> DP-1:
    //    updates `hud_output = Some("DP-1")`, converts `floating_rect` cleanly, and resets
    //    delta anchor so subsequent drag motion has zero drift / double-apply.
    const KEY_LEFTMETA: u32 = 125 + 8;
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: wid_b,
            rect: Rect::new(100, 200, 400, 300),
        })
        .unwrap();
    // Global center of B on DP-2 (origin x=1920): x = 1920 + 100 + 200 = 2220, y = 200 + 150 = 350.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((2220.0, 350.0)),
        InputTime::from_millis(10),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        InputTime::from_millis(11),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(12),
    );
    assert!(
        comp.state().pointer.grab.is_some(),
        "Mod4 + left-click on HUD window must start MoveFloating grab"
    );

    // Drag across to DP-1: dx = -500, dy = +40 => pointer at (1720, 390) on DP-1.
    // Global top-left moves from (2020, 200) -> (1520, 240), which is DP-1 workarea-relative (1520, 240).
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((1720.0, 390.0)),
        InputTime::from_millis(13),
    );
    assert_eq!(
        comp.state().core.windows[wid_b].hud_output.as_deref(),
        Some("DP-1"),
        "dragging HUD window onto DP-1 must re-anchor hud_output to DP-1"
    );
    assert_eq!(
        comp.state().core.windows[wid_b].floating_rect,
        Rect::new(1520, 240, 400, 300),
        "cross-monitor HUD drag must convert floating_rect seamlessly"
    );

    // Continue dragging on DP-1 by (-20, +10) => pointer at (1700, 400).
    // Must apply ONLY (-20, +10), proving delta anchor reset prevented double-apply/drift.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((1700.0, 400.0)),
        InputTime::from_millis(14),
    );
    assert_eq!(
        comp.state().core.windows[wid_b].floating_rect,
        Rect::new(1500, 250, 400, 300),
        "subsequent motion after cross-monitor re-anchor must not double-apply or drift"
    );

    // 3. Hiding HUD mid-drag via `CoreAction::HudToggle` MUST cancel the active grab cleanly.
    comp.state_mut()
        .apply_core_action(CoreAction::HudToggle)
        .unwrap();
    assert!(
        comp.state().pointer.grab.is_none(),
        "hiding HUD mid-drag must cancel active pointer grab"
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(15),
    );
    keybinds::handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        InputTime::from_millis(16),
    );

    // 4. `zwlr_foreign_toplevel_handle_v1`: hidden HUD reports Minimized + empty outputs,
    //    and `Activate` reveals the HUD and focuses B.
    bar.roundtrip(&mut comp);
    let b_foreign_hidden = bar
        .data
        .wlr_foreign_toplevels
        .values()
        .find(|r| r.app_id == "app.b")
        .expect("bar must track app.b");
    assert!(
        b_foreign_hidden
            .states
            .contains(&WlrForeignState::Minimized)
    );
    assert!(b_foreign_hidden.outputs.is_empty());

    let b_handle = b_foreign_hidden.handle.clone();
    let bar_seat = bar.data.seat.clone().unwrap();
    b_handle.activate(&bar_seat);
    bar.roundtrip(&mut comp);
    client_b.roundtrip(&mut comp);

    assert!(comp.state().core.hud_visible);
    assert_eq!(comp.state().core.hud_focused, Some(wid_b));
    assert_eq!(client_b.data.keyboard_focus.as_ref(), Some(&surf_b));
    let b_foreign_shown = bar
        .data
        .wlr_foreign_toplevels
        .values()
        .find(|r| r.app_id == "app.b")
        .unwrap();
    assert!(!b_foreign_shown.states.contains(&WlrForeignState::Minimized));
    assert!(!b_foreign_shown.outputs.is_empty());

    // 5. `xdg_activation_v1`: hide HUD, then send a verified activation token for B -> reveals & focuses B.
    comp.state_mut()
        .apply_core_action(CoreAction::HudToggle)
        .unwrap();
    assert!(!comp.state().core.hud_visible);

    let act_mgr = client_a
        .data
        .xdg_activation
        .clone()
        .expect("xdg_activation_v1 must be advertised");
    let token_obj = act_mgr.get_activation_token(&client_a.qh(), ());
    let seat_a = client_a.data.seat.clone().unwrap();
    // Click A to obtain a fresh verified input serial.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((100.0, 100.0)),
        InputTime::from_millis(20),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(21),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(22),
    );
    client_a.roundtrip(&mut comp);
    let serial = client_a
        .data
        .last_pointer_button_serial
        .expect("client_a must receive click serial");
    token_obj.set_serial(serial, &seat_a);
    token_obj.commit();
    client_a.roundtrip(&mut comp);
    let token_str = client_a
        .data
        .activation_tokens
        .pop()
        .expect("compositor must deliver activation token");

    let act_mgr_b = client_b.data.xdg_activation.clone().unwrap();
    act_mgr_b.activate(token_str, &surf_b);
    client_b.roundtrip(&mut comp);
    assert!(
        comp.state().core.hud_visible && comp.state().core.hud_focused == Some(wid_b),
        "verified xdg_activation_v1 request on HUD window must reveal HUD and focus it"
    );

    // 6. Startup token must NOT yank a `hud #true` window out of the HUD.
    let ws1_id = comp.state().core.workspace_by_name("1").unwrap();
    let (tok, _) = comp
        .state_mut()
        .xdg_activation_state
        .create_external_token(XdgActivationTokenData::default());
    let tok = tok.clone();
    let startup_token = tok.as_str().to_string();
    comp.state_mut()
        .startup_activation_tokens
        .insert(tok, ws1_id);
    let mut client_c = TestClient::connect(&mut comp);
    let (surf_c, _xc, _tlc, _dc, _fsc, _pc, _bc) =
        client_c.create_mapped_toplevel(&mut comp, "app.hudrule", "HudRule");
    client_c.roundtrip(&mut comp);
    let wid_c = comp
        .state()
        .core
        .hud
        .iter()
        .copied()
        .find(|&id| id != wid_b)
        .expect("app.hudrule must be placed in HUD");
    let act_mgr_c = client_c.data.xdg_activation.clone().unwrap();
    act_mgr_c.activate(startup_token, &surf_c);
    client_c.roundtrip(&mut comp);
    assert!(
        comp.state().core.is_hud_window(wid_c)
            && comp.state().core.windows[wid_c].workspace.is_none(),
        "startup activation token must not yank a HUD window onto a workspace"
    );
}

#[test]
fn session_unlock_resets_idle_notifier_and_wakes_dpms_off_outputs() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    comp.add_output("DP-2", (1920, 1080), 1.0, (1920, 0));

    let mut client = TestClient::connect(&mut comp);
    let qh = client.queue.handle();

    // Connect a `zwlr_output_power_management_v1` observer on DP-1.
    let stream = comp.connect_client().unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut pqueue = conn.new_event_queue::<OutputMgmtClientData>();
    let pqh = pqueue.handle();
    let mut pdata = OutputMgmtClientData::default();
    let _registry = conn.display().get_registry(&pqh, ());
    pump_output_mgmt(&mut comp, &conn, &mut pqueue, &mut pdata);
    let power_mgr = pdata.wlr_power_manager.clone().unwrap();
    let wl_out = pdata.wl_outputs.first().unwrap().clone();
    let _power = power_mgr.get_output_power(&wl_out, &pqh, ());
    pump_output_mgmt(&mut comp, &conn, &mut pqueue, &mut pdata);

    // Register a short-timeout `ext_idle_notifier_v1` watcher.
    let notifier = client.data.idle_notifier.clone().unwrap();
    let seat = client.data.seat.clone().unwrap();
    let _notif = notifier.get_idle_notification(40, &seat, &qh, ());
    client.roundtrip(&mut comp);

    // Lock the session, turn both outputs DPMS-off, and wait for `idled`.
    let lock_mgr = client.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&qh, ());
    client.roundtrip(&mut comp);
    assert!(client.data.lock_locked);

    assert!(comp.state_mut().set_output_power("DP-1", false));
    assert!(comp.state_mut().set_output_power("DP-2", false));
    comp.state_mut().output_power_dirty = false;
    pump_output_mgmt(&mut comp, &conn, &mut pqueue, &mut pdata);
    assert!(!comp.state().is_output_powered_on("DP-1"));
    assert!(!comp.state().is_output_powered_on("DP-2"));

    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(10), || {
            client.roundtrip(&mut comp);
            client.data.idle_events.contains(&"idled")
        }),
        "timed out waiting for idle notification to fire idled while locked"
    );

    // Unlocking must reset the idle notifier (`resumed`) and wake all DPMS-off outputs.
    lock.unlock_and_destroy();
    client.roundtrip(&mut comp);
    pump_output_mgmt(&mut comp, &conn, &mut pqueue, &mut pdata);

    assert!(comp.state().is_output_powered_on("DP-1"));
    assert!(comp.state().is_output_powered_on("DP-2"));
    assert!(
        comp.state().output_power_dirty,
        "unlock must flag output_power_dirty so DRM backend powers displays back on"
    );
    assert_eq!(
        pdata.power_modes.last().copied(),
        Some(ClientPowerMode::On),
        "zwlr_output_power_v1 clients must observe Mode::On after session unlock"
    );
    assert_eq!(
        client.data.idle_events.last().copied(),
        Some("resumed"),
        "session unlock must notify idle activity so ext_idle_notifier_v1 emits resumed"
    );
}

#[test]
fn newly_mapped_on_demand_layer_receives_initial_focus_without_restealing_and_yields_to_exclusive()
{
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut app_client = TestClient::connect(&mut comp);
    let mut panel_client = TestClient::connect(&mut comp);
    let mut excl_client = TestClient::connect(&mut comp);

    let (app_surface, _ax, _atl, _ad, _afs, _ap, _ab) =
        app_client.create_mapped_toplevel(&mut comp, "foot", "term");
    assert_eq!(app_client.data.keyboard_focus.as_ref(), Some(&app_surface));

    // 1. Create an `OnDemand` layer surface; Stage 1 empty commit does not steal focus yet.
    let qh_panel = panel_client.queue.handle();
    let panel_wl = panel_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_panel, ());
    let panel_layer = panel_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &panel_wl,
            None,
            ClientLayer::Top,
            "launcher".to_string(),
            &qh_panel,
            (),
        );
    panel_layer.set_anchor(LayerAnchor::Top | LayerAnchor::Left);
    panel_layer.set_size(300, 80);
    panel_layer.set_keyboard_interactivity(ClientKeyboardInteractivity::OnDemand);
    panel_wl.commit();
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);
    assert_eq!(app_client.data.keyboard_focus.as_ref(), Some(&app_surface));
    assert_eq!(panel_client.data.keyboard_focus, None);

    // 2. First non-null buffer commit grants initial keyboard focus to `OnDemand` layer surface.
    let (_pool1, buf1) = panel_client.create_shm_buffer(300, 80);
    panel_wl.attach(Some(&buf1), 0, 0);
    panel_wl.damage_buffer(0, 0, 300, 80);
    panel_wl.commit();
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);
    assert_eq!(panel_client.data.keyboard_focus.as_ref(), Some(&panel_wl));
    assert_eq!(app_client.data.keyboard_focus, None);

    // 3. Click back onto the tiled window so focus leaves `panel_wl`.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((800.0, 600.0)),
        InputTime::from_millis(10),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(11),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(12),
    );
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);
    assert_eq!(app_client.data.keyboard_focus.as_ref(), Some(&app_surface));
    assert_eq!(panel_client.data.keyboard_focus, None);

    // 4. Subsequent frame commits on the already-mapped `OnDemand` surface MUST NOT re-steal focus.
    let (_pool2, buf2) = panel_client.create_shm_buffer(300, 80);
    panel_wl.attach(Some(&buf2), 0, 0);
    panel_wl.damage_buffer(0, 0, 300, 80);
    panel_wl.commit();
    panel_client.roundtrip(&mut comp);
    app_client.roundtrip(&mut comp);
    assert_eq!(
        app_client.data.keyboard_focus.as_ref(),
        Some(&app_surface),
        "subsequent OnDemand frame commits must not re-steal focus after user clicked away"
    );
    assert_eq!(panel_client.data.keyboard_focus, None);

    // 5. While an `Exclusive` layer surface is active, a newly mapped `OnDemand` surface must yield.
    let qh_excl = excl_client.queue.handle();
    let excl_wl = excl_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_excl, ());
    let excl_layer = excl_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &excl_wl,
            None,
            ClientLayer::Overlay,
            "excl-prompt".to_string(),
            &qh_excl,
            (),
        );
    excl_layer.set_anchor(LayerAnchor::Top);
    excl_layer.set_size(400, 100);
    excl_layer.set_keyboard_interactivity(ClientKeyboardInteractivity::Exclusive);
    excl_wl.commit();
    excl_client.roundtrip(&mut comp);
    let (_epool, ebuf) = excl_client.create_shm_buffer(400, 100);
    excl_wl.attach(Some(&ebuf), 0, 0);
    excl_wl.damage_buffer(0, 0, 400, 100);
    excl_wl.commit();
    excl_client.roundtrip(&mut comp);
    assert_eq!(excl_client.data.keyboard_focus.as_ref(), Some(&excl_wl));

    // Now map a second `OnDemand` surface — `Exclusive` must retain keyboard focus.
    let panel2_wl = panel_client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh_panel, ());
    let panel2_layer = panel_client
        .data
        .layer_shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &panel2_wl,
            None,
            ClientLayer::Top,
            "on-demand-2".to_string(),
            &qh_panel,
            (),
        );
    panel2_layer.set_anchor(LayerAnchor::Bottom);
    panel2_layer.set_size(200, 50);
    panel2_layer.set_keyboard_interactivity(ClientKeyboardInteractivity::OnDemand);
    panel2_wl.commit();
    panel_client.roundtrip(&mut comp);
    let (_p2pool, p2buf) = panel_client.create_shm_buffer(200, 50);
    panel2_wl.attach(Some(&p2buf), 0, 0);
    panel2_wl.damage_buffer(0, 0, 200, 50);
    panel2_wl.commit();
    panel_client.roundtrip(&mut comp);
    excl_client.roundtrip(&mut comp);

    assert_eq!(
        excl_client.data.keyboard_focus.as_ref(),
        Some(&excl_wl),
        "Exclusive layer surface must retain focus over newly mapped OnDemand layer surface"
    );
    assert_eq!(panel_client.data.keyboard_focus, None);
}

#[test]
fn floating_toplevel_surface_offset_moves_floating_rect_even_with_active_popup() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (tiled_wl, _tiled_xdg, _tiled_tl, _td, _tfs, _tp, _tb) =
        client.create_mapped_toplevel(&mut comp, "tiled.app", "Tiled");
    let tiled_wid = comp
        .state()
        .core
        .derived_focused_window()
        .expect("tiled window mapped");

    let (float_wl, float_xdg, _float_tl, _fd, _ffs, _fp, _fb) =
        client.create_mapped_toplevel(&mut comp, "float.app", "Float");
    let float_wid = comp
        .state()
        .core
        .derived_focused_window()
        .expect("second window mapped");
    assert_ne!(float_wid, tiled_wid);

    // Toggle the second window floating.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating { target: None })
        .unwrap();
    client.roundtrip(&mut comp);
    assert!(comp.state().core.windows[float_wid].floating);

    // Open an active `xdg_popup` on `float_xdg` so `has_active_popups()` is `true`.
    let qh = client.queue.handle();
    let wm_base = client.data.wm_base.clone().unwrap();
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(120, 80);
    positioner.set_anchor_rect(10, 10, 20, 20);
    let popup_wl = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let popup_xdg = wm_base.get_xdg_surface(&popup_wl, &qh, false);
    let _popup = popup_xdg.get_popup(Some(&float_xdg), &positioner, &qh, ());
    popup_wl.commit();
    client.roundtrip(&mut comp);
    let (_ppool, pbuf) = client.create_shm_buffer(120, 80);
    popup_wl.attach(Some(&pbuf), 0, 0);
    popup_wl.commit();
    client.roundtrip(&mut comp);
    assert!(
        comp.state().has_active_popups(),
        "popup must be active to verify buffer_delta runs even when has_active_popups() is true"
    );

    let before_rect = comp.state().core.windows[float_wid].floating_rect;
    let tiled_before_rect = comp.state().core.windows[tiled_wid].floating_rect;

    // Commit a `wl_surface.offset` (25, -15) on the floating toplevel.
    let (_fpool2, fbuf2) = client.create_shm_buffer(before_rect.width, before_rect.height);
    float_wl.attach(Some(&fbuf2), 0, 0);
    float_wl.offset(25, -15);
    float_wl.commit();
    client.roundtrip(&mut comp);

    let after_rect = comp.state().core.windows[float_wid].floating_rect;
    assert_eq!(after_rect.x, before_rect.x + 25);
    assert_eq!(after_rect.y, before_rect.y - 15);

    // Commit an offset on the tiled window -> must NOT move or float it.
    let (_tpool2, tbuf2) = client.create_shm_buffer(400, 400);
    tiled_wl.attach(Some(&tbuf2), 0, 0);
    tiled_wl.offset(40, 30);
    tiled_wl.commit();
    client.roundtrip(&mut comp);
    assert!(!comp.state().core.windows[tiled_wid].floating);
    assert_eq!(
        comp.state().core.windows[tiled_wid].floating_rect,
        tiled_before_rect
    );
}

#[test]
fn xdg_toplevel_tag_v1_rule_matching_live_updates_clearing_and_lifecycle_noops() {
    use leaf_core::{RuleAction, RuleMatcher, WindowRule};
    use leaf_ipc::ResponseData;

    let mut cfg = Config::default();
    cfg.window_rules.push(WindowRule {
        matcher: RuleMatcher {
            app_id: Some("^org\\.example\\.Tagged$".to_string()),
            tag: Some("^settings$".to_string()),
            ..Default::default()
        },
        action: RuleAction {
            floating: Some(true),
            ..Default::default()
        },
        one_shot: false,
    });
    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let sock_path = unique_temp_path("toplevel-tag-ipc", "sock");
    let _ = fs::remove_file(&sock_path);
    comp.start_ipc(sock_path.clone())
        .expect("failed to start IPC server");
    let mut ipc_stream = UnixStream::connect(&sock_path).expect("failed to connect IPC client");
    comp.dispatch();

    let mut client = TestClient::connect(&mut comp);
    assert!(
        client.data.globals.contains("xdg_toplevel_tag_manager_v1"),
        "xdg_toplevel_tag_manager_v1 global must be advertised"
    );
    let tag_mgr = client
        .data
        .xdg_toplevel_tag_manager
        .clone()
        .expect("xdg_toplevel_tag_manager_v1 must be bindable");
    let wl_comp = client.data.compositor.clone().unwrap();
    let wm_base = client.data.wm_base.clone().unwrap();
    let qh = client.qh();

    let query_windows =
        |comp: &mut HeadlessCompositor, stream: &mut UnixStream| -> Vec<leaf_ipc::WindowSnapshot> {
            let resp = ipc_roundtrip(
                comp,
                stream,
                &Request::Query(Query::Windows {
                    workspace: None,
                    floating_only: false,
                    ring_only: false,
                    hud_only: false,
                }),
            );
            assert!(resp.ok, "Query::Windows must succeed: {resp:?}");
            match resp.data {
                Some(ResponseData::Windows(wins)) => wins,
                other => panic!("expected ResponseData::Windows, got {other:?}"),
            }
        };

    // 1. Pre-Stage-1 `set_toplevel_tag` before initial empty commit safely no-ops in
    //    `XdgToplevelTagHandler::set_tag`, persists in `XdgToplevelTagSurfaceData`, matches
    //    the `window-rule` on Stage-1 initial commit (`floating: true`), and appears in IPC.
    let surf_ruled = wl_comp.create_surface(&qh, ());
    let xdg_ruled = wm_base.get_xdg_surface(&surf_ruled, &qh, false);
    let tl_ruled = xdg_ruled.get_toplevel(&qh, ());
    tl_ruled.set_app_id("org.example.Tagged".to_string());
    tl_ruled.set_title("Settings".to_string());
    tag_mgr.set_toplevel_tag(&tl_ruled, "settings".to_string());
    tag_mgr.set_toplevel_description(&tl_ruled, "Application settings".to_string());
    // Roundtrip BEFORE initial empty commit to prove pre-Stage-1 set_tag safely no-ops.
    client.roundtrip(&mut comp);
    assert!(
        comp.state().core.windows.is_empty(),
        "pre-Stage-1 toplevel must not yet exist in core state"
    );

    // Stage-1 initial empty commit -> evaluates window-rule against pre-commit tag.
    surf_ruled.commit();
    client.roundtrip(&mut comp);
    let (_pool_r, buf_r) = client.create_shm_buffer(400, 300);
    surf_ruled.attach(Some(&buf_r), 0, 0);
    surf_ruled.commit();
    client.roundtrip(&mut comp);

    let wid_ruled = comp.state().core.derived_focused_window().unwrap();
    assert!(
        comp.state().core.windows[wid_ruled].floating,
        "pre-commit tag 'settings' must match floating window-rule on Stage-1"
    );
    assert_eq!(
        comp.state().core.windows[wid_ruled].meta.tag.as_deref(),
        Some("settings")
    );
    let wins = query_windows(&mut comp, &mut ipc_stream);
    let ruled_snap = wins
        .iter()
        .find(|w| w.id == wid_ruled)
        .expect("ruled window in IPC");
    assert_eq!(ruled_snap.meta.tag.as_deref(), Some("settings"));
    assert!(ruled_snap.floating);

    // 2. Post-map `set_toplevel_tag` updates `WindowMeta.tag` live in IPC without
    //    retroactively re-running placement rules (tiled window stays tiled even when
    //    its tag changes to "settings").
    let (surf_tiled, _xt, tl_tiled, _dt, _fst, _pt, _bt) =
        client.create_mapped_toplevel(&mut comp, "org.example.Tagged", "Main");
    client.roundtrip(&mut comp);
    let wid_tiled = comp.state().core.derived_focused_window().unwrap();
    assert_ne!(wid_tiled, wid_ruled);
    assert!(!comp.state().core.windows[wid_tiled].floating);
    assert_eq!(comp.state().core.windows[wid_tiled].meta.tag, None);

    tag_mgr.set_toplevel_tag(&tl_tiled, "settings".to_string());
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().core.windows[wid_tiled].meta.tag.as_deref(),
        Some("settings"),
        "post-map set_toplevel_tag must update WindowMeta.tag live"
    );
    assert!(
        !comp.state().core.windows[wid_tiled].floating,
        "post-map set_toplevel_tag must NOT retroactively re-run placement rules"
    );
    let wins = query_windows(&mut comp, &mut ipc_stream);
    let tiled_snap = wins
        .iter()
        .find(|w| w.id == wid_tiled)
        .expect("tiled window in IPC");
    assert_eq!(tiled_snap.meta.tag.as_deref(), Some("settings"));
    assert!(!tiled_snap.floating);

    // 3. Empty string `""` clears `WindowMeta.tag` back to `None`.
    tag_mgr.set_toplevel_tag(&tl_tiled, String::new());
    client.roundtrip(&mut comp);
    assert_eq!(
        comp.state().core.windows[wid_tiled].meta.tag,
        None,
        "empty tag string must normalize to None"
    );
    let wins = query_windows(&mut comp, &mut ipc_stream);
    let tiled_snap = wins
        .iter()
        .find(|w| w.id == wid_tiled)
        .expect("tiled window in IPC after clear");
    assert_eq!(tiled_snap.meta.tag, None);

    // 4. Post-null-buffer-unmap `set_toplevel_tag` safely no-ops without panicking.
    surf_tiled.attach(None, 0, 0);
    surf_tiled.commit();
    client.roundtrip(&mut comp);
    assert!(
        !comp.state().core.windows.contains_key(wid_tiled),
        "null-buffer commit must unmap tiled window from core state"
    );
    tag_mgr.set_toplevel_tag(&tl_tiled, "after-unmap".to_string());
    client.roundtrip(&mut comp);

    let _ = fs::remove_file(&sock_path);
}
