//! `leaf` Wayland compositor shell built on Smithay and pure `leaf-core`.

pub mod backend;
pub mod config_reload;
pub mod dbus;
pub mod handlers;
pub mod input;
pub mod ipc;
pub mod logging;
pub mod metrics;
pub mod render;
pub mod state;

pub use backend::headless::HeadlessCompositor;
pub use ipc::IpcServer;
pub use state::{
    ClientState, DndIcon, KeyboardFocusTarget, LeafState, ManagedWindow, PendingToplevel,
    PointerFocusTarget, SessionLockState, ShellFocusArbiter,
};
