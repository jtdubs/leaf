//! `zwp_keyboard_shortcuts_inhibit_v1` handler and focus/session-lock lifecycle management.
//!
//! Enforces:
//! - Automatic activation when a surface with an inhibitor receives keyboard focus while the
//!   session is unlocked.
//! - Automatic inactivation when keyboard focus moves away or the session locks
//!   (`SessionLockState != Unlocked`), and automatic re-activation on unlock if the inhibiting
//!   surface retains keyboard focus.
//! - Bypass of compositor keybinds and quasi-mode interception while active (preserving
//!   `Ctrl+Alt+F1..F12` VT switching and key-release draining of already-suppressed keycodes).

use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
    KeyboardShortcutsInhibitorSeat,
};
use tracing::debug;

use crate::state::LeafState;

impl KeyboardShortcutsInhibitHandler for LeafState {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.keyboard_shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        debug!(
            "new keyboard shortcuts inhibitor registered for {:?}",
            inhibitor.wl_surface()
        );
        sync_shortcuts_inhibitor(self);
    }

    fn inhibitor_destroyed(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        debug!(
            "keyboard shortcuts inhibitor destroyed for {:?}",
            inhibitor.wl_surface()
        );
        if self.active_shortcuts_inhibitor.as_ref() == Some(&inhibitor) {
            self.active_shortcuts_inhibitor = None;
        }
        sync_shortcuts_inhibitor(self);
    }
}

/// Immediately inactivate the currently active keyboard shortcuts inhibitor, if any,
/// clearing tracking so unlock or subsequent focus reconciliation can re-activate it.
///
/// Called on session-lock transitions so lock-screen security is never bypassed.
pub fn deactivate_active_inhibitor(state: &mut LeafState) {
    if let Some(old) = state.active_shortcuts_inhibitor.take()
        && old.is_active()
    {
        old.inactivate();
    }
}

/// Inactivate the currently active keyboard shortcuts inhibitor via the uninhibitable
/// compositor escape chord (`Super+Shift+Escape`).
///
/// Unlike [`deactivate_active_inhibitor`], the inhibitor remains tracked in an inactive state
/// so it will not auto-reactivate on `reevaluate_focus()` while focus stays on the same
/// surface; focus must leave and re-enter (or the client must recreate the inhibitor) to
/// activate again.
pub fn escape_active_inhibitor(state: &mut LeafState) {
    if let Some(ref active) = state.active_shortcuts_inhibitor
        && active.is_active()
    {
        active.inactivate();
    }
}

/// Reconcile the active [`KeyboardShortcutsInhibitor`] against the current keyboard focus
/// and session-lock state.
pub fn sync_shortcuts_inhibitor(state: &mut LeafState) {
    let desired = if state.is_session_locked() {
        None
    } else {
        state
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .and_then(|target| target.wl_surface())
            .and_then(|surface| {
                state
                    .seat
                    .keyboard_shortcuts_inhibitor_for_surface(&surface)
            })
    };

    if state.active_shortcuts_inhibitor.as_ref() == desired.as_ref() {
        return;
    }

    if let Some(old) = state.active_shortcuts_inhibitor.take()
        && old.is_active()
    {
        old.inactivate();
    }

    if let Some(new_inh) = desired {
        if !new_inh.is_active() {
            new_inh.activate();
        }
        state.active_shortcuts_inhibitor = Some(new_inh);
        if !state.keybinds.active_repeat_allows_inhibited() {
            state.cancel_keybind_repeat();
        }
        if state.keybinds.is_modal_active() {
            state.reset_interaction_mode();
        }
    }
}

/// Return `true` if keyboard shortcuts are currently inhibited by the focused surface
/// (always `false` while the session is locked).
#[must_use]
pub fn is_shortcuts_inhibited(state: &LeafState) -> bool {
    if state.is_session_locked() {
        return false;
    }
    let Some(ref active) = state.active_shortcuts_inhibitor else {
        return false;
    };
    if !active.is_active() {
        return false;
    }
    state
        .seat
        .get_keyboard()
        .and_then(|kb| kb.current_focus())
        .and_then(|target| target.wl_surface())
        .is_some_and(|surface| surface == *active.wl_surface())
}
