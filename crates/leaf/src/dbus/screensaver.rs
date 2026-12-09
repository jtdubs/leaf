//! `org.freedesktop.ScreenSaver` D-Bus idle inhibition service.
//!
//! Exports `org.freedesktop.ScreenSaver` on the shared session bus at both
//! `/org/freedesktop/ScreenSaver` and `/ScreenSaver` backed by a shared
//! `Arc<Mutex<ScreenSaverState>>`, tracking active cookies per D-Bus unique sender name and
//! automatically releasing cookies when a client disconnects (`NameOwnerChanged`).

use std::collections::HashMap;
#[cfg(feature = "dbus")]
use std::sync::{Arc, Mutex, PoisonError};

#[cfg(feature = "dbus")]
use calloop::channel::Sender as CalloopSender;
#[cfg(feature = "dbus")]
use futures_lite::StreamExt;
#[cfg(feature = "dbus")]
use tracing::{debug, info, warn};
#[cfg(feature = "dbus")]
use zbus::Connection;
#[cfg(feature = "dbus")]
use zbus::fdo::{DBusProxy, NameOwnerChangedStream, RequestNameFlags, RequestNameReply};
#[cfg(feature = "dbus")]
use zbus::message::Header;
#[cfg(feature = "dbus")]
use zbus::names::WellKnownName;

#[cfg(feature = "dbus")]
use super::DbusEvent;

/// Well-known D-Bus name owned by the `ScreenSaver` service.
#[cfg(feature = "dbus")]
const SCREENSAVER_BUS_NAME: &str = "org.freedesktop.ScreenSaver";

/// Primary object path exported for `org.freedesktop.ScreenSaver`.
#[cfg(feature = "dbus")]
const SCREENSAVER_PATH_PRIMARY: &str = "/org/freedesktop/ScreenSaver";

/// Legacy compatibility object path exported for `org.freedesktop.ScreenSaver`.
#[cfg(feature = "dbus")]
const SCREENSAVER_PATH_LEGACY: &str = "/ScreenSaver";

#[derive(Debug, Clone)]
struct InhibitorEntry {
    sender: String,
    #[allow(dead_code)]
    application_name: String,
    #[allow(dead_code)]
    reason: String,
}

/// Pure, unit-testable state machine tracking active `org.freedesktop.ScreenSaver` inhibit
/// cookies per D-Bus unique sender name.
#[derive(Debug, Default)]
pub struct ScreenSaverState {
    next_cookie: u32,
    inhibitors: HashMap<u32, InhibitorEntry>,
}

impl ScreenSaverState {
    /// Returns `true` while at least one active inhibit cookie is held.
    #[must_use]
    pub fn is_inhibited(&self) -> bool {
        !self.inhibitors.is_empty()
    }

    /// Number of currently active inhibit cookies.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.inhibitors.len()
    }

    /// Register a new inhibit cookie for `sender` and return `(cookie, transition)`, where
    /// `transition` is `Some(true)` if inhibition transitioned from `false -> true`.
    ///
    /// Allocates non-zero wrapping `u32` cookies, skipping `0` and any currently active cookie.
    pub fn inhibit(
        &mut self,
        sender: impl Into<String>,
        application_name: impl Into<String>,
        reason: impl Into<String>,
    ) -> (u32, Option<bool>) {
        let was_inhibited = self.is_inhibited();
        let mut cookie = self.next_cookie.wrapping_add(1);
        while cookie == 0 || self.inhibitors.contains_key(&cookie) {
            cookie = cookie.wrapping_add(1);
        }
        self.next_cookie = cookie;

        self.inhibitors.insert(
            cookie,
            InhibitorEntry {
                sender: sender.into(),
                application_name: application_name.into(),
                reason: reason.into(),
            },
        );

        let transition = (!was_inhibited).then_some(true);
        (cookie, transition)
    }

    /// Release an active inhibit `cookie` and return `(removed, transition)`, where `transition`
    /// is `Some(false)` if inhibition transitioned from `true -> false`.
    ///
    /// Unknown cookies are handled cleanly as a no-op (`(false, None)`).
    pub fn uninhibit(&mut self, cookie: u32) -> (bool, Option<bool>) {
        let was_inhibited = self.is_inhibited();
        let removed = self.inhibitors.remove(&cookie).is_some();
        let transition = (was_inhibited && !self.is_inhibited()).then_some(false);
        (removed, transition)
    }

    /// Release all cookies owned by a disconnected D-Bus unique sender `owner`, returning
    /// `(released_count, transition)`.
    pub fn release_owner(&mut self, owner: &str) -> (usize, Option<bool>) {
        let was_inhibited = self.is_inhibited();
        let before = self.inhibitors.len();
        self.inhibitors.retain(|_, entry| entry.sender != owner);
        let released = before - self.inhibitors.len();
        let transition = (was_inhibited && !self.is_inhibited()).then_some(false);
        (released, transition)
    }
}

#[cfg(feature = "dbus")]
struct ScreenSaverService {
    state: Arc<Mutex<ScreenSaverState>>,
    event_tx: CalloopSender<DbusEvent>,
}

#[cfg(feature = "dbus")]
#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaverService {
    fn inhibit(
        &self,
        #[zbus(header)] header: Header<'_>,
        application_name: &str,
        reason_for_inhibit: &str,
    ) -> u32 {
        let sender = header.sender().map(ToString::to_string).unwrap_or_default();
        let (cookie, transition) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.inhibit(sender.clone(), application_name, reason_for_inhibit)
        };
        debug!(
            "ScreenSaver.Inhibit(app={application_name:?}, reason={reason_for_inhibit:?}, sender={sender:?}) -> cookie {cookie}"
        );
        if let Some(inhibited) = transition {
            let _ = self
                .event_tx
                .send(DbusEvent::ScreenSaverInhibited(inhibited));
        }
        cookie
    }

    #[zbus(name = "UnInhibit")]
    fn un_inhibit(&self, cookie: u32) {
        let (removed, transition) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.uninhibit(cookie)
        };
        if removed {
            debug!("ScreenSaver.UnInhibit(cookie={cookie}) released inhibitor");
        } else {
            debug!("ScreenSaver.UnInhibit(cookie={cookie}) ignored unknown cookie");
        }
        if let Some(inhibited) = transition {
            let _ = self
                .event_tx
                .send(DbusEvent::ScreenSaverInhibited(inhibited));
        }
    }
}

/// Extract the departed unique bus name from a `NameOwnerChanged(name, old_owner, new_owner)`
/// signal.
///
/// Only unique bus names (`:...`) losing their owner (`new_owner` absent/empty) represent an
/// actual client disconnect. When a live client releases a well-known name (e.g.
/// `org.mpris.MediaPlayer2.*`), the broker emits `name = "org.mpris..."`, `old_owner = ":1.42"`,
/// `new_owner = ""` while `:1.42` remains connected; that must NOT revoke `:1.42`'s inhibitors.
#[must_use]
pub fn departed_unique_owner<'a>(
    name: &'a str,
    old_owner: Option<&'a str>,
    new_owner: Option<&'a str>,
) -> Option<&'a str> {
    if new_owner.is_some_and(|owner| !owner.is_empty()) {
        return None;
    }
    if !name.starts_with(':') {
        return None;
    }
    old_owner.filter(|owner| !owner.is_empty()).or(Some(name))
}

/// Export `org.freedesktop.ScreenSaver` at both `/org/freedesktop/ScreenSaver` and
/// `/ScreenSaver` on the shared session bus, pre-subscribe to `NameOwnerChanged`, and request
/// the well-known bus name.
///
/// Subscribing to `NameOwnerChanged` *before* claiming `"org.freedesktop.ScreenSaver"` eliminates
/// any TOCTOU window where a client could inhibit and disconnect before the disconnect watcher
/// match rule is installed. If another service already owns `org.freedesktop.ScreenSaver` or
/// registration fails, cleans up any exported paths, drops the signal stream, logs once, and
/// returns `None` without disrupting the worker.
#[cfg(feature = "dbus")]
pub async fn setup_screensaver(
    connection: &Connection,
    event_tx: CalloopSender<DbusEvent>,
) -> Option<(Arc<Mutex<ScreenSaverState>>, NameOwnerChangedStream)> {
    let proxy = match DBusProxy::new(connection).await {
        Ok(proxy) => proxy,
        Err(err) => {
            warn!(
                "failed to create org.freedesktop.DBus proxy for ScreenSaver disconnect tracking: {err}"
            );
            return None;
        }
    };

    let name_owner_stream = match proxy.receive_name_owner_changed().await {
        Ok(stream) => stream,
        Err(err) => {
            warn!(
                "failed to subscribe to NameOwnerChanged for ScreenSaver disconnect tracking: {err}"
            );
            return None;
        }
    };

    let state = Arc::new(Mutex::new(ScreenSaverState::default()));
    let primary = ScreenSaverService {
        state: Arc::clone(&state),
        event_tx: event_tx.clone(),
    };
    let legacy = ScreenSaverService {
        state: Arc::clone(&state),
        event_tx,
    };

    if let Err(err) = connection
        .object_server()
        .at(SCREENSAVER_PATH_PRIMARY, primary)
        .await
    {
        warn!("failed to export {SCREENSAVER_BUS_NAME} at {SCREENSAVER_PATH_PRIMARY}: {err}");
        return None;
    }

    if let Err(err) = connection
        .object_server()
        .at(SCREENSAVER_PATH_LEGACY, legacy)
        .await
    {
        warn!("failed to export {SCREENSAVER_BUS_NAME} at {SCREENSAVER_PATH_LEGACY}: {err}");
        let _ = connection
            .object_server()
            .remove::<ScreenSaverService, _>(SCREENSAVER_PATH_PRIMARY)
            .await;
        return None;
    }

    let bus_name = WellKnownName::from_static_str_unchecked(SCREENSAVER_BUS_NAME);
    match connection
        .request_name_with_flags(bus_name, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            info!(
                "exported {SCREENSAVER_BUS_NAME} at {SCREENSAVER_PATH_PRIMARY} and {SCREENSAVER_PATH_LEGACY}"
            );
            Some((state, name_owner_stream))
        }
        Ok(reply) => {
            info!(
                "skipping {SCREENSAVER_BUS_NAME} export: well-known name already owned ({reply:?})"
            );
            remove_screensaver_paths(connection).await;
            None
        }
        Err(err) => {
            warn!("failed to claim {SCREENSAVER_BUS_NAME} on session bus: {err}");
            remove_screensaver_paths(connection).await;
            None
        }
    }
}

#[cfg(feature = "dbus")]
async fn remove_screensaver_paths(connection: &Connection) {
    let _ = connection
        .object_server()
        .remove::<ScreenSaverService, _>(SCREENSAVER_PATH_PRIMARY)
        .await;
    let _ = connection
        .object_server()
        .remove::<ScreenSaverService, _>(SCREENSAVER_PATH_LEGACY)
        .await;
}

/// Consume a pre-subscribed `org.freedesktop.DBus.NameOwnerChanged` stream and automatically
/// release all `ScreenSaver` cookies owned by any unique sender that disconnects.
#[cfg(feature = "dbus")]
pub async fn watch_name_owner_changes(
    mut stream: NameOwnerChangedStream,
    state: Arc<Mutex<ScreenSaverState>>,
    event_tx: CalloopSender<DbusEvent>,
) {
    while let Some(signal) = stream.next().await {
        let Ok(args) = signal.args() else {
            continue;
        };
        let Some(departed) = departed_unique_owner(
            args.name.as_str(),
            args.old_owner.as_ref().map(|owner| owner.as_str()),
            args.new_owner.as_ref().map(|owner| owner.as_str()),
        ) else {
            continue;
        };

        let (released, transition) = {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.release_owner(departed)
        };
        if released > 0 {
            debug!(
                "released {released} ScreenSaver inhibitor(s) for disconnected sender {departed:?}"
            );
        }
        if let Some(inhibited) = transition {
            let _ = event_tx.send(DbusEvent::ScreenSaverInhibited(inhibited));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn inhibit_uninhibit_lifecycle_and_transitions_across_senders() {
        let mut state = ScreenSaverState::default();
        assert!(!state.is_inhibited());
        assert_eq!(state.active_count(), 0);

        let (c1, t1) = state.inhibit(":1.10", "firefox", "video playback");
        assert_ne!(c1, 0);
        assert_eq!(t1, Some(true));
        assert!(state.is_inhibited());
        assert_eq!(state.active_count(), 1);

        let (c2, t2) = state.inhibit(":1.20", "steam", "game running");
        assert_ne!(c2, 0);
        assert_ne!(c1, c2);
        assert_eq!(t2, None);
        assert!(state.is_inhibited());
        assert_eq!(state.active_count(), 2);

        // Removing first cookie keeps inhibition active.
        assert_eq!(state.uninhibit(c1), (true, None));
        assert!(state.is_inhibited());
        assert_eq!(state.active_count(), 1);

        // Removing already-removed cookie is a clean no-op.
        assert_eq!(state.uninhibit(c1), (false, None));
        assert!(state.is_inhibited());

        // Removing last cookie transitions true -> false.
        assert_eq!(state.uninhibit(c2), (true, Some(false)));
        assert!(!state.is_inhibited());
        assert_eq!(state.active_count(), 0);
    }

    #[test]
    fn unknown_cookie_uninhibit_is_clean_noop() {
        let mut state = ScreenSaverState::default();
        assert_eq!(state.uninhibit(0), (false, None));
        assert_eq!(state.uninhibit(999), (false, None));
        assert!(!state.is_inhibited());
        assert_eq!(state.active_count(), 0);
    }

    #[test]
    fn release_owner_cleans_up_crashed_sender_cookies() {
        let mut state = ScreenSaverState::default();
        let (_c1, t1) = state.inhibit(":1.42", "vlc", "movie");
        assert_eq!(t1, Some(true));
        let (_c2, t2) = state.inhibit(":1.42", "vlc", "second stream");
        assert_eq!(t2, None);
        let (c3, t3) = state.inhibit(":1.99", "obs", "recording");
        assert_eq!(t3, None);

        // Unrelated disconnect does nothing.
        assert_eq!(state.release_owner(":1.77"), (0, None));
        assert_eq!(state.active_count(), 3);

        // Disconnecting :1.42 releases both of its cookies, while :1.99 keeps inhibition active.
        assert_eq!(state.release_owner(":1.42"), (2, None));
        assert!(state.is_inhibited());
        assert_eq!(state.active_count(), 1);

        // Disconnecting :1.99 releases the last cookie and transitions true -> false.
        assert_eq!(state.release_owner(":1.99"), (1, Some(false)));
        assert!(!state.is_inhibited());
        assert_eq!(state.active_count(), 0);

        // Subsequent explicit UnInhibit on the already-released cookie is a no-op.
        assert_eq!(state.uninhibit(c3), (false, None));
    }

    #[test]
    fn cookie_allocation_wraps_skipping_zero_and_active_cookies() {
        let mut state = ScreenSaverState {
            next_cookie: u32::MAX - 1,
            inhibitors: HashMap::new(),
        };
        let (c1, _) = state.inhibit(":1.1", "app", "r1");
        assert_eq!(c1, u32::MAX);

        // Next wraps past 0 -> 1.
        let (c2, _) = state.inhibit(":1.1", "app", "r2");
        assert_eq!(c2, 1);

        // Force wrap-around collision with active cookie 1 -> skips 0 and 1, allocates 2.
        state.next_cookie = u32::MAX;
        let (c3, _) = state.inhibit(":1.1", "app", "r3");
        assert_eq!(c3, 2);
    }

    #[test]
    fn shared_state_allows_cross_path_inhibit_and_uninhibit() {
        let shared = Arc::new(Mutex::new(ScreenSaverState::default()));
        let primary_handle = Arc::clone(&shared);
        let legacy_handle = Arc::clone(&shared);

        // Inhibit via primary path handle, uninhibit via legacy path handle.
        let (cookie, t1) =
            primary_handle
                .lock()
                .unwrap()
                .inhibit(":1.5", "chromium", "playing media");
        assert_eq!(t1, Some(true));

        let (removed, t2) = legacy_handle.lock().unwrap().uninhibit(cookie);
        assert!(removed);
        assert_eq!(t2, Some(false));
        assert!(!shared.lock().unwrap().is_inhibited());
    }

    #[test]
    fn departed_unique_owner_ignores_well_known_name_release_and_matches_unique_disconnect() {
        let mut state = ScreenSaverState::default();
        let (_cookie, t1) = state.inhibit(":1.42", "firefox", "video playback");
        assert_eq!(t1, Some(true));

        // Live client `:1.42` releasing a well-known name (e.g. MPRIS) must NOT revoke its cookie.
        assert_eq!(
            departed_unique_owner(
                "org.mpris.MediaPlayer2.firefox.instance_1_42",
                Some(":1.42"),
                None
            ),
            None
        );
        assert_eq!(
            departed_unique_owner(
                "org.mpris.MediaPlayer2.firefox.instance_1_42",
                Some(":1.42"),
                Some("")
            ),
            None
        );
        // Connecting or transferring ownership must also be ignored.
        assert_eq!(departed_unique_owner(":1.42", None, Some(":1.42")), None);
        assert_eq!(
            departed_unique_owner("org.example.Service", Some(":1.42"), Some(":1.99")),
            None
        );
        assert!(state.is_inhibited());

        // Unique bus name disappearing indicates actual client disconnect and releases its cookies.
        let departed = departed_unique_owner(":1.42", Some(":1.42"), None)
            .expect("unique name departure must be reported");
        assert_eq!(departed, ":1.42");
        assert_eq!(state.release_owner(departed), (1, Some(false)));
        assert!(!state.is_inhibited());
    }
}
