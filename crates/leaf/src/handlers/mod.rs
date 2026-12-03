//! Smithay Wayland protocol handler implementations for [`LeafState`].

pub mod compositor;
pub mod dmabuf;
pub mod layer_shell;
pub mod output;
pub mod seat;
pub mod session_lock;
pub mod syncobj;
pub mod xdg_shell;

use crate::state::LeafState;

smithay::delegate_dispatch2!(LeafState);
