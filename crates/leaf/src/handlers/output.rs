//! `wl_output` handler.

use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::wayland::output::OutputHandler;

use crate::handlers::{ext_workspace, foreign_toplevel};
use crate::state::LeafState;

impl OutputHandler for LeafState {
    fn output_bound(&mut self, _output: Output, _wl_output: WlOutput) {
        ext_workspace::sync_ext_workspaces(self);
        foreign_toplevel::sync_foreign_toplevels(self);
    }
}
