//! `wp_security_context_v1` handler for sandboxed Flatpak/container clients.
//!
//! Registers each sandboxed listener socket on `calloop` and tags every accepted client with its
//! [`SecurityContext`] so privileged compositor globals remain hidden from sandboxed clients.

use std::sync::Arc;

use smithay::wayland::security_context::{
    SecurityContext, SecurityContextHandler, SecurityContextListenerSource,
};
use tracing::warn;

use crate::state::{ClientState, LeafState};

impl SecurityContextHandler for LeafState {
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        let res = self
            .loop_handle
            .insert_source(source, move |client_stream, &mut (), state| {
                let client_state = Arc::new(ClientState::with_security_context(context.clone()));
                if let Err(err) = state
                    .display_handle
                    .insert_client(client_stream, client_state)
                {
                    warn!("failed to insert sandboxed Wayland client: {err}");
                }
            });
        if let Err(err) = res {
            warn!("failed to register wp_security_context_v1 listener source: {err}");
        }
    }
}
