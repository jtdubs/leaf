//! `org.freedesktop.login1` lid-state startup & post-suspend reconciliation.
//!
//! Queries `org.freedesktop.login1.Manager.LidClosed` on startup (covering docked boots with the
//! lid already shut) and subscribes to `PrepareForSleep(bool)` on the system bus to re-query
//! `LidClosed` upon system resume (`PrepareForSleep(false)`), preventing lid-state drift when the
//! lid is opened or closed while suspended.

#[cfg(feature = "dbus")]
use calloop::channel::Sender as CalloopSender;
#[cfg(feature = "dbus")]
use futures_lite::StreamExt;
#[cfg(feature = "dbus")]
use tracing::{debug, warn};
#[cfg(feature = "dbus")]
use zbus::proxy::CacheProperties;
#[cfg(feature = "dbus")]
use zbus::{Connection, Error};

#[cfg(feature = "dbus")]
use super::DbusEvent;

/// Reason an `org.freedesktop.login1` lid-state reading was emitted to the compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LidStateReason {
    /// Initial startup query against `org.freedesktop.login1.Manager.LidClosed`.
    Startup,
    /// Post-resume re-query triggered by `org.freedesktop.login1.Manager.PrepareForSleep(false)`.
    Resume,
}

/// Reconcile a `login1` lid-state reading against the compositor's last known lid state.
///
/// Returns `Some(closed)` when a `switches.lid_close` (`true`) or `switches.lid_open` (`false`)
/// binding should be dispatched, or `None` when the event is redundant or suppressed:
/// - `Startup`:
///   - `closed == true`: if `last_known != Some(true)`, updates `*last_known = Some(true)` and
///     returns `Some(true)` (handles docked boots with the lid already shut).
///   - `closed == false`: records `last_known.get_or_insert(false)` without clobbering an earlier
///     live `libinput` event and never dispatches `lid_open` (avoids spurious dispatches on
///     desktops and normal open-lid boots).
/// - `Resume`:
///   - If `last_known != Some(closed)`, updates `*last_known = Some(closed)` and returns
///     `Some(closed)`. Otherwise returns `None` to prevent duplicate dispatches.
#[must_use]
pub fn reconcile_login1_lid_state(
    last_known: &mut Option<bool>,
    closed: bool,
    reason: LidStateReason,
) -> Option<bool> {
    match reason {
        LidStateReason::Startup => {
            if closed {
                if *last_known != Some(true) {
                    *last_known = Some(true);
                    return Some(true);
                }
            } else {
                let _ = last_known.get_or_insert(false);
            }
            None
        }
        LidStateReason::Resume => {
            if *last_known != Some(closed) {
                *last_known = Some(closed);
                Some(closed)
            } else {
                None
            }
        }
    }
}

#[cfg(feature = "dbus")]
#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
pub(super) trait Login1Manager {
    #[zbus(property)]
    fn lid_closed(&self) -> zbus::Result<bool>;

    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
}

#[cfg(feature = "dbus")]
fn is_login1_unavailable_error(err: &Error) -> bool {
    matches!(
        err,
        Error::MethodError(name, _, _)
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
                    | "org.freedesktop.DBus.Error.UnknownObject"
                    | "org.freedesktop.DBus.Error.UnknownInterface"
                    | "org.freedesktop.DBus.Error.UnknownProperty"
            )
    )
}

/// Subscribe to `org.freedesktop.login1.Manager.PrepareForSleep` and perform the initial
/// `LidClosed` startup query on the shared system bus.
///
/// Subscribing to `PrepareForSleep` *before* querying `LidClosed` guarantees no resume signal is
/// missed during startup. Returns `None` if `org.freedesktop.login1` is unavailable (e.g.
/// non-systemd or container environments) so the worker degrades gracefully.
#[cfg(feature = "dbus")]
pub(super) async fn setup_login1<'a>(
    connection: &'a Connection,
    event_tx: &CalloopSender<DbusEvent>,
) -> Option<(Login1ManagerProxy<'a>, PrepareForSleepStream)> {
    let proxy = match Login1ManagerProxy::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await
    {
        Ok(proxy) => proxy,
        Err(err) => {
            warn!("failed to create org.freedesktop.login1.Manager proxy: {err}");
            return None;
        }
    };

    let sleep_stream = match proxy.receive_prepare_for_sleep().await {
        Ok(stream) => stream,
        Err(err) => {
            warn!("failed to subscribe to org.freedesktop.login1 PrepareForSleep: {err}");
            return None;
        }
    };

    match proxy.lid_closed().await {
        Ok(closed) => {
            debug!("read org.freedesktop.login1 startup LidClosed={closed}");
            let _ = event_tx.send(DbusEvent::Login1LidState {
                closed,
                reason: LidStateReason::Startup,
            });
            Some((proxy, sleep_stream))
        }
        Err(err) if is_login1_unavailable_error(&err) => {
            debug!("org.freedesktop.login1 unavailable: {err}");
            None
        }
        Err(err) => {
            warn!("failed to query org.freedesktop.login1 LidClosed on startup: {err}");
            Some((proxy, sleep_stream))
        }
    }
}

/// Action to take for an incoming `org.freedesktop.login1.Manager.PrepareForSleep(start)` signal.
#[cfg(any(feature = "dbus", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrepareForSleepAction {
    /// Entering sleep (`start == true`): do not emit resume events.
    EnteringSleep,
    /// System resumed (`start == false`): immediately emit [`DbusEvent::SystemResumed`] and
    /// re-query `LidClosed`.
    Resumed,
}

/// Classify a `PrepareForSleep(start)` signal into its compositor action.
#[cfg(any(feature = "dbus", test))]
#[must_use]
pub(crate) const fn classify_prepare_for_sleep(start: bool) -> PrepareForSleepAction {
    if start {
        PrepareForSleepAction::EnteringSleep
    } else {
        PrepareForSleepAction::Resumed
    }
}

/// Consume a pre-subscribed `org.freedesktop.login1.Manager.PrepareForSleep` signal stream,
/// emitting [`DbusEvent::SystemResumed`] and re-querying `LidClosed` whenever the system resumes
/// (`PrepareForSleep(false)`).
#[cfg(feature = "dbus")]
pub(super) async fn watch_prepare_for_sleep(
    proxy: Login1ManagerProxy<'_>,
    mut stream: PrepareForSleepStream,
    event_tx: CalloopSender<DbusEvent>,
) {
    while let Some(signal) = stream.next().await {
        let Ok(args) = signal.args() else {
            continue;
        };
        match classify_prepare_for_sleep(args.start) {
            PrepareForSleepAction::EnteringSleep => {
                debug!("org.freedesktop.login1 PrepareForSleep(true): entering sleep");
                continue;
            }
            PrepareForSleepAction::Resumed => {
                debug!(
                    "org.freedesktop.login1 PrepareForSleep(false): resumed, notifying compositor and re-querying LidClosed"
                );
                // Emit `SystemResumed` immediately so DRM resume recovery does not wait on (or
                // fail if) `LidClosed` is slow or unavailable on desktops.
                let _ = event_tx.send(DbusEvent::SystemResumed);
                match proxy.lid_closed().await {
                    Ok(closed) => {
                        let _ = event_tx.send(DbusEvent::Login1LidState {
                            closed,
                            reason: LidStateReason::Resume,
                        });
                    }
                    Err(err) => {
                        warn!(
                            "failed to re-query org.freedesktop.login1 LidClosed after resume: {err}"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_open_on_fresh_state_records_open_without_dispatch() {
        let mut last_known = None;
        assert_eq!(
            reconcile_login1_lid_state(&mut last_known, false, LidStateReason::Startup),
            None
        );
        assert_eq!(last_known, Some(false));
    }

    #[test]
    fn startup_closed_on_fresh_state_dispatches_lid_close() {
        let mut last_known = None;
        assert_eq!(
            reconcile_login1_lid_state(&mut last_known, true, LidStateReason::Startup),
            Some(true)
        );
        assert_eq!(last_known, Some(true));
    }

    #[test]
    fn startup_closed_after_live_libinput_close_suppresses_duplicate() {
        let mut last_known = Some(true);
        assert_eq!(
            reconcile_login1_lid_state(&mut last_known, true, LidStateReason::Startup),
            None
        );
        assert_eq!(last_known, Some(true));
    }

    #[test]
    fn startup_open_after_live_libinput_close_preserves_live_state_and_suppresses_dispatch() {
        let mut last_known = Some(true);
        assert_eq!(
            reconcile_login1_lid_state(&mut last_known, false, LidStateReason::Startup),
            None
        );
        assert_eq!(last_known, Some(true));
    }

    #[test]
    fn resume_matching_last_known_state_is_noop() {
        let mut closed_state = Some(true);
        assert_eq!(
            reconcile_login1_lid_state(&mut closed_state, true, LidStateReason::Resume),
            None
        );
        assert_eq!(closed_state, Some(true));

        let mut open_state = Some(false);
        assert_eq!(
            reconcile_login1_lid_state(&mut open_state, false, LidStateReason::Resume),
            None
        );
        assert_eq!(open_state, Some(false));
    }

    #[test]
    fn resume_closed_from_open_or_unknown_dispatches_lid_close() {
        let mut open_state = Some(false);
        assert_eq!(
            reconcile_login1_lid_state(&mut open_state, true, LidStateReason::Resume),
            Some(true)
        );
        assert_eq!(open_state, Some(true));

        let mut unknown_state = None;
        assert_eq!(
            reconcile_login1_lid_state(&mut unknown_state, true, LidStateReason::Resume),
            Some(true)
        );
        assert_eq!(unknown_state, Some(true));
    }

    #[test]
    fn resume_open_from_closed_dispatches_lid_open() {
        let mut closed_state = Some(true);
        assert_eq!(
            reconcile_login1_lid_state(&mut closed_state, false, LidStateReason::Resume),
            Some(false)
        );
        assert_eq!(closed_state, Some(false));
    }

    #[test]
    fn prepare_for_sleep_classification_distinguishes_sleep_and_resume() {
        assert_eq!(
            classify_prepare_for_sleep(true),
            PrepareForSleepAction::EnteringSleep
        );
        assert_eq!(
            classify_prepare_for_sleep(false),
            PrepareForSleepAction::Resumed
        );
    }
}
