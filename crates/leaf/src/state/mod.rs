//! Top-level Smithay compositor state (`LeafState`), protocol registries,
//! output management, effect execution, and shell-level focus arbitration.

mod effects;
mod focus;
mod layout_io;
mod outputs;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::ptr;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use calloop::ping::{self, Ping};
use calloop::signals::{Signal, Signals};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{LoopHandle, RegistrationToken};
use leaf_config::{Config, Modifier};
use leaf_core::{
    CoreAction, CoreEvent, LayoutMode, MonitorId, Rect, State, WindowId, WorkspaceId,
    WorkspaceLayout, compute_layout,
};
use leaf_ipc::{InputDeviceSnapshot, IpcEvent};
use smithay::backend::allocator::Format;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::input::{ButtonState, InputTime};
use smithay::desktop::{LayerSurface as DesktopLayerSurface, PopupManager};
use smithay::input::keyboard::LedState;
use smithay::input::pointer::{ButtonEvent, CursorImageStatus, MotionEvent};
use smithay::input::{Seat, SeatState};
use smithay::output::Output;
use smithay::reexports::drm::control::{connector, crtc};
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager;
use smithay::reexports::wayland_server::backend::{
    ClientData, ClientId, DisconnectReason, GlobalId, ObjectId,
};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::{Clock, Logical, Monotonic, Point, SERIAL_COUNTER, Serial, Size, Transform};
use smithay::wayland::alpha_modifier::AlphaModifierState;
use smithay::wayland::commit_timing::CommitTimingManagerState;
use smithay::wayland::compositor::{CompositorClientState, CompositorState};
use smithay::wayland::content_type::ContentTypeState;
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufGlobal, DmabufState, ImportNotifier};
use smithay::wayland::drm_lease::DrmLease;
use smithay::wayland::drm_syncobj::{self, DrmSyncobjState};
use smithay::wayland::fifo::FifoManagerState;
use smithay::wayland::foreign_toplevel_list::ForeignToplevelListState;
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::idle_notify::IdleNotifierState;
use smithay::wayland::image_capture_source::{
    ImageCaptureSourceState, OutputCaptureSourceState, ToplevelCaptureSourceState,
};
use smithay::wayland::image_copy_capture::ImageCopyCaptureState;
use smithay::wayland::input_method::{
    InputMethodManagerState, InputMethodSeat, PopupSurface as ImePopupSurface,
};
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
};
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::pointer_warp::PointerWarpManager;
use smithay::wayland::presentation::PresentationState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::security_context::{SecurityContext, SecurityContextState};
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::ext_data_control::DataControlState as ExtDataControlState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::DataControlState;
use smithay::wayland::session_lock::{LockSurface, SessionLockManagerState};
use smithay::wayland::shell::kde::decoration::KdeDecorationState;
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer as WlrLayer, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::dialog::XdgDialogState;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgShellState};
use smithay::wayland::shm::ShmState;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::tablet_manager::TabletManagerState;
use smithay::wayland::text_input::TextInputManagerState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState;
use smithay::wayland::virtual_pointer::VirtualPointerManagerState;
use smithay::wayland::xdg_activation::{XdgActivationState, XdgActivationToken};
use smithay::wayland::xdg_foreign::XdgForeignState;
use smithay::wayland::xdg_toplevel_tag::XdgToplevelTagManager;
use smithay::wayland::xwayland_shell::XWaylandShellState;
use smithay::xwayland::{X11Surface, X11Wm};
use tracing::{debug, info, warn};

use crate::backend::output_config::RuntimeOutputOverride;
use crate::backend::udev::drm::DrmManager;
use crate::config_reload::ConfigSource;
use crate::dbus::{DbusBridge, DbusEvent, LidStateReason, LocaleXkbDefaults, login1};
use crate::handlers::drm_lease::DrmLeaseNodeEntry;
use crate::handlers::export_dmabuf::{ExportDmabufManagerState, PendingExportDmabuf};
use crate::handlers::ext_workspace::ExtWorkspaceManagerState;
use crate::handlers::foreign_toplevel::WlrForeignToplevelManagerState;
use crate::handlers::gamma_control::GammaControlManagerState;
use crate::handlers::image_capture::{self, ImageCaptureManagerState};
use crate::handlers::output_management::{OutputManagementState, PendingOutputConfig};
use crate::handlers::output_power::OutputPowerManagerState;
use crate::handlers::pointer_constraints;
use crate::handlers::screencopy::{PendingScreencopy, ScreencopyManagerState};
use crate::handlers::tearing::TearingControlManagerState;
use crate::handlers::toplevel_drag::{self, ToplevelDragManagerState};
use crate::handlers::virtual_input::{VirtualKeyboardState, VirtualPointerState};
use crate::handlers::xdg_shell;
use crate::handlers::xwayland::{self, XWaylandStatus};
use crate::input;
use crate::input::gestures::GestureState;
use crate::input::keybinds::{self, KeybindEngine};
use crate::input::pointer::{self, ActivePointerGrab, PointerGrab, PointerState};
use crate::input::tablet;
use crate::ipc::{self, IpcServer};
use crate::metrics::PerfMetrics;
use crate::render::{self, SolidElementCache, geometry};

pub use self::focus::{
    GrabbedPopup, KeyboardFocusTarget, PointerFocusTarget, ShellFocusArbiter, root_surface_of,
};
pub use self::outputs::VirtualOutputRecord;

/// Active drag-and-drop icon surface and accumulated `wl_surface.offset` delta.
#[derive(Debug, Clone)]
pub struct DndIcon {
    pub surface: WlSurface,
    pub offset: Point<i32, Logical>,
}

/// Maximum number of recent client input serials retained for `xdg_popup.grab` validation.
const MAX_RECENT_INPUT_SERIALS: usize = 16;

/// Per-client Wayland state attached to every connected `wayland_server::Client`.
#[derive(Debug, Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    pub security_context: Option<SecurityContext>,
    disconnect_ping: Mutex<Option<Ping>>,
}

impl ClientState {
    /// Create a [`ClientState`] tagged with a `wp_security_context_v1` [`SecurityContext`].
    #[must_use]
    pub fn with_security_context(context: SecurityContext) -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            security_context: Some(context),
            disconnect_ping: Mutex::new(None),
        }
    }

    /// Returns `true` when this client connected through a `wp_security_context_v1` sandboxed
    /// listener socket.
    #[must_use]
    pub const fn is_sandboxed(&self) -> bool {
        self.security_context.is_some()
    }

    /// Returns `true` when `client` is tagged with a `wp_security_context_v1` [`SecurityContext`].
    #[must_use]
    pub fn is_client_sandboxed(client: &Client) -> bool {
        client.get_data::<Self>().is_some_and(Self::is_sandboxed)
    }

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

/// Queued `xdg_activation_v1.activate` request received before a surface's Stage-1 empty commit
/// (or deferred until Stage-2 first buffer commit).
#[derive(Debug, Clone)]
pub struct PendingSurfaceActivation {
    pub surface: WlSurface,
    /// Originating workspace bound to a compositor-minted startup notification token.
    pub startup_workspace: Option<WorkspaceId>,
    /// Verified client-to-client activation that should switch workspace and focus once mapped.
    pub focus_on_map: bool,
    /// Unverified client activation that should mark the window urgent once mapped.
    pub mark_urgent: bool,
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

    /// Return committed `(min_size, max_size)` client content hints in logical pixels
    /// (`0` in an axis means unconstrained), shared across Wayland `xdg_toplevel` and
    /// XWayland `WM_NORMAL_HINTS` (with `_GTK_FRAME_EXTENTS` stripped).
    #[must_use]
    pub fn size_hints(&self) -> (Size<i32, Logical>, Size<i32, Logical>) {
        match self {
            Self::Wayland(toplevel) => xdg_shell::toplevel_size_hints(toplevel),
            Self::X11(x11) => {
                let extents = x11.frame_extents();
                let min_size = x11.min_size().map_or(Size::from((0, 0)), |s| {
                    xwayland::x11_size_hint_from_outer(
                        Size::from((s.w.max(0), s.h.max(0))),
                        extents,
                    )
                });
                let max_size = x11.max_size().map_or(Size::from((0, 0)), |s| {
                    xwayland::x11_size_hint_from_outer(
                        Size::from((s.w.max(0), s.h.max(0))),
                        extents,
                    )
                });
                (min_size, max_size)
            }
        }
    }

    /// Return the logical top-left content offset inside the root `wl_surface` buffer:
    /// `xdg_surface.window_geometry.loc` for Wayland toplevels, or `_GTK_FRAME_EXTENTS`
    /// `(left, top)` for XWayland windows.
    #[must_use]
    pub fn geometry_loc(&self) -> Point<i32, Logical> {
        match self {
            Self::Wayland(toplevel) => render::window_geometry_loc(toplevel.wl_surface()),
            Self::X11(x11) => xwayland::x11_frame_extents_offset(x11.frame_extents()),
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
    /// Optional target `wl_output` requested alongside `initial_fullscreen` (cleared on
    /// `unset_fullscreen`).
    pub initial_fullscreen_output: Option<WlOutput>,
}

/// Queued window configure parameters held during interactive resize coalescing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingConfigure {
    pub rect: Rect,
    pub tiled: bool,
    pub fullscreen: bool,
    pub activated: bool,
}

/// Cached metadata for a mapped `wlr-layer-shell` surface, enabling O(1) commit lookup
/// and dirty-gated focus re-evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerSurfaceMeta {
    pub monitor_id: MonitorId,
    pub keyboard_interactivity: KeyboardInteractivity,
    pub layer: WlrLayer,
    pub has_committed_buffer: bool,
}

#[derive(Debug, Default)]
struct LayoutCache {
    generation: u64,
    layouts: HashMap<MonitorId, Rc<WorkspaceLayout>>,
}

/// Main Smithay compositor state bridging Wayland protocols and pure `leaf-core`.
pub struct LeafState {
    pub core: State,
    pub config: Config,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, Self>,
    layout_cache: RefCell<LayoutCache>,

    // Smithay protocol states
    pub compositor_state: CompositorState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<Self>,
    pub seat: Seat<Self>,
    pub output_manager_state: OutputManagerState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: XdgDecorationState,
    pub kde_decoration_state: KdeDecorationState,
    pub xdg_dialog_state: XdgDialogState,
    pub xdg_foreign_state: XdgForeignState,
    pub xdg_toplevel_tag_manager: XdgToplevelTagManager,
    pub layer_shell_state: WlrLayerShellState,
    pub session_lock_manager_state: SessionLockManagerState,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub data_control_state: DataControlState,
    pub ext_data_control_state: ExtDataControlState,
    pub security_context_state: SecurityContextState,
    pub single_pixel_buffer_state: SinglePixelBufferState,
    pub alpha_modifier_state: AlphaModifierState,
    pub xdg_activation_state: XdgActivationState,
    /// `xdg_activation_v1` tokens that passed serial or focused-client verification (eligible to
    /// steal focus); unverified tokens trigger urgency instead.
    pub verified_activation_tokens: HashSet<XdgActivationToken>,
    /// Compositor-minted startup notification tokens (`XDG_ACTIVATION_TOKEN`) bound to their
    /// originating [`WorkspaceId`].
    pub startup_activation_tokens: HashMap<XdgActivationToken, WorkspaceId>,
    /// Queued `xdg_activation_v1.activate` requests arriving before a surface's Stage-1 empty
    /// commit (or deferred until Stage-2 first buffer commit).
    pub pending_surface_activations: HashMap<ObjectId, PendingSurfaceActivation>,
    pub idle_inhibit_manager_state: IdleInhibitManagerState,
    pub idle_notifier_state: IdleNotifierState<Self>,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    pub active_shortcuts_inhibitor: Option<KeyboardShortcutsInhibitor>,
    pub foreign_toplevel_list_state: ForeignToplevelListState,
    pub wlr_foreign_toplevel_state: WlrForeignToplevelManagerState,
    pub screencopy_manager_state: ScreencopyManagerState,
    pub image_capture_source_state: ImageCaptureSourceState,
    pub output_capture_source_state: OutputCaptureSourceState,
    pub toplevel_capture_source_state: ToplevelCaptureSourceState,
    pub image_copy_capture_state: ImageCopyCaptureState,
    pub image_capture_manager_state: ImageCaptureManagerState,
    pub export_dmabuf_manager_state: ExportDmabufManagerState,
    pub ext_workspace_state: ExtWorkspaceManagerState,
    pub output_management_state: OutputManagementState,
    pub output_power_manager_state: OutputPowerManagerState,
    pub gamma_control_state: GammaControlManagerState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    pub drm_syncobj_state: Option<DrmSyncobjState>,
    /// Per-DRM-node `wp_drm_lease_v1` global, advertised connectors, and active VR/HMD leases.
    pub drm_lease_nodes: HashMap<DrmNode, DrmLeaseNodeEntry>,
    /// `true` while the bare-metal `libseat`/DRM session is paused (VT switched away).
    pub drm_session_paused: bool,
    /// Set when `org.freedesktop.login1` reports `PrepareForSleep(false)` so the `udev` backend
    /// can perform full DRM surface/buffer/VBlank/connector/gamma-LUT recovery even when systemd
    /// resumes directly onto `leaf`'s active VT without a `libseat` pause/activate cycle.
    pub pending_system_resume: bool,
    /// Shared reference to the live `udev` [`DrmManager`] so `DrmLeaseHandler::lease_request`
    /// and `SessionLockHandler::unlock` can inspect DRM devices synchronously without holding a
    /// borrow across `display.dispatch_clients`.
    pub drm_lease_backend: Option<Rc<RefCell<DrmManager>>>,
    pub fractional_scale_manager_state: FractionalScaleManagerState,
    pub viewporter_state: ViewporterState,
    pub cursor_shape_manager_state: CursorShapeManagerState,
    pub pointer_constraints_state: PointerConstraintsState,
    pub pointer_gestures_state: PointerGesturesState,
    pub pointer_warp_manager: PointerWarpManager,
    pub relative_pointer_manager_state: RelativePointerManagerState,
    pub clock: Clock<Monotonic>,
    pub presentation_state: PresentationState,
    pub fifo_manager_state: FifoManagerState,
    pub commit_timing_manager_state: CommitTimingManagerState,
    /// Fast-path flag indicating whether any surface may have a pending `wp_commit_timing_v1`
    /// deadline. Armed inside `CompositorHandler::new_surface`'s pre-commit hook before Smithay's
    /// `CommitTimingManagerState` blocks `commit()`, and cleared when `next_commit_timer_deadline`
    /// scans all tracked surface trees and finds no pending deadlines.
    pub has_pending_commit_timers: Cell<bool>,
    pub tearing_control_manager_state: TearingControlManagerState,
    pub content_type_state: ContentTypeState,
    pub toplevel_drag_state: ToplevelDragManagerState,
    pub xwayland_shell_state: XWaylandShellState,
    pub text_input_manager_state: TextInputManagerState,
    pub input_method_manager_state: InputMethodManagerState,
    pub virtual_keyboard_manager_state: VirtualKeyboardManagerState,
    pub virtual_pointer_manager_state: VirtualPointerManagerState,
    pub tablet_manager_state: TabletManagerState,
    pub popups: PopupManager,
    /// Active tracked `xdg_popup` surface IDs for O(1) popup short-circuiting.
    pub tracked_popups: HashSet<ObjectId>,
    /// Active `zwp_input_popup_surface_v2` IME candidate popups.
    pub ime_popups: Vec<ImePopupSurface>,

    // XWayland runtime state
    pub xwm: Option<X11Wm>,
    pub xwayland_display: Option<u32>,
    pub xwayland_client: Option<Client>,
    pub xwayland_enabled: bool,
    pub xwayland_status: XWaylandStatus,
    pub xwayland_respawn_attempts: u32,
    pub xwayland_effective_scale: f64,
    pub xwayland_primary_output: Option<String>,
    pub xwayland_xrdb_tx: Option<Sender<xwayland::X11ResourceManagerUpdate>>,
    pub override_redirect_windows: Vec<X11Surface>,
    /// Last-known global logical bounding rect per X11 override-redirect window ID (`xid`),
    /// used to scope move/resize/unmap redraws to affected monitors (including vacated ones).
    pub override_redirect_rects: HashMap<u32, Rect>,
    /// Cached last-synced bottom-to-top X11 window stacking order (`X11Surface::window_id()`),
    /// used to skip redundant `X11Wm::update_stacking_order_upwards` roundtrips.
    pub last_x11_stacking_order: Vec<u32>,

    // Idle inhibition & queued capture frames
    pub idle_inhibiting_surfaces: HashMap<ObjectId, (WlSurface, usize)>,
    pub pending_screencopies: Vec<PendingScreencopy>,
    pub pending_export_dmabufs: Vec<PendingExportDmabuf>,

    // Top-level session lock state (`ext-session-lock-v1`)
    pub session_lock: SessionLockState,
    pub session_lock_ping: Ping,

    // Window & surface tracking
    pub pending_toplevels: HashMap<ObjectId, PendingToplevel>,
    pub mapped_windows: HashMap<WindowId, ManagedWindow>,
    pub surface_to_window: HashMap<ObjectId, WindowId>,
    pub x11_window_to_window: HashMap<u32, WindowId>,
    /// O(1) index from mapped `wlr-layer-shell` root `wl_surface` ID to its host monitor & state.
    pub layer_surface_to_monitor: HashMap<ObjectId, LayerSurfaceMeta>,
    /// `wlr-layer-shell` surfaces unmapped via a null-buffer commit (`BufferCommit::Removed`),
    /// retained so a subsequent non-null commit can re-map them cleanly on their host output.
    pub unmapped_layer_surfaces: HashMap<ObjectId, (MonitorId, DesktopLayerSurface)>,
    /// Last synced `(host_monitor, scale_bits, transform)` per window to skip redundant
    /// `sync_surface_output`.
    pub window_synced_output: HashMap<WindowId, (Option<MonitorId>, u64, Transform)>,
    /// Cached last-sent `xdg_toplevel::State::Suspended` state per Wayland window (v6+) to
    /// avoid emitting redundant `xdg_surface.configure` events when visibility is unchanged.
    pub window_suspended_state: HashMap<WindowId, bool>,

    // Output registry (`MonitorId <-> Output`)
    pub outputs: HashMap<MonitorId, Output>,
    pub output_globals: HashMap<MonitorId, GlobalId>,
    /// Runtime virtual outputs created via `leafctl output create`, keyed by output name.
    /// Entries persist across temporary disable/enable (`wlr-randr --off`, `output-disable`,
    /// `output-virtual ... { enabled #false }`) until explicitly destroyed.
    pub virtual_outputs: BTreeMap<String, VirtualOutputRecord>,
    pub output_enabled_overrides: HashMap<String, bool>,
    pub wlr_output_overrides: HashMap<String, RuntimeOutputOverride>,
    /// Runtime `leafctl output mirror` overrides (`output_name -> Some(source)` or `None` for off).
    pub output_mirror_overrides: HashMap<String, Option<String>>,
    /// Currently active output mirrors (`mirror_output_name -> source_output_name`),
    /// kept out of `leaf-core`'s `Monitor` table to preserve the monitor-to-workspace bijection.
    pub active_mirrors: HashMap<String, String>,
    /// Per-output DPMS power mode (`true` = On, `false` = Off; absent defaults to `true`).
    pub output_power_modes: HashMap<String, bool>,
    /// Queued `zwlr_output_configuration_v1` requests handled by the `udev` DRM backend.
    pub pending_output_configs: Vec<PendingOutputConfig>,

    // Input, keybinding modes, pointer & gesture tracking
    pub keybinds: KeybindEngine,
    pub virtual_keyboard: VirtualKeyboardState,
    pub virtual_pointer: VirtualPointerState,
    pub pointer: PointerState,
    pub gestures: GestureState,
    /// Attached `libinput` input devices reported by `leafctl query inputs`.
    pub input_devices: Vec<InputDeviceSnapshot>,
    /// Bounded ring of recent `(client_id, serial)` pairs delivered via pointer button or
    /// forwarded keyboard events, used to validate `xdg_popup.grab` serials.
    pub recent_input_serials: VecDeque<(ClientId, Serial)>,

    // Interactive resize configure-coalescing (at most one pending configure in flight per window)
    pub interactive_resize_active: bool,
    pub in_flight_configures: HashMap<WindowId, Serial>,
    pub coalesced_configures: HashMap<WindowId, PendingConfigure>,
    /// Latest sent `xdg_toplevel` configure serial not yet acknowledged by the client.
    pub unacked_configure_serial: HashMap<WindowId, Serial>,

    // Shell focus arbitration & runtime bookkeeping
    pub focus_arbiter: ShellFocusArbiter,
    pub last_ext_workspace_focus: Option<WorkspaceId>,
    pub cursor_status: CursorImageStatus,
    pub client_cursor_status: CursorImageStatus,
    /// Compositor-level cursor auto-hide state (independent of client-requested `cursor_status`).
    pub cursor_auto_hidden: bool,
    /// Active `calloop` inactivity timer token for `cursor.hide_after_inactive_ms`.
    pub cursor_inactivity_timer: Option<RegistrationToken>,
    /// Timestamp of the most recent pointer motion, button, or scroll event, used to reschedule
    /// `cursor_inactivity_timer` in-place via `TimeoutAction::ToDuration` without per-event churn.
    pub last_pointer_activity: Instant,
    pub dnd_icon: Option<DndIcon>,
    /// `true` while a pointer `DnDGrab` is actively installed on the seat (distinguishing DnD
    /// from a client's implicit `ClickGrab` for `wp_pointer_warp_v1` and `xdg_toplevel_drag_v1`).
    pub dnd_grab_active: bool,
    pub solid_elements: SolidElementCache,
    pub redraw_requested: HashSet<MonitorId>,
    pub perf_metrics: PerfMetrics,
    /// Monotonic counter bumped whenever surface/GPU feedback topology changes (new surfaces,
    /// layer/popup maps, dmabuf feedback refreshes) so steady-state frames skip redundant
    /// per-frame `send_output_dmabuf_feedback` surface-tree traversals.
    pub surface_topology_generation: u64,
    /// Latched to `true` once any Wayland surface commits a non-`None` `wp_content_type_v1`
    /// hint, allowing `OutputScanoutState::from_layout` to skip per-frame subsurface walks when
    /// no client uses `wp_content_type_v1`.
    pub has_content_type_surfaces: bool,
    pub ipc_events: Vec<IpcEvent>,
    pub ipc_server: Option<IpcServer>,
    pub wayland_display: Option<String>,
    pub leaf_socket: Option<String>,
    pub config_source: Option<ConfigSource>,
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
    /// Cached per-device `map-to-output` mapping for `libinput` touch devices, keyed by
    /// `device.sysname()` (matching Smithay's `Device::id()`). Stores `Some(output)` when mapped
    /// and `None` as a negative cache entry when unmapped so `TouchMotion` avoids re-evaluating
    /// device rules. Populated by `LibinputDeviceTracker` on `DeviceAdded` and refreshed on live
    /// config reload.
    pub touch_output_map: HashMap<String, Option<String>>,
    /// Physical active area `(width_mm, height_mm)` for attached `libinput` graphics tablets,
    /// keyed by `device.sysname()` (matching Smithay's `Device::id()`). Used to preserve physical
    /// aspect ratio when mapping tablet coordinates onto an output.
    pub tablet_sizes: HashMap<String, (f64, f64)>,
    /// Current keyboard LED state (CapsLock / NumLock / ScrollLock) reported by
    /// `SeatHandler::led_state_changed`.
    pub current_led_state: LedState,
    /// Set whenever `current_led_state` changes and needs to be synced to attached hardware
    /// `libinput` keyboards.
    pub pending_led_sync: bool,
    /// Set whenever `cursor` config changes on reload and requires rebuilding `CursorThemeCache`.
    pub cursor_config_dirty: bool,
    /// Set to `true` by the bare-metal `udev` DRM backend so `zwlr_output_manager_v1` routes
    /// `test`/`apply` through `DrmManager` instead of mutating virtual outputs directly.
    pub udev_backend_active: bool,
    /// Set to `true` only by the bare-metal `udev` backend that owns the user's graphical session.
    /// Nested `winit` and headless instances leave this `false` so they never overwrite the host's
    /// D-Bus / `systemd --user` activation environment or start/stop `leaf-session.target`.
    pub manages_user_session: bool,
    /// Background D-Bus worker bridge (`systemd1`, `locale1`, `ScreenSaver`, `login1`, and future
    /// desktop integrations). Initialized to `None` in [`LeafState::new`] and only started in
    /// `backend::start_session_services()` when `manages_user_session` is `true`, keeping nested
    /// `winit` and headless tests isolated from the host D-Bus.
    pub dbus: Option<DbusBridge>,
    /// System-wide XKB defaults reported by `org.freedesktop.locale1` on startup (used as a
    /// fallback for unset `input.keyboard` fields in `config.kdl`).
    pub locale1_xkb: Option<LocaleXkbDefaults>,
    /// `true` while at least one active D-Bus `org.freedesktop.ScreenSaver` inhibit cookie is
    /// held by a connected client (folded into `update_idle_inhibit_state()` when unlocked).
    pub dbus_screensaver_inhibited: bool,
    /// Last known laptop lid state (`Some(true)` = closed, `Some(false)` = open, `None` = unknown),
    /// updated by live `libinput` `Switch::Lid` events and reconciled against
    /// `org.freedesktop.login1` on startup and post-suspend resume.
    pub last_known_lid_closed: Option<bool>,
    /// Spawned child processes tracked for non-blocking `SIGCHLD` zombie reaping on `calloop`.
    pub pending_children: Vec<Child>,
    pub running: bool,
}

impl LeafState {
    /// Create a new `LeafState` with all Phase 1 Wayland protocol globals registered.
    pub fn new(
        display_handle: DisplayHandle,
        loop_handle: LoopHandle<'static, Self>,
        config: Config,
    ) -> Result<Self, String> {
        let keybinds = KeybindEngine::new(&config.modes)?;
        let mut core = State::new(config.to_core_config());
        core.set_static_rules(config.static_window_rules());
        for ws in &config.workspaces {
            core.apply_event(CoreEvent::WorkspacePreferredOutputUpdated {
                name: ws.name.clone(),
                preferred_output: ws.output.clone(),
            });
        }

        let compositor_state = CompositorState::new_v6::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(
            &display_handle,
            vec![wl_shm::Format::Xbgr8888, wl_shm::Format::Abgr8888],
        );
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
        seat.add_touch();

        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new_with_capabilities::<Self>(
            &display_handle,
            [xdg_toplevel::WmCapabilities::Fullscreen],
        );
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&display_handle);
        let kde_decoration_state = KdeDecorationState::new::<Self>(
            &display_handle,
            org_kde_kwin_server_decoration_manager::Mode::Server,
        );
        let xdg_dialog_state = XdgDialogState::new::<Self>(&display_handle);
        let xdg_foreign_state = XdgForeignState::new::<Self>(&display_handle);
        let xdg_toplevel_tag_manager = XdgToplevelTagManager::new::<Self>(&display_handle);
        let layer_shell_state =
            WlrLayerShellState::new_with_filter::<Self, _>(&display_handle, |client| {
                !ClientState::is_client_sandboxed(client)
            });
        let session_lock_manager_state =
            SessionLockManagerState::new::<Self, _>(&display_handle, |client| {
                !ClientState::is_client_sandboxed(client)
            });
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&display_handle);
        let data_control_state = DataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            |client| !ClientState::is_client_sandboxed(client),
        );
        let ext_data_control_state = ExtDataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            |client| !ClientState::is_client_sandboxed(client),
        );
        let security_context_state =
            SecurityContextState::new::<Self, _>(&display_handle, |client| {
                !ClientState::is_client_sandboxed(client)
            });
        let single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(&display_handle);
        let alpha_modifier_state = AlphaModifierState::new::<Self>(&display_handle);
        let xdg_activation_state = XdgActivationState::new::<Self>(&display_handle);
        let idle_inhibit_manager_state = IdleInhibitManagerState::new::<Self>(&display_handle);
        let idle_notifier_state = IdleNotifierState::new(&display_handle, loop_handle.clone());
        let keyboard_shortcuts_inhibit_state =
            KeyboardShortcutsInhibitState::new::<Self>(&display_handle);
        let foreign_toplevel_list_state =
            ForeignToplevelListState::new_with_filter::<Self>(&display_handle, |client| {
                !ClientState::is_client_sandboxed(client)
            });
        let wlr_foreign_toplevel_state = WlrForeignToplevelManagerState::new(&display_handle);
        let screencopy_manager_state = ScreencopyManagerState::new(&display_handle);
        let image_capture_source_state = ImageCaptureSourceState::new();
        let output_capture_source_state =
            OutputCaptureSourceState::new_with_filter::<Self, _>(&display_handle, |client| {
                !ClientState::is_client_sandboxed(client)
            });
        let toplevel_capture_source_state =
            ToplevelCaptureSourceState::new_with_filter::<Self, _>(&display_handle, |client| {
                !ClientState::is_client_sandboxed(client)
            });
        let image_copy_capture_state =
            ImageCopyCaptureState::new_with_filter::<Self, _>(&display_handle, |client| {
                !ClientState::is_client_sandboxed(client)
            });
        let export_dmabuf_manager_state = ExportDmabufManagerState::new(&display_handle);
        let ext_workspace_state = ExtWorkspaceManagerState::new(&display_handle);
        let output_management_state = OutputManagementState::new(&display_handle);
        let output_power_manager_state = OutputPowerManagerState::new(&display_handle);
        let gamma_control_state = GammaControlManagerState::new(&display_handle);
        let dmabuf_state = DmabufState::new();
        let fractional_scale_manager_state =
            FractionalScaleManagerState::new::<Self>(&display_handle);
        let viewporter_state = ViewporterState::new::<Self>(&display_handle);
        let cursor_shape_manager_state = CursorShapeManagerState::new::<Self>(&display_handle);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&display_handle);
        let pointer_gestures_state = PointerGesturesState::new::<Self>(&display_handle);
        let pointer_warp_manager = PointerWarpManager::new::<Self>(&display_handle);
        let relative_pointer_manager_state =
            RelativePointerManagerState::new::<Self>(&display_handle);
        let clock = Clock::<Monotonic>::new();
        let presentation_state = PresentationState::new::<Self>(&display_handle, clock.id() as u32);
        let fifo_manager_state = FifoManagerState::new::<Self>(&display_handle);
        let commit_timing_manager_state = CommitTimingManagerState::new::<Self>(&display_handle);
        let tearing_control_manager_state = TearingControlManagerState::new(&display_handle);
        let content_type_state = ContentTypeState::new::<Self>(&display_handle);
        let toplevel_drag_state = ToplevelDragManagerState::new(&display_handle);
        let xwayland_shell_state = XWaylandShellState::new::<Self>(&display_handle);
        let text_input_manager_state = TextInputManagerState::new::<Self>(&display_handle);
        let input_method_manager_state =
            InputMethodManagerState::new::<Self, _>(&display_handle, |client| {
                !ClientState::is_client_sandboxed(client)
            });
        let virtual_keyboard_manager_state =
            VirtualKeyboardManagerState::new::<Self, _>(&display_handle, |client| {
                !ClientState::is_client_sandboxed(client)
            });
        let virtual_pointer_manager_state =
            VirtualPointerManagerState::new::<Self, _>(&display_handle, |client| {
                !ClientState::is_client_sandboxed(client)
            });
        let tablet_manager_state = TabletManagerState::new::<Self>(&display_handle);

        let (session_lock_ping, ping_source) =
            ping::make_ping().expect("failed to create session-lock disconnect ping");
        if let Err(err) = loop_handle.insert_source(ping_source, |(), &mut (), state| {
            state.reconcile_session_lock();
        }) {
            warn!("failed to register session-lock disconnect ping source: {err}");
        }

        match Signals::new(&[
            Signal::SIGCHLD,
            Signal::SIGTERM,
            Signal::SIGINT,
            Signal::SIGHUP,
        ]) {
            Ok(signals) => {
                if let Err(err) =
                    loop_handle.insert_source(signals, |event, (), state: &mut Self| {
                        match event.signal() {
                            Signal::SIGCHLD => state.reap_exited_children(),
                            sig @ (Signal::SIGTERM | Signal::SIGINT | Signal::SIGHUP) => {
                                info!("received {sig:?}, initiating clean shutdown");
                                state.running = false;
                            }
                            _ => {}
                        }
                    })
                {
                    warn!("failed to register process signal source: {err}");
                }
            }
            Err(err) => {
                warn!("failed to create process signal source: {err}");
            }
        }

        let mut state = Self {
            core,
            config,
            display_handle,
            loop_handle,
            layout_cache: RefCell::new(LayoutCache::default()),
            compositor_state,
            shm_state,
            seat_state,
            seat,
            output_manager_state,
            xdg_shell_state,
            xdg_decoration_state,
            kde_decoration_state,
            xdg_dialog_state,
            xdg_foreign_state,
            xdg_toplevel_tag_manager,
            layer_shell_state,
            session_lock_manager_state,
            data_device_state,
            primary_selection_state,
            data_control_state,
            ext_data_control_state,
            security_context_state,
            single_pixel_buffer_state,
            alpha_modifier_state,
            xdg_activation_state,
            verified_activation_tokens: HashSet::new(),
            startup_activation_tokens: HashMap::new(),
            pending_surface_activations: HashMap::new(),
            idle_inhibit_manager_state,
            idle_notifier_state,
            keyboard_shortcuts_inhibit_state,
            active_shortcuts_inhibitor: None,
            foreign_toplevel_list_state,
            wlr_foreign_toplevel_state,
            screencopy_manager_state,
            image_capture_source_state,
            output_capture_source_state,
            toplevel_capture_source_state,
            image_copy_capture_state,
            image_capture_manager_state: ImageCaptureManagerState::default(),
            export_dmabuf_manager_state,
            ext_workspace_state,
            output_management_state,
            output_power_manager_state,
            gamma_control_state,
            dmabuf_state,
            dmabuf_global: None,
            drm_syncobj_state: None,
            drm_lease_nodes: HashMap::new(),
            drm_session_paused: false,
            pending_system_resume: false,
            drm_lease_backend: None,
            fractional_scale_manager_state,
            viewporter_state,
            cursor_shape_manager_state,
            pointer_constraints_state,
            pointer_gestures_state,
            pointer_warp_manager,
            relative_pointer_manager_state,
            clock,
            presentation_state,
            fifo_manager_state,
            commit_timing_manager_state,
            has_pending_commit_timers: Cell::new(false),
            tearing_control_manager_state,
            content_type_state,
            toplevel_drag_state,
            xwayland_shell_state,
            text_input_manager_state,
            input_method_manager_state,
            virtual_keyboard_manager_state,
            virtual_pointer_manager_state,
            tablet_manager_state,
            popups: PopupManager::default(),
            tracked_popups: HashSet::new(),
            ime_popups: Vec::new(),
            xwm: None,
            xwayland_display: None,
            xwayland_client: None,
            xwayland_enabled: false,
            xwayland_status: XWaylandStatus::Stopped,
            xwayland_respawn_attempts: 0,
            xwayland_effective_scale: 1.0,
            xwayland_primary_output: None,
            xwayland_xrdb_tx: None,
            override_redirect_windows: Vec::new(),
            override_redirect_rects: HashMap::new(),
            last_x11_stacking_order: Vec::new(),
            idle_inhibiting_surfaces: HashMap::new(),
            pending_screencopies: Vec::new(),
            pending_export_dmabufs: Vec::new(),
            session_lock: SessionLockState::Unlocked,
            session_lock_ping,
            pending_toplevels: HashMap::new(),
            mapped_windows: HashMap::new(),
            surface_to_window: HashMap::new(),
            x11_window_to_window: HashMap::new(),
            layer_surface_to_monitor: HashMap::new(),
            unmapped_layer_surfaces: HashMap::new(),
            window_synced_output: HashMap::new(),
            window_suspended_state: HashMap::new(),
            outputs: HashMap::new(),
            output_globals: HashMap::new(),
            virtual_outputs: BTreeMap::new(),
            output_enabled_overrides: HashMap::new(),
            wlr_output_overrides: HashMap::new(),
            output_mirror_overrides: HashMap::new(),
            active_mirrors: HashMap::new(),
            output_power_modes: HashMap::new(),
            pending_output_configs: Vec::new(),
            keybinds,
            virtual_keyboard: VirtualKeyboardState::default(),
            virtual_pointer: VirtualPointerState::default(),
            pointer: PointerState::default(),
            gestures: GestureState::default(),
            input_devices: Vec::new(),
            recent_input_serials: VecDeque::with_capacity(MAX_RECENT_INPUT_SERIALS),
            interactive_resize_active: false,
            in_flight_configures: HashMap::new(),
            coalesced_configures: HashMap::new(),
            unacked_configure_serial: HashMap::new(),
            focus_arbiter: ShellFocusArbiter::default(),
            last_ext_workspace_focus: None,
            cursor_status: CursorImageStatus::default_named(),
            client_cursor_status: CursorImageStatus::default_named(),
            cursor_auto_hidden: false,
            cursor_inactivity_timer: None,
            last_pointer_activity: Instant::now(),
            dnd_icon: None,
            dnd_grab_active: false,
            solid_elements: SolidElementCache::default(),
            redraw_requested: HashSet::new(),
            perf_metrics: PerfMetrics::new(),
            surface_topology_generation: 0,
            has_content_type_surfaces: false,
            ipc_events: Vec::new(),
            ipc_server: None,
            wayland_display: None,
            leaf_socket: None,
            config_source: None,
            nested_mod: None,
            defer_dmabuf_import: false,
            pending_dmabuf_imports: Vec::new(),
            pending_vt_switch: None,
            output_config_dirty: false,
            output_power_dirty: false,
            input_config_dirty: false,
            touch_output_map: HashMap::new(),
            tablet_sizes: HashMap::new(),
            current_led_state: LedState::default(),
            pending_led_sync: false,
            cursor_config_dirty: false,
            udev_backend_active: false,
            manages_user_session: false,
            dbus: None,
            locale1_xkb: None,
            dbus_screensaver_inhibited: false,
            last_known_lid_closed: None,
            pending_children: Vec::new(),
            running: true,
        };
        state.arm_cursor_inactivity_timer();
        Ok(state)
    }

    /// Handle an asynchronous event delivered from the background D-Bus worker.
    pub fn handle_dbus_event(&mut self, event: DbusEvent) {
        match event {
            DbusEvent::Locale1Xkb(defaults) => {
                let old_effective = keybinds::effective_keyboard_config(
                    &self.config.input.keyboard,
                    self.locale1_xkb.as_ref(),
                );
                let new_effective = keybinds::effective_keyboard_config(
                    &self.config.input.keyboard,
                    Some(&defaults),
                );
                self.locale1_xkb = Some(defaults);
                if !keybinds::xkb_fields_equal(&old_effective, &new_effective)
                    && let Some(keyboard) = self.seat.get_keyboard()
                {
                    let xkb_cfg = keybinds::xkb_config_from_keyboard(&new_effective);
                    match keyboard.set_xkb_config(self, xkb_cfg) {
                        Ok(()) => {
                            self.virtual_keyboard.on_seat_keymap_reloaded();
                            keyboard.change_repeat_info(
                                self.config.input.keyboard.repeat_rate,
                                self.config.input.keyboard.repeat_delay,
                            );
                            keybinds::apply_numlock_state(
                                &keyboard,
                                self.config.input.keyboard.numlock,
                            );
                            info!(
                                "applied org.freedesktop.locale1 XKB fallback (layout={:?}, variant={:?}, model={:?}, options={:?})",
                                new_effective.xkb_layout,
                                new_effective.xkb_variant,
                                new_effective.xkb_model,
                                new_effective.xkb_options,
                            );
                        }
                        Err(err) => {
                            warn!("failed to apply org.freedesktop.locale1 XKB fallback: {err}");
                        }
                    }
                }
            }
            DbusEvent::ScreenSaverInhibited(inhibited) => {
                if self.dbus_screensaver_inhibited != inhibited {
                    debug!("D-Bus ScreenSaver idle inhibition changed: {inhibited}");
                    self.dbus_screensaver_inhibited = inhibited;
                    self.update_idle_inhibit_state();
                }
            }
            DbusEvent::Login1LidState { closed, reason } => {
                if let Some(dispatch_closed) = login1::reconcile_login1_lid_state(
                    &mut self.last_known_lid_closed,
                    closed,
                    reason,
                ) {
                    let source = match reason {
                        LidStateReason::Startup => "login1 startup",
                        LidStateReason::Resume => "login1 resume",
                    };
                    input::dispatch_lid_binding(self, dispatch_closed, source);
                } else {
                    debug!(
                        "login1 lid state (closed={closed}, reason={reason:?}) reconciled as no-op (last_known={:?})",
                        self.last_known_lid_closed
                    );
                }
            }
            DbusEvent::SystemResumed => {
                debug!(
                    "received org.freedesktop.login1 PrepareForSleep(false); scheduling DRM resume recovery"
                );
                self.pending_system_resume = true;
            }
        }
    }

    /// Record an input event serial delivered to `client` for validating subsequent
    /// `xdg_popup.grab` requests.
    pub fn record_input_serial(&mut self, client: Option<Client>, serial: Serial) {
        let Some(client) = client else {
            return;
        };
        let client_id = client.id();
        if self.recent_input_serials.len() >= MAX_RECENT_INPUT_SERIALS {
            self.recent_input_serials.pop_front();
        }
        self.recent_input_serials.push_back((client_id, serial));
    }

    /// Return the cached [`WorkspaceLayout`] for `monitor_id`, recomputing only when
    /// `self.core.layout_generation()` has advanced since the last computation.
    #[must_use]
    pub fn cached_layout(&self, monitor_id: MonitorId) -> Option<Rc<WorkspaceLayout>> {
        let generation = self.core.layout_generation();
        let mut cache = self.layout_cache.borrow_mut();
        if cache.generation != generation {
            cache.layouts.clear();
            cache.generation = generation;
        }
        if let Some(layout) = cache.layouts.get(&monitor_id) {
            return Some(Rc::clone(layout));
        }
        let layout = Rc::new(compute_layout(&self.core, monitor_id)?);
        cache.layouts.insert(monitor_id, Rc::clone(&layout));
        Some(layout)
    }

    /// Returns `true` if any `xdg_popup` is currently tracked.
    #[must_use]
    pub fn has_active_popups(&self) -> bool {
        !self.tracked_popups.is_empty()
    }

    /// Track a spawned child process for non-blocking `SIGCHLD` zombie reaping on `calloop`,
    /// achieving 0 Hz idle wakeups without per-child OS reaper threads.
    pub fn track_spawned_child(&mut self, child: Child) {
        self.pending_children.push(child);
        self.reap_exited_children();
    }

    /// Reap any exited child processes without blocking.
    pub fn reap_exited_children(&mut self) {
        self.pending_children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    /// Spawn `/usr/bin/Xwayland` in rootless mode and attach `X11Wm` on `calloop` (non-fatal if
    /// `Xwayland` is unavailable). Enables automatic respawn on unexpected exit.
    pub fn start_xwayland(&mut self) -> io::Result<u32> {
        if !self.config.xwayland.enabled {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "XWayland is disabled by configuration (xwayland.enabled = false)",
            ));
        }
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

    /// Returns `true` iff `surface` is permitted to be rendered or signaled as a client cursor
    /// surface under the current session-lock state:
    /// - Always `true` when unlocked.
    /// - While `Locked`, `true` iff the lock handle is alive and `surface`'s Wayland client
    ///   matches the active lock client.
    /// - Always `false` in `LockedClientDied`.
    #[must_use]
    pub fn is_cursor_surface_allowed(&self, surface: &WlSurface) -> bool {
        match &self.session_lock {
            SessionLockState::Unlocked => true,
            SessionLockState::Locked { lock, .. } => {
                lock.is_alive()
                    && lock.client().is_some_and(|lock_client| {
                        surface
                            .client()
                            .is_some_and(|surf_client| surf_client.id() == lock_client.id())
                    })
            }
            SessionLockState::LockedClientDied => false,
        }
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

    /// Deterministically pick any live [`LockSurface`] (lowest `output.name()`) when the
    /// focused output lacks one, if the session is locked by a live lock client.
    #[must_use]
    pub fn fallback_lock_surface(&self) -> Option<&LockSurface> {
        match &self.session_lock {
            SessionLockState::Locked { lock, surfaces } if lock.is_alive() => surfaces
                .iter()
                .filter(|(_, ls)| ls.alive())
                .min_by(|(a, _), (b, _)| a.name().cmp(&b.name()))
                .map(|(_, ls)| ls),
            _ => None,
        }
    }

    /// Return the number of active `ext-session-lock-v1` surfaces registered on the current lock.
    #[must_use]
    pub fn lock_surface_count(&self) -> usize {
        match &self.session_lock {
            SessionLockState::Locked { lock, surfaces } if lock.is_alive() => surfaces.len(),
            _ => 0,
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
        self.pointer.last_hovered_monitor = None;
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
            self.cancel_keybind_repeat();
            self.focus_arbiter.session_lock_surface = None;
            self.dismiss_popup_grabs_without_reevaluate();
            self.focus_arbiter.exclusive_layer_surface = None;
            self.focus_arbiter.or_keyboard_focus_stack.clear();
            self.focus_arbiter.on_demand_layer_surface = None;
            self.cancel_all_input_grabs();
            if self.seat.input_method().keyboard_grabbed()
                && let Some(keyboard) = self.seat.get_keyboard()
            {
                keyboard.unset_grab(self);
            }
            self.clear_pointer_focus();
            self.reevaluate_focus();
            self.reconcile_suspended_states();
            for &mid in self.outputs.keys() {
                self.redraw_requested.insert(mid);
            }
        }
    }

    /// Tear down all active pointer, touch, tablet, gesture, DnD, toplevel-drag, and pointer
    /// constraint grabs across VT switch, nested window focus loss, and session lock.
    ///
    /// Ordering is critical: compositor and Smithay seat pointer grabs are cancelled **before**
    /// emitting synthetic `ButtonState::Released` events for held non-suppressed buttons so an
    /// active DnD grab is aborted rather than receiving a drop-triggering release. Callers that
    /// also clear pointer focus (e.g. session lock) must call [`Self::clear_pointer_focus`]
    /// **after** this method so synthetic releases reach the previously focused client.
    pub fn cancel_all_input_grabs(&mut self) {
        // 1. Cancel compositor pointer grab and Smithay seat pointer grab first.
        pointer::cancel_active_grab(self);
        if let Some(pointer) = self.seat.get_pointer() {
            pointer.unset_grab(
                self,
                SERIAL_COUNTER.next_serial(),
                InputTime::from_millis(0),
            );

            // 2. Synthetically release any held non-suppressed pointer buttons so clients never
            //    retain a latched button across VT switch, focus loss, or screen lock.
            let mut held_buttons: Vec<u32> = self
                .pointer
                .pressed_buttons
                .iter()
                .copied()
                .filter(|b| !self.pointer.suppressed_buttons.contains(b))
                .collect();
            held_buttons.sort_unstable();
            if !held_buttons.is_empty() {
                for button in held_buttons {
                    pointer.button(
                        self,
                        &ButtonEvent {
                            button,
                            state: ButtonState::Released,
                            serial: SERIAL_COUNTER.next_serial(),
                            time: InputTime::from_millis(0),
                        },
                    );
                }
                pointer.frame(self);
            }
        }

        // 3. Clear button tracking sets.
        self.pointer.pressed_buttons.clear();
        self.pointer.suppressed_buttons.clear();

        // 4. Cancel touch, tablet tools, gestures, DnD, toplevel drag, and pointer constraints.
        if let Some(touch) = self.seat.get_touch() {
            touch.cancel(self);
            touch.unset_grab(self);
        }
        tablet::cancel_all_tools(self);
        self.gestures.reset();
        self.dnd_grab_active = false;
        toplevel_drag::cancel_active_drag(self);
        self.dnd_icon = None;
        pointer_constraints::deactivate_active_constraint(self, false);
    }

    /// Tear down shell-level tracking for an unmapped or destroyed managed window (Wayland or
    /// XWayland), deactivate any active pointer constraint on its surface, notify `leaf-core`,
    /// and cancel any invalidated pointer grab.
    ///
    /// Returns the removed [`ManagedWindow`], if one was mapped.
    pub fn cleanup_unmapped_window(&mut self, win_id: WindowId) -> Option<ManagedWindow> {
        let window = self.mapped_windows.remove(&win_id);
        if let Some(surface) = window.as_ref().and_then(ManagedWindow::wl_surface) {
            self.surface_to_window.remove(&surface.id());
            self.pending_surface_activations.remove(&surface.id());
            pointer_constraints::deactivate_constraint_for_surface(self, &surface);
        }
        self.surface_to_window.retain(|_, &mut w| w != win_id);
        if let Some(ManagedWindow::X11(ref x11)) = window {
            self.x11_window_to_window.remove(&x11.window_id());
        }
        self.in_flight_configures.remove(&win_id);
        self.coalesced_configures.remove(&win_id);
        self.unacked_configure_serial.remove(&win_id);
        self.window_synced_output.remove(&win_id);
        self.window_suspended_state.remove(&win_id);
        image_capture::stop_sessions_for_toplevel(self, win_id);
        self.apply_core_event(CoreEvent::WindowUnmapped { window_id: win_id });
        pointer::cancel_grab_if_invalidated(self);
        window
    }

    /// Bind and start the Unix domain socket IPC server on `self.loop_handle`.
    pub fn start_ipc(&mut self, socket_path: PathBuf) -> io::Result<PathBuf> {
        ipc::start_server(self, socket_path)
    }

    /// Broadcast any queued [`IpcEvent`]s to subscribed IPC clients.
    pub fn flush_ipc_events(&mut self) {
        ipc::broadcast_events(self);
    }

    /// Cancel any armed `repeat=#true` compositor keybinding timer.
    pub fn cancel_keybind_repeat(&mut self) {
        if let Some(token) = self.keybinds.take_active_repeat_token() {
            self.loop_handle.remove(token);
        }
    }

    /// Update the active keybinding mode and emit [`IpcEvent::ModeChanged`] if it changed.
    pub fn set_keybind_mode(&mut self, mode: String) {
        if self.keybinds.current_mode != mode {
            self.cancel_keybind_repeat();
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
    /// any active marquee grab, keybind repeat timer, and collapsing elevated selections/submodes
    /// (while preserving `Mark`).
    pub fn reset_interaction_mode(&mut self) -> bool {
        self.cancel_keybind_repeat();
        self.pointer.reset_scroll_trackers();
        let was_quasi = self.keybinds.quasi_active;
        let prev_mode = self.keybinds.current_mode.clone();
        self.keybinds.quasi_active = false;
        self.set_keybind_mode(keybinds::DEFAULT_MODE.to_string());
        let canceled_marquee = matches!(
            self.pointer.grab,
            Some(ActivePointerGrab {
                kind: PointerGrab::MarqueeSelect { .. },
                ..
            })
        );
        if canceled_marquee {
            pointer::cancel_active_grab(self);
        }
        let collapsed = self
            .apply_core_action(CoreAction::CollapseToLeaf)
            .unwrap_or(false);
        was_quasi || prev_mode != keybinds::DEFAULT_MODE || canceled_marquee || collapsed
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

    /// Update the default `DmabufFeedback` advertised on the live `zwp_linux_dmabuf_v1` global
    /// (e.g. after primary GPU hotplug re-election).
    pub fn update_dmabuf_default_feedback(&self, feedback: &DmabufFeedback) {
        if let Some(ref global) = self.dmabuf_global {
            self.dmabuf_state.set_default_feedback(global, feedback);
        }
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

    /// Reconcile `wp_linux_drm_syncobj_manager_v1` explicit synchronization against the current
    /// primary DRM device (`None` when all GPUs have been removed).
    ///
    /// Updates the existing [`DrmSyncobjState`] in place when the new primary supports
    /// `syncobj_eventfd`, initializes it if absent, or removes the Wayland global cleanly without
    /// leaking when the new primary lacks `syncobj_eventfd` or no GPUs remain.
    pub fn reconcile_drm_syncobj_device(&mut self, import_device: Option<DrmDeviceFd>) {
        match import_device {
            Some(fd) if drm_syncobj::supports_syncobj_eventfd(&fd) => {
                if let Some(ref mut syncobj) = self.drm_syncobj_state {
                    syncobj.update_device(fd);
                    info!("updated wp_linux_drm_syncobj_manager_v1 import device");
                } else {
                    self.init_drm_syncobj_global(fd);
                }
            }
            _ => {
                if let Some(old) = self.drm_syncobj_state.take() {
                    let global = old.into_global();
                    self.display_handle.remove_global::<Self>(global);
                    info!(
                        "removed wp_linux_drm_syncobj_manager_v1 global (no syncobj_eventfd-capable primary GPU)"
                    );
                }
            }
        }
    }

    /// Return the set of DRM CRTC handles currently occupied by active `wp_drm_lease_v1` leases
    /// on `node`.
    ///
    /// This is the single source of truth queried by all desktop CRTC allocation paths so
    /// desktop outputs never steal a CRTC belonging to an active VR/HMD lease.
    #[must_use]
    pub fn leased_crtcs_for_node(&self, node: DrmNode) -> HashSet<crtc::Handle> {
        let Some(entry) = self.drm_lease_nodes.get(&node) else {
            return HashSet::new();
        };
        entry
            .active_leases
            .iter()
            .flat_map(DrmLease::crtcs)
            .copied()
            .collect()
    }

    /// Return the set of DRM connector handles currently occupied by active `wp_drm_lease_v1`
    /// leases on `node`.
    #[must_use]
    pub fn leased_connectors_for_node(&self, node: DrmNode) -> HashSet<connector::Handle> {
        let Some(entry) = self.drm_lease_nodes.get(&node) else {
            return HashSet::new();
        };
        entry
            .active_leases
            .iter()
            .flat_map(DrmLease::connectors)
            .copied()
            .collect()
    }

    /// Request a redraw for the monitor hosting `wid`, skipping the redraw when `wid` is
    /// currently occluded by a fullscreen or monocle window on its workspace.
    pub fn request_window_redraw(&mut self, wid: WindowId) {
        let Some(win) = self.core.windows.get(wid) else {
            return;
        };
        let Some(mid) = self.core.monitor_for_window(wid) else {
            return;
        };
        if let Some(ws_id) = win.workspace {
            if let Some(ws) = self.core.workspaces.get(ws_id) {
                if let Some(fs_wid) = ws.fullscreen {
                    let above_fs = win.floating && win.meta.transient_for == Some(fs_wid);
                    if wid != fs_wid && !above_fs {
                        return;
                    }
                } else if !win.floating
                    && ws.layout == LayoutMode::Monocle
                    && self.core.derived_monocle_window(ws_id) != Some(wid)
                {
                    return;
                }
            }
        } else if self.core.is_hud_window(wid)
            && self
                .core
                .monitors
                .get(mid)
                .and_then(|m| self.core.workspaces.get(m.active_workspace))
                .is_some_and(|ws| ws.fullscreen.is_some())
        {
            return;
        }
        self.redraw_requested.insert(mid);
        self.perf_metrics.record_client_commit(mid, Instant::now());
    }

    /// Request a redraw for a layer-shell surface on `monitor_id`, skipping non-`Overlay`
    /// layers while a fullscreen window is active on that monitor.
    pub fn request_layer_redraw(&mut self, monitor_id: MonitorId, layer: WlrLayer) {
        if layer != WlrLayer::Overlay
            && self
                .cached_layout(monitor_id)
                .is_some_and(|l| l.fullscreen.is_some())
        {
            return;
        }
        self.redraw_requested.insert(monitor_id);
        self.perf_metrics
            .record_client_commit(monitor_id, Instant::now());
    }

    /// Look up a mapped layer-shell surface by `surface_id` and request a redraw on its host
    /// monitor if visible (skipping non-`Overlay` layers during fullscreen).
    pub fn request_layer_redraw_by_id(&mut self, surface_id: &ObjectId) {
        if let Some(meta) = self.layer_surface_to_monitor.get(surface_id).copied() {
            self.request_layer_redraw(meta.monitor_id, meta.layer);
        }
    }

    /// Return the effective cursor image status, overriding to [`CursorImageStatus::Hidden`]
    /// while compositor-level cursor auto-hide is active without mutating
    /// [`Self::cursor_status`] or [`Self::client_cursor_status`].
    #[must_use]
    pub fn effective_cursor_status(&self) -> CursorImageStatus {
        if self.cursor_auto_hidden {
            CursorImageStatus::Hidden
        } else {
            self.cursor_status.clone()
        }
    }

    /// Update compositor-level cursor auto-hide state and request a cursor redraw on transitions.
    pub fn set_cursor_auto_hidden(&mut self, hidden: bool) {
        if hidden {
            self.cancel_cursor_inactivity_timer();
        }
        if self.cursor_auto_hidden != hidden {
            self.cursor_auto_hidden = hidden;
            self.request_cursor_redraw();
        }
    }

    /// Cancel any armed `cursor.hide_after_inactive_ms` `calloop` timer.
    pub fn cancel_cursor_inactivity_timer(&mut self) {
        if let Some(token) = self.cursor_inactivity_timer.take() {
            self.loop_handle.remove(token);
        }
    }

    /// Arm (or re-arm) the `cursor.hide_after_inactive_ms` `calloop` timer if configured.
    pub fn arm_cursor_inactivity_timer(&mut self) {
        self.cancel_cursor_inactivity_timer();
        let Some(ms) = self
            .config
            .cursor
            .hide_after_inactive_ms
            .filter(|&ms| ms > 0)
        else {
            return;
        };
        let timer = Timer::from_duration(Duration::from_millis(ms));
        match self.loop_handle.insert_source(timer, |_, _, state| {
            let Some(ms) = state
                .config
                .cursor
                .hide_after_inactive_ms
                .filter(|&ms| ms > 0)
            else {
                state.cursor_inactivity_timer = None;
                return TimeoutAction::Drop;
            };
            let threshold = Duration::from_millis(ms);
            let elapsed = state.last_pointer_activity.elapsed();
            if elapsed < threshold {
                return TimeoutAction::ToDuration(threshold - elapsed);
            }
            state.cursor_inactivity_timer = None;
            if !state.is_session_locked() {
                state.set_cursor_auto_hidden(true);
            }
            TimeoutAction::Drop
        }) {
            Ok(token) => {
                self.cursor_inactivity_timer = Some(token);
            }
            Err(err) => {
                warn!("failed to arm cursor inactivity timer: {err}");
            }
        }
    }

    /// Record pointer motion, button, or scroll activity: unhide any auto-hidden cursor
    /// (preserving client-requested `CursorImageStatus::Hidden`) and ensure the inactivity timer
    /// is armed without churning the `calloop` event source on every event.
    pub fn on_pointer_activity(&mut self) {
        self.last_pointer_activity = Instant::now();
        self.set_cursor_auto_hidden(false);
        if self.cursor_inactivity_timer.is_none() {
            self.arm_cursor_inactivity_timer();
        }
    }

    /// Reconcile cursor auto-hide state and inactivity timer after atomic config reload.
    pub fn reconcile_cursor_auto_hide(
        &mut self,
        old_hide_when_typing: bool,
        old_inactive_ms: Option<u64>,
    ) {
        let new_hide_when_typing = self.config.cursor.hide_when_typing;
        let new_inactive_ms = self.config.cursor.hide_after_inactive_ms;
        if old_hide_when_typing == new_hide_when_typing && old_inactive_ms == new_inactive_ms {
            return;
        }
        self.cancel_cursor_inactivity_timer();
        if (!new_hide_when_typing && old_hide_when_typing)
            || (new_inactive_ms.is_none() && old_inactive_ms.is_some())
            || (!new_hide_when_typing && new_inactive_ms.is_none())
        {
            self.set_cursor_auto_hidden(false);
        }
        if !self.cursor_auto_hidden && new_inactive_ms.is_some() {
            self.last_pointer_activity = Instant::now();
            self.arm_cursor_inactivity_timer();
        }
    }

    /// Schedule a redraw for the monitor currently under the pointer (and any previous monitor
    /// that displayed the cursor), ensuring cursor shape/position/visibility changes render
    /// without leaving ghost cursors on output transitions.
    pub fn request_cursor_redraw(&mut self) {
        let current = pointer::monitor_at(self, self.pointer.location);
        self.request_cursor_redraw_on(current);
    }

    /// Schedule a cursor redraw using a pre-resolved monitor under the pointer.
    pub fn request_cursor_redraw_on(&mut self, current: Option<MonitorId>) {
        if current != self.pointer.last_cursor_monitor {
            if let CursorImageStatus::Surface(ref surface) = self.client_cursor_status {
                self.sync_surface_output(surface, current);
            }
            if let Some(ref dnd_icon) = self.dnd_icon {
                self.sync_surface_output(&dnd_icon.surface, current);
            }
        }
        if let Some(prev) = self.pointer.last_cursor_monitor
            && Some(prev) != current
        {
            self.redraw_requested.insert(prev);
            self.perf_metrics.record_cursor_redraw(prev);
        }
        if let Some(mid) = current {
            self.redraw_requested.insert(mid);
            self.perf_metrics.record_cursor_redraw(mid);
            self.pointer.last_cursor_monitor = Some(mid);
        } else {
            self.pointer.last_cursor_monitor = None;
            for &mid in self.outputs.keys() {
                self.redraw_requested.insert(mid);
                self.perf_metrics.record_cursor_redraw(mid);
            }
        }
    }

    /// Schedule redraws on all connected outputs whose logical geometry intersects `rect`.
    ///
    /// Falls back to redrawing all connected outputs only when `rect` is empty (`width <= 0` or
    /// `height <= 0`), so non-empty rects outside all monitors produce zero spurious redraws.
    pub fn request_redraw_for_rect(&mut self, rect: Rect) {
        if rect.width <= 0 || rect.height <= 0 {
            for &mid in self.outputs.keys() {
                self.redraw_requested.insert(mid);
            }
            return;
        }
        for &mid in self.outputs.keys() {
            if let Some(monitor) = self.core.monitors.get(mid)
                && geometry::rects_intersect(rect, monitor.geometry)
            {
                self.redraw_requested.insert(mid);
            }
        }
    }

    /// Look up the global logical bounding [`Rect`] of an X11 override-redirect window matching
    /// `surface` or its root surface `root`.
    #[must_use]
    pub fn override_redirect_rect_for_surface(
        &self,
        surface: &WlSurface,
        root: &WlSurface,
    ) -> Option<Rect> {
        self.override_redirect_windows.iter().find_map(|x11| {
            let x11_surface = x11.wl_surface()?;
            if &x11_surface == surface || &x11_surface == root {
                let geo = x11.last_configure();
                let rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
                if rect.width > 0 && rect.height > 0 {
                    Some(rect)
                } else {
                    self.override_redirect_rects
                        .get(&x11.window_id())
                        .copied()
                        .or(Some(rect))
                }
            } else {
                None
            }
        })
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
}

/// Block `SIGCHLD`, `SIGTERM`, `SIGINT`, and `SIGHUP` on the calling thread so threads spawned
/// afterward inherit the mask and `calloop::signals::Signals` receives all child-reap and
/// termination notifications via `signalfd`.
///
/// Call once at process startup in `main()` before spawning any worker/driver threads.
/// Child processes spawned by `leaf` clear their signal mask via [`reset_child_signals`].
pub fn mask_process_signals() {
    // SAFETY: `sigemptyset`, `sigaddset`, and `pthread_sigmask` operate solely on a
    // stack-local `sigset_t` with valid POSIX signal constants.
    unsafe {
        let mut set = MaybeUninit::<libc::sigset_t>::uninit();
        if libc::sigemptyset(set.as_mut_ptr()) == 0
            && libc::sigaddset(set.as_mut_ptr(), libc::SIGCHLD) == 0
            && libc::sigaddset(set.as_mut_ptr(), libc::SIGTERM) == 0
            && libc::sigaddset(set.as_mut_ptr(), libc::SIGINT) == 0
            && libc::sigaddset(set.as_mut_ptr(), libc::SIGHUP) == 0
        {
            let _ = libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), ptr::null_mut());
        }
    }
}

static ORIGINAL_NOFILE_SAVED: AtomicBool = AtomicBool::new(false);
static ORIGINAL_NOFILE_CUR: AtomicU64 = AtomicU64::new(0);
static ORIGINAL_NOFILE_MAX: AtomicU64 = AtomicU64::new(0);

/// Save the process's original `RLIMIT_NOFILE` soft/hard limits and raise the soft limit
/// (`rlim_cur`) to the hard limit (`rlim_max`) so `leaf` can hold many Wayland client sockets,
/// dmabuf FDs, and syncobj timelines without hitting `EMFILE`.
///
/// Spawned child processes restore the original limits via [`restore_nofile_rlimit`] inside
/// [`reset_child_signals`] so legacy applications using `select(2)` or iterating up to
/// `RLIMIT_NOFILE` are unaffected.
pub fn store_and_increase_nofile_rlimit() {
    let mut rlim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes into the valid stack-local `rlim` struct.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) } != 0 {
        let err = io::Error::last_os_error();
        warn!("failed to query RLIMIT_NOFILE: {err}");
        return;
    }

    ORIGINAL_NOFILE_CUR.store(rlim.rlim_cur, Ordering::Relaxed);
    ORIGINAL_NOFILE_MAX.store(rlim.rlim_max, Ordering::Relaxed);
    ORIGINAL_NOFILE_SAVED.store(true, Ordering::Release);

    if rlim.rlim_cur < rlim.rlim_max {
        let old_cur = rlim.rlim_cur;
        rlim.rlim_cur = rlim.rlim_max;
        // SAFETY: `setrlimit` reads the valid stack-local `rlim` struct.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &rlim) } != 0 {
            let err = io::Error::last_os_error();
            warn!(
                "failed to raise RLIMIT_NOFILE from {old_cur} to {}: {err}",
                rlim.rlim_max
            );
        } else {
            debug!("raised RLIMIT_NOFILE from {old_cur} to {}", rlim.rlim_max);
        }
    }
}

/// Restore the original `RLIMIT_NOFILE` saved by [`store_and_increase_nofile_rlimit`].
///
/// Async-signal-safe: performs only atomic loads and `libc::setrlimit`, safe to call inside
/// `CommandExt::pre_exec`.
pub fn restore_nofile_rlimit() {
    if !ORIGINAL_NOFILE_SAVED.load(Ordering::Acquire) {
        return;
    }
    let rlim = libc::rlimit {
        rlim_cur: ORIGINAL_NOFILE_CUR.load(Ordering::Relaxed) as libc::rlim_t,
        rlim_max: ORIGINAL_NOFILE_MAX.load(Ordering::Relaxed) as libc::rlim_t,
    };
    // SAFETY: `setrlimit` is async-signal-safe and reads only the valid stack-local `rlim`.
    let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &rlim) };
}

/// Reset the signal mask and `RLIMIT_NOFILE` in a child process before `exec` so spawned
/// applications never inherit `SIGCHLD`/`SIGTERM`/`SIGINT`/`SIGHUP` blocked from the
/// compositor's `calloop::signals::Signals` handler or the compositor's elevated soft FD limit.
pub fn reset_child_signals(cmd: &mut Command) {
    // SAFETY: `restore_nofile_rlimit`, `sigemptyset`, and `sigprocmask` are async-signal-safe
    // POSIX functions operating solely on atomics and a stack-local `sigset_t`, performing no
    // heap allocation or locking.
    unsafe {
        cmd.pre_exec(|| {
            restore_nofile_rlimit();
            let mut set = MaybeUninit::<libc::sigset_t>::uninit();
            if libc::sigemptyset(set.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::sigprocmask(libc::SIG_SETMASK, set.as_ptr(), ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;
    use std::process;
    use std::thread;
    use std::time::{Duration, Instant};

    use leaf_config::Config;

    use crate::backend::headless::HeadlessCompositor;
    use crate::input;

    #[test]
    fn spawned_child_unblocks_sigchld_and_calloop_reaps_on_exit() {
        let mut comp = HeadlessCompositor::new(Config::default());
        let out_path = env::temp_dir().join(format!(
            "leaf-sigchld-test-{}-{:?}.txt",
            process::id(),
            thread::current().id()
        ));
        let _ = fs::remove_file(&out_path);

        let script = format!(
            "grep '^SigBlk:' /proc/self/status > '{}' && sleep 0.05",
            out_path.display()
        );
        let argv = vec!["sh".to_string(), "-c".to_string(), script];
        input::spawn_command_in_dir(comp.state_mut(), &argv, None)
            .expect("spawn_command_in_dir should succeed");

        assert_eq!(
            comp.state().pending_children.len(),
            1,
            "running child must be tracked in pending_children"
        );
        let child_pid = comp.state().pending_children[0].id();

        // Wait until the child exits (becomes a zombie or is already reaped by SIGCHLD).
        let deadline = Instant::now() + Duration::from_secs(3);
        while !comp.state().pending_children.is_empty() && Instant::now() < deadline {
            comp.dispatch();
            if comp.state().pending_children.is_empty() {
                break;
            }
            // In multi-threaded `cargo test`, another unmasked test-runner thread may absorb
            // the process-directed SIGCHLD before this thread's signalfd sees it. Once the
            // child has transitioned to zombie ('Z'), deliver a thread-directed SIGCHLD to
            // exercise this thread's `calloop::signals::Signals` handler deterministically.
            let is_zombie = fs::read_to_string(format!("/proc/{child_pid}/stat"))
                .ok()
                .and_then(|s| s.rsplit_once(") ").map(|(_, rest)| rest.starts_with('Z')))
                .unwrap_or(false);
            if is_zombie {
                // SAFETY: Sending SIGCHLD to the current thread (where SIGCHLD is masked by
                // `Signals::new`) queues it into this thread's signalfd without invoking any
                // signal handler.
                unsafe {
                    libc::pthread_kill(libc::pthread_self(), libc::SIGCHLD);
                }
                comp.dispatch();
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        assert!(
            comp.state().pending_children.is_empty(),
            "calloop SIGCHLD source must reap exited child from pending_children"
        );

        let status_line = fs::read_to_string(&out_path).expect("child should have written SigBlk");
        let _ = fs::remove_file(&out_path);

        let hex = status_line
            .trim()
            .strip_prefix("SigBlk:")
            .expect("expected SigBlk: prefix")
            .trim();
        let sigblk = u64::from_str_radix(hex, 16).expect("valid hex SigBlk mask");
        for (name, sig) in [
            ("SIGCHLD", libc::SIGCHLD),
            ("SIGTERM", libc::SIGTERM),
            ("SIGINT", libc::SIGINT),
            ("SIGHUP", libc::SIGHUP),
        ] {
            let bit = 1u64 << (sig - 1);
            assert_eq!(
                sigblk & bit,
                0,
                "spawned child must not inherit {name} blocked (SigBlk={hex})"
            );
        }
    }

    #[test]
    fn termination_signals_set_running_false() {
        for (name, sig) in [
            ("SIGTERM", libc::SIGTERM),
            ("SIGINT", libc::SIGINT),
            ("SIGHUP", libc::SIGHUP),
        ] {
            let mut comp = HeadlessCompositor::new(Config::default());
            assert!(
                comp.state().running,
                "compositor must start with running=true before {name}"
            );

            // SAFETY: `LeafState::new()` registers `calloop::signals::Signals` for SIGTERM,
            // SIGINT, and SIGHUP, masking them on the current thread so `pthread_kill` queues
            // the signal into this thread's signalfd without invoking a default handler.
            unsafe {
                assert_eq!(
                    libc::pthread_kill(libc::pthread_self(), sig),
                    0,
                    "pthread_kill({name}) must succeed"
                );
            }

            let deadline = Instant::now() + Duration::from_secs(2);
            while comp.state().running && Instant::now() < deadline {
                comp.dispatch();
                if !comp.state().running {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }

            assert!(
                !comp.state().running,
                "receiving {name} must set state.running = false for clean shutdown"
            );
        }
    }

    #[test]
    fn nofile_rlimit_save_raise_and_restore() {
        let mut initial = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `getrlimit` writes into the valid stack-local `rlimit` struct.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut initial) },
            0
        );

        super::store_and_increase_nofile_rlimit();

        let mut raised = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `getrlimit` writes into the valid stack-local `rlimit` struct.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut raised) },
            0
        );
        assert_eq!(
            raised.rlim_cur, initial.rlim_max,
            "store_and_increase_nofile_rlimit must raise soft limit to hard limit"
        );
        assert_eq!(raised.rlim_max, initial.rlim_max);

        super::restore_nofile_rlimit();

        let mut restored = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `getrlimit` writes into the valid stack-local `rlimit` struct.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut restored) },
            0
        );
        assert_eq!(
            restored.rlim_cur, initial.rlim_cur,
            "restore_nofile_rlimit must restore original soft limit"
        );
        assert_eq!(restored.rlim_max, initial.rlim_max);
    }
}
