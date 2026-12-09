//! Smithay Wayland protocol handler implementations for [`LeafState`].

pub mod compositor;
pub mod desktop_protocols;
pub mod dmabuf;
pub mod drm_lease;
pub mod export_dmabuf;
pub mod ext_workspace;
pub mod foreign_toplevel;
pub mod gamma_control;
pub mod image_capture;
pub mod input_method;
pub mod layer_shell;
pub mod output;
pub mod output_management;
pub mod output_power;
pub mod pointer_constraints;
pub mod pointer_warp;
pub mod screencopy;
pub mod seat;
pub mod security_context;
pub mod selection;
pub mod session_lock;
pub mod shortcuts_inhibit;
pub mod syncobj;
pub mod tearing;
pub mod toplevel_drag;
pub mod virtual_input;
pub mod xdg_shell;
pub mod xwayland;

use crate::state::LeafState;

smithay::delegate_dispatch2!(LeafState);
