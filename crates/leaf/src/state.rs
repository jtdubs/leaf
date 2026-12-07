//! Top-level Smithay compositor state (`LeafState`), protocol registries,
//! output management, effect execution, and shell-level focus arbitration.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Child;
use std::sync::Mutex;
use std::time::Duration;
use std::{fs, io};

use calloop::LoopHandle;
use calloop::ping::{self, Ping};
use calloop::timer::{TimeoutAction, Timer};
use leaf_config::{Config, Modifier};
use leaf_core::{
    CoreAction, CoreError, CoreEvent, CoreIpcEvent, Effect, LayoutTemplate, LeafContent, MonitorId,
    Rect, State, WindowId, compute_layout,
};
use leaf_ipc::IpcEvent;
use smithay::backend::allocator::Format;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::input::InputTime;
use smithay::desktop::{self, LayerMap, PopupManager, WindowSurfaceType};
use smithay::input::pointer::{CursorImageStatus, MotionEvent};
use smithay::input::{Seat, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Scale};
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{
    ClientData, ClientId, DisconnectReason, GlobalId, ObjectId,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::{IsAlive, Rectangle, SERIAL_COUNTER, Serial, Transform};
use smithay::wayland::compositor::{self, CompositorClientState, CompositorState};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufGlobal, DmabufState, ImportNotifier};
use smithay::wayland::drm_syncobj::{self, DrmSyncobjState};
use smithay::wayland::fractional_scale::{self, FractionalScaleManagerState};
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::idle_notify::IdleNotifierState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::DataControlState;
use smithay::wayland::session_lock::{LockSurface, SessionLockManagerState};
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer as WlrLayer, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::{Configure, ToplevelSurface, XdgShellState};
use smithay::wayland::shm::ShmState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::xdg_activation::XdgActivationState;
use smithay::wayland::xwayland_shell::XWaylandShellState;
use smithay::xwayland::{X11Surface, X11Wm};
use tracing::{debug, info, warn};

use crate::backend::output_config::{self, RuntimeOutputOverride};
use crate::handlers::ext_workspace::{self, ExtWorkspaceManagerState};
use crate::handlers::output_management::{
    self, OutputManagementState, OutputPowerManagerState, PendingOutputConfig,
};
use crate::handlers::pointer_constraints;
use crate::handlers::screencopy::{self, PendingScreencopy, ScreencopyManagerState};
use crate::handlers::xwayland::{self, XWaylandStatus};
use crate::input;
use crate::input::keybinds::{self, KeybindEngine};
use crate::input::pointer::{self, ActivePointerGrab, PointerGrab, PointerState};
use crate::ipc::{self, IpcServer};
use crate::render::{SolidElementCache, geometry};

/// Per-client Wayland state attached to every connected `wayland_server::Client`.
#[derive(Debug, Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    disconnect_ping: Mutex<Option<Ping>>,
}

impl ClientState {
    /// Register a `calloop` [`Ping`] notified if this Wayland client disconnects.
    pub fn set_disconnect_ping(&self, ping: Ping) {
        if let Ok(mut guard) = self.disconnect_ping.lock() {
            *guard = Some(ping);
        }
    }
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {
        if let Ok(mut guard) = self.disconnect_ping.lock()
            && let Some(ping) = guard.take()
        {
            ping.ping();
        }
    }
}

/// Top-level `ext-session-lock-v1` session lock state.
#[derive(Debug, Default)]
pub enum SessionLockState {
    /// Normal unlocked desktop session.
    #[default]
    Unlocked,
    /// Session is actively locked by a connected lock client.
    Locked {
        lock: ExtSessionLockV1,
        surfaces: HashMap<Output, LockSurface>,
    },
    /// The lock client crashed or disconnected without calling `unlock_and_destroy`.
    /// The session remains locked with 100% opaque black outputs — never falling back to
    /// `Unlocked`.
    LockedClientDied,
}

/// Shell-level window surface adapter bridging Wayland `xdg_toplevel` and XWayland `X11Surface`.
///
/// `leaf-core` never sees this type; it tracks opaque [`WindowId`]s only.
#[derive(Debug, Clone)]
pub enum ManagedWindow {
    Wayland(ToplevelSurface),
    X11(Box<X11Surface>),
}

impl ManagedWindow {
    /// Return the backing `wl_surface`, if currently associated.
    ///
    /// Wayland toplevels always have a `wl_surface`; X11 windows have `Some(surface)` once
    /// XWayland associates the `xwayland_surface_v1` serial.
    #[must_use]
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(toplevel) => Some(toplevel.wl_surface().clone()),
            Self::X11(x11) => x11.wl_surface(),
        }
    }

    /// Request the client to close gracefully (`xdg_toplevel.close` or `WM_DELETE_WINDOW`).
    pub fn send_close(&self) {
        match self {
            Self::Wayland(toplevel) => toplevel.send_close(),
            Self::X11(x11) => {
                if let Err(err) = x11.close() {
                    warn!("failed to send X11 close request: {err}");
                }
            }
        }
    }

    /// Return the inner Wayland `ToplevelSurface` if this is a native Wayland window.
    #[must_use]
    pub fn toplevel(&self) -> Option<&ToplevelSurface> {
        match self {
            Self::Wayland(toplevel) => Some(toplevel),
            Self::X11(_) => None,
        }
    }

    /// Return the inner `X11Surface` if this is an XWayland window.
    #[must_use]
    pub fn x11_surface(&self) -> Option<&X11Surface> {
        match self {
            Self::Wayland(_) => None,
            Self::X11(x11) => Some(x11),
        }
    }

    /// Returns `true` when this window is backed by an XWayland `X11Surface`.
    #[must_use]
    pub const fn is_x11(&self) -> bool {
        matches!(self, Self::X11(_))
    }

    /// Returns `true` if the underlying protocol object is still alive.
    #[must_use]
    pub fn alive(&self) -> bool {
        match self {
            Self::Wayland(toplevel) => toplevel.alive(),
            Self::X11(x11) => x11.alive(),
        }
    }

    /// Resolve the owning client process ID, if available.
    #[must_use]
    pub fn client_pid(&self, display_handle: &DisplayHandle) -> Option<i32> {
        match self {
            Self::Wayland(toplevel) => {
                let client = toplevel.wl_surface().client()?;
                let creds = client.get_credentials(display_handle).ok()?;
                (creds.pid > 0).then_some(creds.pid)
            }
            Self::X11(x11) => x11
                .pid()
                .and_then(|pid| i32::try_from(pid).ok())
                .filter(|&pid| pid > 0),
        }
    }
}

/// An `xdg_toplevel` tracked before its first non-null buffer commit.
#[derive(Debug, Clone)]
pub struct PendingToplevel {
    pub surface: ToplevelSurface,
    /// `None` until the client performs its initial empty commit; `Some(id)` once
    /// registered as `WindowLifecycle::Pending` in `leaf-core` and sent its initial configure.
    pub core_window_id: Option<WindowId>,
    /// Set if the client sent `xdg_toplevel.set_fullscreen` before its initial empty commit
    /// (and cleared on `unset_fullscreen`) so the window enters fullscreen on its initial
    /// configure.
    pub initial_fullscreen: bool,
}

/// Unified keyboard focus target bridging native Wayland surfaces and XWayland windows.
///
/// Routing X11 windows through `KeyboardFocusTarget::X11` ensures Smithay invokes
/// `KeyboardTarget<LeafState> for X11Surface`, which delivers `XSetInputFocus` / `WM_TAKE_FOCUS`
/// and schedules X11 focus release on `leave`.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyboardFocusTarget {
    Wayland(WlSurface),
    X11(Box<X11Surface>),
}

impl KeyboardFocusTarget {
    /// Return the underlying `WlSurface`, if currently associated.
    #[must_use]
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(surface) => Some(surface.clone()),
            Self::X11(x11) => x11.wl_surface(),
        }
    }
}

/// Shell-level Wayland keyboard focus arbiter.
///
/// Priority order (highest first, matching `docs/architecture.md` Section 4):
/// 1. Active `ext-session-lock-v1` lock surface
/// 2. Active `xdg_popup` keyboard grab
/// 3. Highest-layer `wlr-layer-shell` surface with `Exclusive` interactivity
/// 4. Focused `wlr-layer-shell` surface with `OnDemand` interactivity
/// 5. `leaf-core`'s derived `focused_window`
#[derive(Debug, Clone, Default)]
pub struct ShellFocusArbiter {
    pub session_lock_surface: Option<WlSurface>,
    pub popup_grab_surface: Option<WlSurface>,
    pub exclusive_layer_surface: Option<WlSurface>,
    pub on_demand_layer_surface: Option<WlSurface>,
}

impl ShellFocusArbiter {
    /// Resolve the effective keyboard focus target from all shell tiers.
    #[must_use]
    pub fn resolve(
        &self,
        core_focused_target: Option<KeyboardFocusTarget>,
    ) -> Option<KeyboardFocusTarget> {
        self.session_lock_surface
            .clone()
            .or_else(|| self.popup_grab_surface.clone())
            .or_else(|| self.exclusive_layer_surface.clone())
            .or_else(|| self.on_demand_layer_surface.clone())
            .map(KeyboardFocusTarget::Wayland)
            .or(core_focused_target)
    }
}

/// Queued window configure parameters held during interactive resize coalescing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingConfigure {
    pub rect: Rect,
    pub tiled: bool,
    pub fullscreen: bool,
    pub activated: bool,
}

/// Main Smithay compositor state bridging Wayland protocols and pure `leaf-core`.
pub struct LeafState {
    pub core: State,
    pub config: Config,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, Self>,

    // Smithay protocol states
    pub compositor_state: CompositorState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<Self>,
    pub seat: Seat<Self>,
    pub output_manager_state: OutputManagerState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: XdgDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub session_lock_manager_state: SessionLockManagerState,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub data_control_state: DataControlState,
    pub xdg_activation_state: XdgActivationState,
    pub idle_inhibit_manager_state: IdleInhibitManagerState,
    pub idle_notifier_state: IdleNotifierState<Self>,
    pub screencopy_manager_state: ScreencopyManagerState,
    pub ext_workspace_state: ExtWorkspaceManagerState,
    pub output_management_state: OutputManagementState,
    pub output_power_manager_state: OutputPowerManagerState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    pub drm_syncobj_state: Option<DrmSyncobjState>,
    pub fractional_scale_manager_state: FractionalScaleManagerState,
    pub viewporter_state: ViewporterState,
    pub cursor_shape_manager_state: CursorShapeManagerState,
    pub pointer_constraints_state: PointerConstraintsState,
    pub relative_pointer_manager_state: RelativePointerManagerState,
    pub xwayland_shell_state: XWaylandShellState,
    pub popups: PopupManager,

    // XWayland runtime state
    pub xwm: Option<X11Wm>,
    pub xwayland_display: Option<u32>,
    pub xwayland_client: Option<Client>,
    pub xwayland_enabled: bool,
    pub xwayland_status: XWaylandStatus,
    pub xwayland_respawn_attempts: u32,
    pub override_redirect_windows: Vec<X11Surface>,

    // Idle inhibition & queued screencopy frames
    pub idle_inhibiting_surfaces: Vec<WlSurface>,
    pub pending_screencopies: Vec<PendingScreencopy>,

    // Top-level session lock state (`ext-session-lock-v1`)
    pub session_lock: SessionLockState,
    pub session_lock_ping: Ping,

    // Window & surface tracking
    pub pending_toplevels: HashMap<ObjectId, PendingToplevel>,
    pub mapped_windows: HashMap<WindowId, ManagedWindow>,
    pub surface_to_window: HashMap<ObjectId, WindowId>,
    pub x11_window_to_window: HashMap<u32, WindowId>,

    // Output registry (`MonitorId <-> Output`)
    pub outputs: HashMap<MonitorId, Output>,
    pub output_globals: HashMap<MonitorId, GlobalId>,
    pub output_enabled_overrides: HashMap<String, bool>,
    pub wlr_output_overrides: HashMap<String, RuntimeOutputOverride>,
    /// Per-output DPMS power mode (`true` = On, `false` = Off; absent defaults to `true`).
    pub output_power_modes: HashMap<String, bool>,
    /// Queued `zwlr_output_configuration_v1` requests handled by the `udev` DRM backend.
    pub pending_output_configs: Vec<PendingOutputConfig>,

    // Input, keybinding modes & pointer tracking
    pub keybinds: KeybindEngine,
    pub pointer: PointerState,

    // Interactive resize configure-coalescing (at most one pending configure in flight per window)
    pub interactive_resize_active: bool,
    pub in_flight_configures: HashMap<WindowId, Serial>,
    pub coalesced_configures: HashMap<WindowId, PendingConfigure>,

    // Shell focus arbitration & runtime bookkeeping
    pub focus_arbiter: ShellFocusArbiter,
    pub cursor_status: CursorImageStatus,
    pub client_cursor_status: CursorImageStatus,
    pub solid_elements: SolidElementCache,
    pub redraw_requested: HashSet<MonitorId>,
    pub ipc_events: Vec<IpcEvent>,
    pub ipc_server: Option<IpcServer>,
    pub wayland_display: Option<String>,
    pub leaf_socket: Option<String>,
    pub config_path: Option<PathBuf>,
    pub nested_mod: Option<Modifier>,
    /// When `true` (active GL backend), `zwp_linux_dmabuf_v1` imports are queued in
    /// `pending_dmabuf_imports` so the backend can validate them via `GlesRenderer::import_dmabuf`.
    pub defer_dmabuf_import: bool,
    pub pending_dmabuf_imports: Vec<(Dmabuf, ImportNotifier)>,
    /// Pending virtual terminal switch requested via `XF86Switch_VT_1..12` (`Ctrl+Alt+F1..F12`).
    pub pending_vt_switch: Option<i32>,
    /// Set whenever output config or runtime `output_enabled_overrides` change and need backend
    /// reconciliation.
    pub output_config_dirty: bool,
    /// Set whenever `zwlr_output_power_management_v1` changes an output's DPMS mode.
    pub output_power_dirty: bool,
    /// Set whenever input config changes on reload and needs backend device reconciliation.
    pub input_config_dirty: bool,
    /// Set whenever `cursor` config changes on reload and requires rebuilding `CursorThemeCache`.
    pub cursor_config_dirty: bool,
    /// Set to `true` by the bare-metal `udev` DRM backend so `zwlr_output_manager_v1` routes
    /// `test`/`apply` through `DrmManager` instead of mutating virtual outputs directly.
    pub udev_backend_active: bool,
    /// Spawned child processes tracked for non-blocking zombie reaping on the `calloop` event loop.
    pub pending_children: Vec<Child>,
    /// Whether the periodic non-blocking child-reaper `calloop` timer is currently armed.
    reaper_timer_armed: bool,
    pub running: bool,
}

impl LeafState {
    /// Create a new `LeafState` with all Phase 1 Wayland protocol globals registered.
    #[must_use]
    pub fn new(
        display_handle: DisplayHandle,
        loop_handle: LoopHandle<'static, Self>,
        config: Config,
    ) -> Self {
        let mut core = State::new(config.to_core_config());
        core.static_rules = config.static_window_rules();
        for ws in &config.workspaces {
            core.apply_event(CoreEvent::WorkspacePreferredOutputUpdated {
                name: ws.name.clone(),
                preferred_output: ws.output.clone(),
            });
        }

        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&display_handle, "seat0");
        let xkb_cfg = keybinds::xkb_config_from_keyboard(&config.input.keyboard);
        match seat.add_keyboard(
            xkb_cfg,
            config.input.keyboard.repeat_delay,
            config.input.keyboard.repeat_rate,
        ) {
            Ok(keyboard) => {
                keybinds::apply_numlock_state(&keyboard, config.input.keyboard.numlock);
            }
            Err(err) => {
                warn!("failed to initialize seat keyboard: {err}");
            }
        }
        seat.add_pointer();

        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&display_handle);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&display_handle);
        let session_lock_manager_state =
            SessionLockManagerState::new::<Self, _>(&display_handle, |_| true);
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&display_handle);
        let data_control_state = DataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            |_| true,
        );
        let xdg_activation_state = XdgActivationState::new::<Self>(&display_handle);
        let idle_inhibit_manager_state = IdleInhibitManagerState::new::<Self>(&display_handle);
        let idle_notifier_state = IdleNotifierState::new(&display_handle, loop_handle.clone());
        let screencopy_manager_state = ScreencopyManagerState::new(&display_handle);
        let ext_workspace_state = ExtWorkspaceManagerState::new(&display_handle);
        let output_management_state = OutputManagementState::new(&display_handle);
        let output_power_manager_state = OutputPowerManagerState::new(&display_handle);
        let dmabuf_state = DmabufState::new();
        let fractional_scale_manager_state =
            FractionalScaleManagerState::new::<Self>(&display_handle);
        let viewporter_state = ViewporterState::new::<Self>(&display_handle);
        let cursor_shape_manager_state = CursorShapeManagerState::new::<Self>(&display_handle);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&display_handle);
        let relative_pointer_manager_state =
            RelativePointerManagerState::new::<Self>(&display_handle);
        let xwayland_shell_state = XWaylandShellState::new::<Self>(&display_handle);

        let (session_lock_ping, ping_source) =
            ping::make_ping().expect("failed to create session-lock disconnect ping");
        if let Err(err) = loop_handle.insert_source(ping_source, |(), &mut (), state| {
            state.reconcile_session_lock();
        }) {
            warn!("failed to register session-lock disconnect ping source: {err}");
        }

        let keybinds = KeybindEngine::new(&config.modes);

        Self {
            core,
            config,
            display_handle,
            loop_handle,
            compositor_state,
            shm_state,
            seat_state,
            seat,
            output_manager_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell_state,
            session_lock_manager_state,
            data_device_state,
            primary_selection_state,
            data_control_state,
            xdg_activation_state,
            idle_inhibit_manager_state,
            idle_notifier_state,
            screencopy_manager_state,
            ext_workspace_state,
            output_management_state,
            output_power_manager_state,
            dmabuf_state,
            dmabuf_global: None,
            drm_syncobj_state: None,
            fractional_scale_manager_state,
            viewporter_state,
            cursor_shape_manager_state,
            pointer_constraints_state,
            relative_pointer_manager_state,
            xwayland_shell_state,
            popups: PopupManager::default(),
            xwm: None,
            xwayland_display: None,
            xwayland_client: None,
            xwayland_enabled: false,
            xwayland_status: XWaylandStatus::Stopped,
            xwayland_respawn_attempts: 0,
            override_redirect_windows: Vec::new(),
            idle_inhibiting_surfaces: Vec::new(),
            pending_screencopies: Vec::new(),
            session_lock: SessionLockState::Unlocked,
            session_lock_ping,
            pending_toplevels: HashMap::new(),
            mapped_windows: HashMap::new(),
            surface_to_window: HashMap::new(),
            x11_window_to_window: HashMap::new(),
            outputs: HashMap::new(),
            output_globals: HashMap::new(),
            output_enabled_overrides: HashMap::new(),
            wlr_output_overrides: HashMap::new(),
            output_power_modes: HashMap::new(),
            pending_output_configs: Vec::new(),
            keybinds,
            pointer: PointerState::default(),
            interactive_resize_active: false,
            in_flight_configures: HashMap::new(),
            coalesced_configures: HashMap::new(),
            focus_arbiter: ShellFocusArbiter::default(),
            cursor_status: CursorImageStatus::default_named(),
            client_cursor_status: CursorImageStatus::default_named(),
            solid_elements: SolidElementCache::default(),
            redraw_requested: HashSet::new(),
            ipc_events: Vec::new(),
            ipc_server: None,
            wayland_display: None,
            leaf_socket: None,
            config_path: None,
            nested_mod: None,
            defer_dmabuf_import: false,
            pending_dmabuf_imports: Vec::new(),
            pending_vt_switch: None,
            output_config_dirty: false,
            output_power_dirty: false,
            input_config_dirty: false,
            cursor_config_dirty: false,
            udev_backend_active: false,
            pending_children: Vec::new(),
            reaper_timer_armed: false,
            running: true,
        }
    }

    /// Track a spawned child process for non-blocking zombie reaping on the `calloop` event loop,
    /// avoiding per-child OS reaper threads.
    pub fn track_spawned_child(&mut self, child: Child) {
        self.reap_exited_children();
        self.pending_children.push(child);
        if !self.reaper_timer_armed {
            let timer = Timer::from_duration(Duration::from_secs(1));
            if self
                .loop_handle
                .insert_source(timer, |_, _, state: &mut LeafState| {
                    state.reap_exited_children();
                    if state.pending_children.is_empty() {
                        state.reaper_timer_armed = false;
                        TimeoutAction::Drop
                    } else {
                        TimeoutAction::ToDuration(Duration::from_secs(1))
                    }
                })
                .is_ok()
            {
                self.reaper_timer_armed = true;
            }
        }
    }

    /// Reap any exited child processes without blocking.
    pub fn reap_exited_children(&mut self) {
        self.pending_children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    /// Spawn `/usr/bin/Xwayland` in rootless mode and attach `X11Wm` on `calloop` (non-fatal if
    /// `Xwayland` is unavailable). Enables automatic respawn on unexpected exit.
    pub fn start_xwayland(&mut self) -> io::Result<u32> {
        self.xwayland_enabled = true;
        xwayland::start_xwayland(self)
    }

    /// Returns `true` when `ext-session-lock-v1` is active (including `LockedClientDied`).
    ///
    /// While locked, desktop surfaces are bypassed during rendering, normal keybinds are
    /// suppressed, and mutating IPC requests are rejected.
    #[must_use]
    pub fn is_session_locked(&self) -> bool {
        !matches!(self.session_lock, SessionLockState::Unlocked)
    }

    /// Return the live [`LockSurface`] attached to `output`, if the session is locked by a
    /// live lock client and a live surface exists for `output`.
    #[must_use]
    pub fn lock_surface_for_output(&self, output: &Output) -> Option<&LockSurface> {
        match &self.session_lock {
            SessionLockState::Locked { lock, surfaces } if lock.is_alive() => {
                surfaces.get(output).filter(|ls| ls.alive())
            }
            _ => None,
        }
    }

    /// Look up the [`MonitorId`] hosting an active `ext-session-lock-v1` surface.
    #[must_use]
    pub fn monitor_for_lock_surface(&self, surface: &WlSurface) -> Option<MonitorId> {
        let SessionLockState::Locked { lock, surfaces } = &self.session_lock else {
            return None;
        };
        if !lock.is_alive() {
            return None;
        }
        for (output, lock_surface) in surfaces {
            if lock_surface.wl_surface() == surface && lock_surface.alive() {
                return self
                    .outputs
                    .iter()
                    .find(|(_, out)| *out == output)
                    .map(|(&mid, _)| mid);
            }
        }
        None
    }

    /// Clear Wayland pointer focus (sending `wl_pointer.leave` to any previously focused client).
    pub fn clear_pointer_focus(&mut self) {
        if let Some(pointer) = self.seat.get_pointer() {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: self.pointer.location,
                    serial,
                    time: InputTime::from_millis(0),
                },
            );
            pointer.frame(self);
        }
        self.pointer.last_hovered_window = None;
        self.pointer.last_absolute_location = None;
    }

    /// Detect abrupt lock-client disconnect/crash without `unlock_and_destroy` and transition
    /// `Locked -> LockedClientDied` (never falling back to `Unlocked`), pruning dead surfaces
    /// and forcing an opaque-black redraw on all outputs.
    pub fn reconcile_session_lock(&mut self) {
        let client_died = match &mut self.session_lock {
            SessionLockState::Locked { lock, surfaces } => {
                if !lock.is_alive() {
                    true
                } else {
                    surfaces.retain(|_, ls| ls.alive());
                    false
                }
            }
            SessionLockState::Unlocked | SessionLockState::LockedClientDied => false,
        };

        if client_died {
            warn!(
                "ext-session-lock client disconnected without unlock_and_destroy; \
                 transitioning to LockedClientDied (outputs remain opaque black)"
            );
            self.session_lock = SessionLockState::LockedClientDied;
            self.focus_arbiter.session_lock_surface = None;
            self.focus_arbiter.popup_grab_surface = None;
            self.focus_arbiter.exclusive_layer_surface = None;
            self.focus_arbiter.on_demand_layer_surface = None;
            input::pointer::cancel_active_grab(self);
            pointer_constraints::deactivate_active_constraint(self, false);
            self.clear_pointer_focus();
            self.reevaluate_focus();
            for &mid in self.outputs.keys() {
                self.redraw_requested.insert(mid);
            }
        }
    }

    /// Bind and start the Unix domain socket IPC server on `self.loop_handle`.
    pub fn start_ipc(&mut self, socket_path: PathBuf) -> io::Result<PathBuf> {
        ipc::start_server(self, socket_path)
    }

    /// Broadcast any queued [`IpcEvent`]s to subscribed IPC clients.
    pub fn flush_ipc_events(&mut self) {
        ipc::broadcast_events(self);
    }

    /// Update the active keybinding mode and emit [`IpcEvent::ModeChanged`] if it changed.
    pub fn set_keybind_mode(&mut self, mode: String) {
        if self.keybinds.current_mode != mode {
            debug!(
                "keybinding mode changed: '{}' -> '{}'",
                self.keybinds.current_mode, mode
            );
            self.keybinds.current_mode = mode.clone();
            self.ipc_events.push(IpcEvent::ModeChanged { mode });
            for mid in self.core.monitors.keys() {
                self.redraw_requested.insert(mid);
            }
        }
    }

    /// Reset Quasi-Normal / latched modal state back to Passthrough (`"default"`), cancelling
    /// any active marquee grab and collapsing elevated selections/submodes (while preserving `Mark`).
    pub fn reset_interaction_mode(&mut self) {
        self.keybinds.quasi_active = false;
        self.set_keybind_mode(keybinds::DEFAULT_MODE.to_string());
        if matches!(
            self.pointer.grab,
            Some(ActivePointerGrab {
                kind: PointerGrab::MarqueeSelect { .. },
                ..
            })
        ) {
            pointer::cancel_active_grab(self);
        }
        let _ = self.apply_core_action(CoreAction::CollapseToLeaf);
    }

    /// Advertise `zwp_linux_dmabuf_v1` with the given renderer-supported formats and enable
    /// deferred EGL import validation.
    pub fn init_dmabuf_global(&mut self, formats: impl IntoIterator<Item = Format>) {
        let global = self
            .dmabuf_state
            .create_global::<Self>(&self.display_handle, formats);
        self.dmabuf_global = Some(global);
        self.defer_dmabuf_import = true;
    }

    /// Advertise `zwp_linux_dmabuf_v1` v4 with default `DmabufFeedback` (scanout + render
    /// tranches) and enable deferred EGL import validation.
    pub fn init_dmabuf_global_with_feedback(&mut self, feedback: &DmabufFeedback) {
        let global = self
            .dmabuf_state
            .create_global_with_default_feedback::<Self>(&self.display_handle, feedback);
        self.dmabuf_global = Some(global);
        self.defer_dmabuf_import = true;
    }

    /// Advertise `wp_linux_drm_syncobj_manager_v1` explicit synchronization when `import_device`
    /// supports `syncobj_eventfd`.
    pub fn init_drm_syncobj_global(&mut self, import_device: DrmDeviceFd) -> bool {
        if self.drm_syncobj_state.is_some() {
            return true;
        }
        if drm_syncobj::supports_syncobj_eventfd(&import_device) {
            let syncobj_state = DrmSyncobjState::new::<Self>(&self.display_handle, import_device);
            self.drm_syncobj_state = Some(syncobj_state);
            info!("advertised wp_linux_drm_syncobj_manager_v1 (explicit sync)");
            true
        } else {
            info!("DRM device does not support syncobj_eventfd; explicit sync disabled");
            false
        }
    }

    /// Schedule a redraw for the monitor currently under the pointer (and any previous monitor
    /// that displayed the cursor), ensuring cursor shape/position/visibility changes render
    /// without leaving ghost cursors on output transitions.
    pub fn request_cursor_redraw(&mut self) {
        let current = input::pointer::monitor_at(self, self.pointer.location);
        if let Some(prev) = self.pointer.last_cursor_monitor
            && Some(prev) != current
        {
            self.redraw_requested.insert(prev);
        }
        if let Some(mid) = current {
            self.redraw_requested.insert(mid);
            self.pointer.last_cursor_monitor = Some(mid);
        } else {
            for &mid in self.outputs.keys() {
                self.redraw_requested.insert(mid);
            }
        }
    }

    /// Compute the logical output size for a physical mode and fractional scale:
    /// `ceil(physical / scale)` (clamped to `>= 1`).
    #[must_use]
    pub fn logical_output_size(physical_size: (i32, i32), scale: f64) -> (i32, i32) {
        geometry::logical_output_size(physical_size, scale)
    }

    /// Returns `true` if `output_name` is currently powered on (DPMS On; defaults to `true`).
    #[must_use]
    pub fn is_output_powered_on(&self, output_name: &str) -> bool {
        self.output_power_modes
            .get(output_name)
            .copied()
            .unwrap_or(true)
    }

    /// Set the DPMS power mode (`On` / `Off`) for an active output by name, broadcasting the
    /// updated mode to all bound `zwlr_output_power_v1` clients and flagging backend DPMS
    /// reconciliation.
    ///
    /// Returns `false` if no active output with `output_name` exists.
    pub fn set_output_power(&mut self, output_name: &str, powered_on: bool) -> bool {
        let monitor_id = self
            .outputs
            .iter()
            .find(|(_, out)| out.name() == output_name)
            .map(|(&mid, _)| mid);
        let Some(monitor_id) = monitor_id else {
            return false;
        };

        let prev = self.is_output_powered_on(output_name);
        self.output_power_modes
            .insert(output_name.to_string(), powered_on);
        if prev != powered_on {
            self.output_power_dirty = true;
            if powered_on {
                self.redraw_requested.insert(monitor_id);
            }
        }
        output_management::broadcast_output_power_mode(self, output_name, powered_on);
        true
    }

    /// Register a Wayland output (`wl_output` global) and connect it in `leaf-core`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_output(
        &mut self,
        name: String,
        physical_size: (i32, i32),
        refresh_mhz: i32,
        scale: f64,
        position: (i32, i32),
        transform: Transform,
        physical_properties: PhysicalProperties,
    ) -> MonitorId {
        let monitor_id = self.add_output_without_head_sync(
            name.clone(),
            physical_size,
            refresh_mhz,
            scale,
            position,
            transform,
            physical_properties.clone(),
        );
        if !self.udev_backend_active {
            output_management::on_non_udev_output_added(
                self,
                name,
                physical_size,
                refresh_mhz,
                scale,
                position,
                transform,
                physical_properties,
            );
        }
        monitor_id
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_output_without_head_sync(
        &mut self,
        name: String,
        physical_size: (i32, i32),
        refresh_mhz: i32,
        scale: f64,
        position: (i32, i32),
        transform: Transform,
        physical_properties: PhysicalProperties,
    ) -> MonitorId {
        let output = Output::new(name.clone(), physical_properties);
        let mode = Mode {
            size: (physical_size.0.max(1), physical_size.1.max(1)).into(),
            refresh: refresh_mhz.max(1),
        };
        output.change_current_state(
            Some(mode),
            Some(transform),
            Some(Scale::Fractional(scale)),
            Some(position.into()),
        );
        output.set_preferred(mode);
        let global_id = output.create_global::<Self>(&self.display_handle);

        let transformed_phys = output_config::transformed_physical_size(physical_size, transform);
        let (logical_w, logical_h) = Self::logical_output_size(transformed_phys, scale);
        let geometry = Rect::new(position.0, position.1, logical_w, logical_h);

        self.output_power_modes.insert(name.clone(), true);
        let (monitor_id, effects) = self.core.on_monitor_added(name, geometry, geometry);
        self.outputs.insert(monitor_id, output);
        self.output_globals.insert(monitor_id, global_id);
        self.execute_effects(effects);
        if self.is_session_locked() {
            // New output has no lock surface yet; ensure it renders opaque black immediately.
            self.redraw_requested.insert(monitor_id);
            self.reevaluate_focus();
        }
        monitor_id
    }

    /// Disconnect a Wayland output (removing its `wl_output` global) and detach it from `leaf-core`.
    pub fn remove_output(&mut self, monitor_id: MonitorId) -> bool {
        let output_name = self.outputs.get(&monitor_id).map(Output::name);
        let removed = self.remove_output_keep_head(monitor_id);
        if removed
            && !self.udev_backend_active
            && let Some(name) = output_name
        {
            output_management::on_non_udev_output_removed(self, &name);
        }
        removed
    }

    /// Remove a Wayland output and `leaf-core` monitor while leaving its `zwlr_output_head_v1`
    /// tracked (used when a head is disabled rather than physically unplugged).
    pub(crate) fn remove_output_keep_head(&mut self, monitor_id: MonitorId) -> bool {
        let removed_output = self.outputs.remove(&monitor_id);
        if let Some(global_id) = self.output_globals.remove(&monitor_id) {
            self.display_handle.remove_global::<Self>(global_id);
        }
        let Some(output) = removed_output else {
            return false;
        };
        let output_name = output.name();
        self.output_power_modes.remove(&output_name);
        output_management::notify_output_power_removed(self, &output_name);
        screencopy::fail_pending_screencopies(self, monitor_id);
        if let SessionLockState::Locked { surfaces, .. } = &mut self.session_lock {
            surfaces.remove(&output);
        }
        {
            let map = desktop::layer_map_for_output(&output);
            for layer in map.layers() {
                layer.layer_surface().send_close();
            }
        }
        pointer::cancel_geometry_dependent_grab_for_monitor(self, monitor_id);
        self.apply_core_event(CoreEvent::MonitorRemoved { monitor_id });
        pointer::cancel_grab_if_invalidated(self);
        self.pointer.location = pointer::clamp_pointer_to_outputs(self, self.pointer.location);
        self.reevaluate_focus();
        true
    }

    /// Update an existing output's mode, refresh rate, scale, position, or transform and
    /// re-configure its workspace, mapped layer-shell surfaces, and active lock surface.
    #[allow(clippy::too_many_arguments)]
    pub fn update_output_geometry(
        &mut self,
        monitor_id: MonitorId,
        physical_size: (i32, i32),
        refresh_mhz: i32,
        scale: f64,
        position: (i32, i32),
        transform: Transform,
    ) {
        let output_name = self.outputs.get(&monitor_id).map(Output::name);
        self.update_output_geometry_without_head_sync(
            monitor_id,
            physical_size,
            refresh_mhz,
            scale,
            position,
            transform,
        );
        if !self.udev_backend_active
            && let Some(name) = output_name
        {
            output_management::on_non_udev_output_updated(
                self,
                &name,
                physical_size,
                refresh_mhz,
                scale,
                position,
                transform,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_output_geometry_without_head_sync(
        &mut self,
        monitor_id: MonitorId,
        physical_size: (i32, i32),
        refresh_mhz: i32,
        scale: f64,
        position: (i32, i32),
        transform: Transform,
    ) {
        if let Some(output) = self.outputs.get(&monitor_id) {
            let mode = Mode {
                size: (physical_size.0.max(1), physical_size.1.max(1)).into(),
                refresh: refresh_mhz.max(1),
            };
            output.change_current_state(
                Some(mode),
                Some(transform),
                Some(Scale::Fractional(scale)),
                Some(position.into()),
            );
            output.set_preferred(mode);
        }
        let transformed_phys = output_config::transformed_physical_size(physical_size, transform);
        let (logical_w, logical_h) = Self::logical_output_size(transformed_phys, scale);
        let geometry = Rect::new(position.0, position.1, logical_w, logical_h);
        let (workarea, layer_surfaces) = self
            .outputs
            .get(&monitor_id)
            .map(|output| {
                let mut map = desktop::layer_map_for_output(output);
                map.arrange();
                let surfaces: Vec<WlSurface> =
                    map.layers().map(|l| l.wl_surface().clone()).collect();
                (compute_workarea_from_layer_map(&map, geometry), surfaces)
            })
            .unwrap_or((geometry, Vec::new()));
        for surface in &layer_surfaces {
            self.sync_surface_output(surface, Some(monitor_id));
        }
        let lock_surface = self
            .outputs
            .get(&monitor_id)
            .and_then(|out| self.lock_surface_for_output(out))
            .cloned();
        if let Some(lock_surface) = lock_surface {
            lock_surface.with_pending_state(|state| {
                state.size = Some((logical_w.max(1) as u32, logical_h.max(1) as u32).into());
            });
            lock_surface.send_configure();
            self.sync_surface_output(lock_surface.wl_surface(), Some(monitor_id));
        }
        let effects = self.core.apply_event(CoreEvent::MonitorGeometryChanged {
            monitor_id,
            geometry,
            workarea,
        });
        self.execute_effects(effects);
        pointer::cancel_geometry_dependent_grab_for_monitor(self, monitor_id);
        self.pointer.location = pointer::clamp_pointer_to_outputs(self, self.pointer.location);
        self.reevaluate_focus();
    }

    /// Push the current non-exclusive `workarea` from `layer_map_for_output` into `leaf-core`
    /// if it changed since the last arrangement.
    pub fn sync_workarea_for_monitor(&mut self, monitor_id: MonitorId) {
        let Some(monitor) = self.core.monitors.get(monitor_id) else {
            return;
        };
        let geometry = monitor.geometry;
        let current_workarea = monitor.workarea;
        let Some(output) = self.outputs.get(&monitor_id) else {
            return;
        };
        let new_workarea = {
            let map = desktop::layer_map_for_output(output);
            compute_workarea_from_layer_map(&map, geometry)
        };
        if new_workarea != current_workarea {
            let effects = self.core.apply_event(CoreEvent::MonitorGeometryChanged {
                monitor_id,
                geometry,
                workarea: new_workarea,
            });
            self.execute_effects(effects);
        }
    }

    /// Look up the [`MonitorId`] hosting a `wlr-layer-shell` surface (or its popup/subsurface).
    #[must_use]
    pub fn monitor_for_layer_surface(&self, surface: &WlSurface) -> Option<MonitorId> {
        for (&mid, output) in &self.outputs {
            let map = desktop::layer_map_for_output(output);
            if map
                .layer_for_surface(surface, WindowSurfaceType::ALL)
                .is_some()
            {
                return Some(mid);
            }
        }
        None
    }

    /// Apply a pure `CoreAction` and execute all resulting shell effects.
    pub fn apply_core_action(&mut self, action: CoreAction) -> Result<(), CoreError> {
        let effects = self.core.apply(action)?;
        self.solid_elements.prune_stale_receptacles(&self.core);
        self.execute_effects(effects);
        Ok(())
    }

    /// Apply a pure `CoreEvent` and execute all resulting shell effects.
    pub fn apply_core_event(&mut self, event: CoreEvent) {
        match &event {
            CoreEvent::WindowUnmapped { window_id } => {
                self.solid_elements.prune_window(*window_id);
            }
            CoreEvent::MonitorRemoved { monitor_id } => {
                self.solid_elements.prune_monitor(*monitor_id);
            }
            _ => {}
        }
        let effects = self.core.apply_event(event);
        self.solid_elements.prune_stale_receptacles(&self.core);
        self.execute_effects(effects);
    }

    /// Translate synchronous `leaf-core` [`Effect`]s into Smithay protocol operations.
    pub fn execute_effects(&mut self, effects: Vec<Effect>) {
        let mut sync_workspaces = false;
        for effect in effects {
            match effect {
                Effect::ConfigureWindow {
                    id,
                    rect,
                    tiled,
                    fullscreen,
                    activated,
                } => {
                    self.configure_window(id, rect, tiled, fullscreen, activated);
                }
                Effect::CloseWindow { id } => {
                    if let Some(window) = self.mapped_windows.get(&id) {
                        window.send_close();
                    }
                }
                Effect::ReevaluateFocus => {
                    self.focus_arbiter.on_demand_layer_surface = None;
                    self.reevaluate_focus();
                }
                Effect::EmitIpcEvent(event) => {
                    if matches!(
                        event,
                        CoreIpcEvent::WorkspaceChanged { .. }
                            | CoreIpcEvent::MonitorChanged { .. }
                            | CoreIpcEvent::FocusChanged { .. }
                    ) {
                        sync_workspaces = true;
                    }
                    self.ipc_events.push(IpcEvent::from(event));
                }
                Effect::RequestRedraw { monitor_id } => {
                    self.redraw_requested.insert(monitor_id);
                }
            }
        }
        if sync_workspaces {
            ext_workspace::sync_ext_workspaces(self);
        }
    }

    /// Apply a `ConfigureWindow` effect to the corresponding managed window, coalescing
    /// intermediate configures during interactive pointer resize so Wayland toplevels have at
    /// most one configure in flight and X11 windows are frame-coalesced.
    fn configure_window(
        &mut self,
        id: WindowId,
        rect: Rect,
        tiled: bool,
        fullscreen: bool,
        activated: bool,
    ) {
        let cfg = PendingConfigure {
            rect,
            tiled,
            fullscreen,
            activated,
        };
        if self.interactive_resize_active {
            let is_x11 = self
                .mapped_windows
                .get(&id)
                .is_some_and(ManagedWindow::is_x11);
            if is_x11 || self.in_flight_configures.contains_key(&id) {
                self.coalesced_configures.insert(id, cfg);
                return;
            }
        }
        self.send_window_configure(id, cfg);
    }

    /// Send a configure immediately to a Wayland `xdg_toplevel` or XWayland `X11Surface`.
    fn send_window_configure(&mut self, id: WindowId, cfg: PendingConfigure) {
        let Some(window) = self.mapped_windows.get(&id).cloned() else {
            return;
        };

        let host_monitor = self
            .core
            .windows
            .get(id)
            .and_then(|w| self.core.monitor_for_workspace(w.workspace));
        let bounds = host_monitor
            .and_then(|mid| self.core.monitors.get(mid))
            .map(|m| m.workarea.clamp_min_one());

        let clamped = cfg.rect.clamp_min_one();

        match window {
            ManagedWindow::Wayland(toplevel) => {
                // Sync output membership and `wp_fractional_scale_v1` preferred scale.
                self.sync_surface_output(toplevel.wl_surface(), host_monitor);

                toplevel.with_pending_state(|state| {
                    state.size = Some((clamped.width, clamped.height).into());
                    state.bounds = bounds.map(|b| (b.width, b.height).into());
                    if state.decoration_mode.is_none() {
                        state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
                    }
                    if cfg.tiled {
                        state.states.set(xdg_toplevel::State::TiledLeft);
                        state.states.set(xdg_toplevel::State::TiledRight);
                        state.states.set(xdg_toplevel::State::TiledTop);
                        state.states.set(xdg_toplevel::State::TiledBottom);
                    } else {
                        state.states.unset(xdg_toplevel::State::TiledLeft);
                        state.states.unset(xdg_toplevel::State::TiledRight);
                        state.states.unset(xdg_toplevel::State::TiledTop);
                        state.states.unset(xdg_toplevel::State::TiledBottom);
                    }
                    if cfg.fullscreen {
                        state.states.set(xdg_toplevel::State::Fullscreen);
                    } else {
                        state.states.unset(xdg_toplevel::State::Fullscreen);
                    }
                    if cfg.activated {
                        state.states.set(xdg_toplevel::State::Activated);
                    } else {
                        state.states.unset(xdg_toplevel::State::Activated);
                    }
                });

                let force_configure = !toplevel.is_initial_configure_sent()
                    || self
                        .pending_toplevels
                        .contains_key(&toplevel.wl_surface().id());
                let sent_serial = if force_configure {
                    Some(toplevel.send_configure())
                } else {
                    toplevel.send_pending_configure()
                };

                if self.interactive_resize_active
                    && let Some(serial) = sent_serial
                {
                    self.in_flight_configures.insert(id, serial);
                }
            }
            ManagedWindow::X11(x11) => {
                if let Some(surface) = x11.wl_surface() {
                    self.sync_surface_output(&surface, host_monitor);
                }

                // Pass global logical coordinates so X11 popups/menus (e.g. Steam dropdowns)
                // anchor accurately relative to their parent window.
                let x11_rect = Rectangle::new(
                    (clamped.x, clamped.y).into(),
                    (clamped.width, clamped.height).into(),
                );
                if let Err(err) = x11.configure(x11_rect) {
                    warn!("failed to configure X11 window {}: {err}", x11.window_id());
                }
                if x11.is_fullscreen() != cfg.fullscreen
                    && let Err(err) = x11.set_fullscreen(cfg.fullscreen)
                {
                    warn!(
                        "failed to update X11 fullscreen state for {}: {err}",
                        x11.window_id()
                    );
                }
                if x11.is_activated() != cfg.activated
                    && let Err(err) = x11.set_activated(cfg.activated)
                {
                    warn!(
                        "failed to update X11 activated state for {}: {err}",
                        x11.window_id()
                    );
                }
                if cfg.activated
                    && x11.is_mapped()
                    && let Some(xwm) = self.xwm.as_mut()
                {
                    let _ = xwm.raise_window(x11.as_ref());
                }
            }
        }
    }

    /// Handle client `xdg_surface.ack_configure`: clear in-flight tracking and send any
    /// coalesced interactive-resize configure waiting for this window.
    pub fn on_ack_configure(&mut self, surface: &WlSurface, configure: Configure) {
        let Configure::Toplevel(toplevel_cfg) = configure else {
            return;
        };
        let Some(&win_id) = self.surface_to_window.get(&surface.id()) else {
            return;
        };

        let acked_in_flight = self
            .in_flight_configures
            .get(&win_id)
            .is_some_and(|&sent| toplevel_cfg.serial >= sent);
        if acked_in_flight {
            self.in_flight_configures.remove(&win_id);
            if let Some(coalesced) = self.coalesced_configures.remove(&win_id) {
                self.send_window_configure(win_id, coalesced);
            }
        }
    }

    /// Flush all coalesced configures and clear in-flight tracking (called when an
    /// interactive resize gesture finishes or is cancelled).
    pub fn flush_coalesced_configures(&mut self) {
        self.in_flight_configures.clear();
        let pending: Vec<(WindowId, PendingConfigure)> =
            self.coalesced_configures.drain().collect();
        for (id, cfg) in pending {
            self.send_window_configure(id, cfg);
        }
    }

    /// Flush any frame-coalesced `ManagedWindow::X11` configures (called once per output frame
    /// tick during interactive resize so X11 windows receive at most one configure per frame).
    pub fn flush_x11_coalesced_configures(&mut self) {
        if self.coalesced_configures.is_empty() {
            return;
        }
        let x11_ids: Vec<WindowId> = self
            .coalesced_configures
            .keys()
            .copied()
            .filter(|id| {
                self.mapped_windows
                    .get(id)
                    .is_some_and(ManagedWindow::is_x11)
            })
            .collect();
        for id in x11_ids {
            if let Some(cfg) = self.coalesced_configures.remove(&id) {
                self.send_window_configure(id, cfg);
            }
        }
    }

    /// Update `wl_surface.enter`/`leave` and `wp_fractional_scale_v1` for a surface on `monitor_id`.
    pub fn sync_surface_output(&self, surface: &WlSurface, monitor_id: Option<MonitorId>) {
        for (&mid, output) in &self.outputs {
            if Some(mid) == monitor_id {
                output.enter(surface);
                let scale = output.current_scale().fractional_scale();
                compositor::with_states(surface, |states| {
                    fractional_scale::with_fractional_scale(states, |fs| {
                        fs.set_preferred_scale(scale);
                    });
                });
            } else {
                output.leave(surface);
            }
        }
    }

    /// Re-evaluate Wayland keyboard focus via [`ShellFocusArbiter`].
    pub fn reevaluate_focus(&mut self) {
        self.reconcile_session_lock();
        self.update_idle_inhibit_state();

        let target = if self.is_session_locked() {
            // Suppress all layer-shell & popup focus while locked; route keyboard strictly to
            // the focused output's lock surface (or `None` when missing / `LockedClientDied`).
            self.focus_arbiter.popup_grab_surface = None;
            self.focus_arbiter.exclusive_layer_surface = None;
            self.focus_arbiter.on_demand_layer_surface = None;
            self.focus_arbiter.session_lock_surface = self
                .core
                .focused_monitor
                .and_then(|mid| self.outputs.get(&mid))
                .and_then(|output| self.lock_surface_for_output(output))
                .map(|ls| ls.wl_surface().clone());
            self.focus_arbiter
                .session_lock_surface
                .clone()
                .map(KeyboardFocusTarget::Wayland)
        } else {
            self.focus_arbiter.session_lock_surface = None;
            if let Some(ref popup_surface) = self.focus_arbiter.popup_grab_surface {
                let still_valid = popup_surface.alive()
                    && self
                        .popups
                        .find_popup(popup_surface)
                        .and_then(|popup| desktop::find_popup_root_surface(&popup).ok())
                        .is_some_and(|root| self.is_surface_visible(&root));
                if !still_valid {
                    self.focus_arbiter.popup_grab_surface = None;
                }
            }
            self.sync_layer_focus_arbiter();

            let core_focused_target = self
                .core
                .derived_focused_window()
                .and_then(|wid| self.mapped_windows.get(&wid))
                .map(|window| match window {
                    ManagedWindow::Wayland(toplevel) => {
                        KeyboardFocusTarget::Wayland(toplevel.wl_surface().clone())
                    }
                    ManagedWindow::X11(x11) => KeyboardFocusTarget::X11(x11.clone()),
                });

            self.focus_arbiter.resolve(core_focused_target)
        };

        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };

        if keyboard.current_focus() != target {
            debug!(
                "keyboard focus changed to {:?}",
                target
                    .as_ref()
                    .and_then(KeyboardFocusTarget::wl_surface)
                    .map(|s| s.id())
            );
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }

        pointer_constraints::sync_pointer_constraint(self);
    }

    /// Notify `ext_idle_notifier_v1` listeners that user input activity occurred on the seat.
    pub fn notify_idle_activity(&mut self) {
        self.idle_notifier_state.notify_activity(&self.seat);
    }

    /// Return `true` if `surface` (or its root surface, for subsurfaces) is currently alive and
    /// visible on an active output.
    #[must_use]
    pub fn is_surface_visible(&self, surface: &WlSurface) -> bool {
        if !surface.is_alive() {
            return false;
        }
        let root = root_surface_of(surface);
        if !root.is_alive() {
            return false;
        }

        if self.is_session_locked() {
            return self.monitor_for_lock_surface(&root).is_some();
        }

        if let Some(&wid) = self.surface_to_window.get(&root.id()) {
            let Some(win) = self.core.windows.get(wid) else {
                return false;
            };
            let Some(mid) = self.core.monitor_for_workspace(win.workspace) else {
                return false;
            };
            let Some(layout) = compute_layout(&self.core, mid) else {
                return false;
            };
            if let Some((fs_wid, _)) = layout.fullscreen {
                return wid == fs_wid
                    || layout
                        .floating
                        .iter()
                        .any(|f| f.window_id == wid && f.above_fullscreen);
            }
            if let Some((monocle_wid, _)) = layout.monocle_window {
                return wid == monocle_wid || layout.floating.iter().any(|f| f.window_id == wid);
            }
            return layout
                .leaves
                .iter()
                .any(|leaf| leaf.content == LeafContent::Window(wid))
                || layout.floating.iter().any(|f| f.window_id == wid);
        }

        if self
            .override_redirect_windows
            .iter()
            .any(|x11| x11.alive() && x11.is_mapped() && x11.wl_surface().as_ref() == Some(&root))
        {
            return true;
        }

        self.outputs.values().any(|output| {
            let map = desktop::layer_map_for_output(output);
            map.layers().any(|layer| layer.wl_surface() == &root)
        })
    }

    /// Reconcile `ext_idle_notifier_v1` inhibition state against live, visible inhibiting surfaces.
    pub fn update_idle_inhibit_state(&mut self) {
        self.idle_inhibiting_surfaces.retain(Resource::is_alive);
        let inhibited = self
            .idle_inhibiting_surfaces
            .iter()
            .any(|s| self.is_surface_visible(s));
        self.idle_notifier_state.set_is_inhibited(inhibited);
    }

    /// Keep `focus_arbiter.exclusive_layer_surface` (highest `Overlay` → `Top` layer surface
    /// with `KeyboardInteractivity::Exclusive` on the focused monitor) and
    /// `focus_arbiter.on_demand_layer_surface` valid against current `LayerMap` state.
    fn sync_layer_focus_arbiter(&mut self) {
        let exclusive = self
            .core
            .focused_monitor
            .and_then(|mid| self.outputs.get(&mid))
            .and_then(|output| {
                let map = desktop::layer_map_for_output(output);
                for layer_kind in [WlrLayer::Overlay, WlrLayer::Top] {
                    for layer in map.layers_on(layer_kind).rev() {
                        if layer.wl_surface().alive()
                            && layer.cached_state().keyboard_interactivity
                                == KeyboardInteractivity::Exclusive
                        {
                            return Some(layer.wl_surface().clone());
                        }
                    }
                }
                None
            });
        self.focus_arbiter.exclusive_layer_surface = exclusive;

        if let Some(ref on_demand) = self.focus_arbiter.on_demand_layer_surface {
            let still_valid = on_demand.alive()
                && self.outputs.values().any(|output| {
                    let map = desktop::layer_map_for_output(output);
                    map.layers().any(|layer| {
                        layer.wl_surface() == on_demand
                            && layer.cached_state().keyboard_interactivity
                                == KeyboardInteractivity::OnDemand
                    })
                });
            if !still_valid {
                self.focus_arbiter.on_demand_layer_surface = None;
            }
        }
    }

    /// Look up the full monitor geometry and window/layer content rect (in global logical coords)
    /// for a managed toplevel or layer surface, used to constrain `xdg_popup` positioners against
    /// the full monitor `geometry` rather than the parent's tiled slot.
    #[must_use]
    pub fn monitor_and_window_rect_for_surface(&self, surface: &WlSurface) -> Option<(Rect, Rect)> {
        if let Some(&win_id) = self.surface_to_window.get(&surface.id()) {
            let win = self.core.windows.get(win_id)?;
            let mid = self.core.monitor_for_workspace(win.workspace)?;
            let monitor = self.core.monitors.get(mid)?;
            let layout = compute_layout(&self.core, mid)?;

            if let Some((fs_wid, fs_rect)) = layout.fullscreen
                && fs_wid == win_id
            {
                return Some((monitor.geometry, fs_rect));
            }
            if let Some((monocle_wid, monocle_rect)) = layout.monocle_window
                && monocle_wid == win_id
            {
                return Some((monitor.geometry, monocle_rect));
            }
            for fl in &layout.floating {
                if fl.window_id == win_id {
                    return Some((monitor.geometry, fl.content_rect));
                }
            }
            for leaf in &layout.leaves {
                if leaf.content == LeafContent::Window(win_id) {
                    return Some((monitor.geometry, leaf.content_rect));
                }
            }
            return Some((monitor.geometry, monitor.workarea));
        }

        for (&mid, output) in &self.outputs {
            let map = desktop::layer_map_for_output(output);
            if let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                && let Some(geo) = map.layer_geometry(layer)
                && let Some(monitor) = self.core.monitors.get(mid)
            {
                let layer_rect = Rect::new(
                    monitor.geometry.x + geo.loc.x,
                    monitor.geometry.y + geo.loc.y,
                    geo.size.w.max(1),
                    geo.size.h.max(1),
                );
                return Some((monitor.geometry, layer_rect));
            }
        }

        None
    }

    /// Export workspace layout(s) as a [`LayoutTemplate`], optionally enriching
    /// each window with its client's `/proc/<pid>/cmdline` and `/proc/<pid>/cwd` via
    /// `SO_PEERCRED` (`Client::get_credentials`).
    pub fn handle_layout_save(
        &self,
        workspace: Option<&str>,
        all: bool,
        with_apps: bool,
    ) -> Result<LayoutTemplate, String> {
        if all && workspace.is_some() {
            return Err("cannot specify both --workspace and --all".to_string());
        }

        let target_ws: Option<String> = if all {
            None
        } else if let Some(name) = workspace {
            Some(name.to_string())
        } else {
            let active_id = self.core.active_or_fallback_workspace();
            self.core
                .workspaces
                .get(active_id)
                .map(|ws| ws.name.clone())
        };

        let mapped = &self.mapped_windows;
        let dh = &self.display_handle;
        self.core
            .export_layout_with(target_ws.as_deref(), |wid| {
                if with_apps {
                    resolve_window_spawn_info(mapped, dh, wid)
                } else {
                    (None, None)
                }
            })
            .map_err(|err| err.to_string())
    }

    /// Restore a [`LayoutTemplate`] into target workspace(s), execute resulting
    /// compositor effects, and optionally spawn recorded applications.
    pub fn handle_layout_restore(
        &mut self,
        template: &LayoutTemplate,
        workspace: Option<&str>,
        spawn: bool,
        replace: bool,
    ) -> Result<(), String> {
        let plan = self
            .core
            .restore_layout(template, workspace, replace)
            .map_err(|err| err.to_string())?;
        self.execute_effects(plan.effects);

        if spawn {
            for entry in &plan.spawns {
                if let Err(err) =
                    input::spawn_command_in_dir(self, &entry.cmdline, entry.cwd.as_deref())
                {
                    warn!("layout restore spawn skipped: {err}");
                }
            }
        }

        Ok(())
    }
}

/// Resolve `(cmdline, cwd)` for a mapped Wayland or X11 window via [`ManagedWindow::client_pid`]
/// and `/proc/<pid>/{cmdline,cwd}`, gracefully returning `(None, None)` on any error.
fn resolve_window_spawn_info(
    mapped_windows: &HashMap<WindowId, ManagedWindow>,
    display_handle: &DisplayHandle,
    window_id: WindowId,
) -> (Option<Vec<String>>, Option<String>) {
    let Some(window) = mapped_windows.get(&window_id) else {
        return (None, None);
    };
    let Some(pid) = window.client_pid(display_handle) else {
        return (None, None);
    };
    read_proc_spawn_info(pid)
}

fn read_proc_spawn_info(pid: i32) -> (Option<Vec<String>>, Option<String>) {
    let cmdline = fs::read(format!("/proc/{pid}/cmdline"))
        .ok()
        .and_then(|bytes| parse_proc_cmdline(&bytes));
    let cwd = fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()
        .map(|path| path.to_string_lossy().into_owned());
    (cmdline, cwd)
}

fn parse_proc_cmdline(bytes: &[u8]) -> Option<Vec<String>> {
    if bytes.is_empty() {
        return None;
    }
    let trimmed = bytes.strip_suffix(b"\0").unwrap_or(bytes);
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<String> = trimmed
        .split(|&b| b == 0)
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect();
    if parts.is_empty() || parts[0].is_empty() {
        None
    } else {
        Some(parts)
    }
}

/// Convert a Smithay `LayerMap`'s output-local `non_exclusive_zone()` into global logical
/// `workarea` coordinates clamped inside `monitor_geometry`.
fn compute_workarea_from_layer_map(map: &LayerMap, monitor_geometry: Rect) -> Rect {
    if map.layers().next().is_none() {
        return monitor_geometry;
    }
    let zone = map.non_exclusive_zone();
    let x = (monitor_geometry.x + zone.loc.x).clamp(monitor_geometry.x, monitor_geometry.right());
    let y = (monitor_geometry.y + zone.loc.y).clamp(monitor_geometry.y, monitor_geometry.bottom());
    let right = (monitor_geometry.x + zone.loc.x + zone.size.w).clamp(x, monitor_geometry.right());
    let bottom =
        (monitor_geometry.y + zone.loc.y + zone.size.h).clamp(y, monitor_geometry.bottom());
    Rect::new(x, y, (right - x).max(1), (bottom - y).max(1))
}

/// Walk up subsurface parents to find the root `WlSurface`.
#[must_use]
pub fn root_surface_of(surface: &WlSurface) -> WlSurface {
    let mut cur = surface.clone();
    while let Some(parent) = compositor::get_parent(&cur) {
        cur = parent;
    }
    cur
}
