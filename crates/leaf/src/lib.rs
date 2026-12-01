//! `leaf` Wayland compositor shell built on Smithay and pure `leaf-core`.

pub mod backend;
pub mod handlers;
pub mod input;
pub mod render;
pub mod state;

pub use backend::headless::HeadlessCompositor;
pub use state::{ClientState, LeafState, PendingToplevel, ShellFocusArbiter};
