//! `wl_output` handler.

use smithay::wayland::output::OutputHandler;

use crate::state::LeafState;

impl OutputHandler for LeafState {}
