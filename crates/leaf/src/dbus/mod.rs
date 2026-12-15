//! Feature-gated (`dbus`), non-blocking D-Bus integration backed by a single `async-io`
//! background worker thread bridged to the compositor's `calloop` event loop.
//!
//! The worker owns one shared session-bus connection (`systemd1` transient `.scope` isolation,
//! `org.freedesktop.ScreenSaver` idle inhibition, and future session services) and one shared
//! system-bus connection (`org.freedesktop.locale1` XKB fallback, `org.freedesktop.login1`
//! lid/suspend reconciliation, and future system services). If either bus is unreachable, the
//! worker logs once and degrades gracefully to a no-op.

pub mod locale;
pub mod login1;
pub mod screensaver;
#[cfg(feature = "dbus")]
pub mod systemd;

pub use locale::LocaleXkbDefaults;
pub use login1::LidStateReason;

/// Asynchronous events emitted by the background D-Bus worker into the compositor's `calloop`
/// event loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbusEvent {
    /// One-shot XKB keyboard defaults read from `org.freedesktop.locale1` on the system bus.
    Locale1Xkb(LocaleXkbDefaults),
    /// Aggregate `org.freedesktop.ScreenSaver` idle-inhibition state transitioned.
    ScreenSaverInhibited(bool),
    /// Laptop lid state queried from `org.freedesktop.login1.Manager.LidClosed` on startup or
    /// after system resume (`PrepareForSleep(false)`).
    Login1LidState {
        closed: bool,
        reason: LidStateReason,
    },
    /// System resumed from sleep (`org.freedesktop.login1.Manager.PrepareForSleep(false)`).
    ///
    /// Emitted unconditionally on resume even when `LidClosed` is unavailable (e.g. desktops) so
    /// the bare-metal DRM backend can recover surface/buffer/VBlank/gamma state when systemd
    /// resumes directly onto `leaf`'s active VT without a `libseat` pause/activate cycle.
    SystemResumed,
}

/// Commands sent non-blockingly from the compositor main thread to the background D-Bus worker.
#[cfg(feature = "dbus")]
#[derive(Debug)]
pub enum DbusCommand {
    /// Request `systemd --user` to move `pid` into a transient `.scope` unit under `app.slice`.
    StartTransientScope { pid: u32, app_name: String },
}

#[cfg(feature = "dbus")]
mod imp {
    use std::thread::{self, JoinHandle};

    use async_channel::{Receiver, Sender, TrySendError};
    use calloop::LoopHandle;
    use calloop::channel::{self, Event as ChannelEvent, Sender as CalloopSender};
    use futures_lite::future;
    use tracing::{debug, info, warn};
    use zbus::Connection;
    #[cfg(test)]
    use zbus::connection::Builder as ConnectionBuilder;

    use super::{DbusCommand, DbusEvent, locale, login1, screensaver, systemd};
    use crate::state::LeafState;

    /// Bounded capacity for fire-and-forget compositor -> D-Bus worker commands.
    const DBUS_COMMAND_CHANNEL_CAPACITY: usize = 64;

    enum BusTarget {
        Session,
        System,
        #[cfg(test)]
        Address(String),
    }

    struct BusTargets {
        session: BusTarget,
        system: BusTarget,
    }

    /// Handle to the background D-Bus worker thread.
    ///
    /// Dropping [`DbusBridge`] signals the worker to cancel any in-flight D-Bus work immediately
    /// and joins its thread cleanly.
    pub struct DbusBridge {
        cmd_tx: Option<Sender<DbusCommand>>,
        shutdown_tx: Option<Sender<()>>,
        worker: Option<JoinHandle<()>>,
    }

    impl DbusBridge {
        /// Spawn the background D-Bus worker and register its `calloop` event channel.
        ///
        /// Connection failures to the session or system bus are non-fatal and degrade
        /// gracefully to no-ops inside the worker thread.
        #[must_use]
        pub fn start(loop_handle: &LoopHandle<'static, LeafState>) -> Self {
            Self::start_with_targets(
                loop_handle,
                BusTargets {
                    session: BusTarget::Session,
                    system: BusTarget::System,
                },
            )
        }

        /// Test helper that connects the worker to explicit D-Bus addresses instead of the
        /// host session/system buses.
        #[cfg(test)]
        pub(crate) fn start_with_addresses(
            loop_handle: &LoopHandle<'static, LeafState>,
            session_address: impl Into<String>,
            system_address: impl Into<String>,
        ) -> Self {
            Self::start_with_targets(
                loop_handle,
                BusTargets {
                    session: BusTarget::Address(session_address.into()),
                    system: BusTarget::Address(system_address.into()),
                },
            )
        }

        fn start_with_targets(
            loop_handle: &LoopHandle<'static, LeafState>,
            targets: BusTargets,
        ) -> Self {
            let (event_tx, event_rx) = channel::channel::<DbusEvent>();
            if let Err(err) = loop_handle.insert_source(event_rx, |event, (), state| {
                if let ChannelEvent::Msg(msg) = event {
                    state.handle_dbus_event(msg);
                }
            }) {
                warn!("failed to register D-Bus event channel on calloop: {err}");
            }

            let (cmd_tx, cmd_rx) =
                async_channel::bounded::<DbusCommand>(DBUS_COMMAND_CHANNEL_CAPACITY);
            let (shutdown_tx, shutdown_rx) = async_channel::bounded::<()>(1);
            let worker =
                match thread::Builder::new()
                    .name("leaf-dbus".to_string())
                    .spawn(move || {
                        async_io::block_on(async move {
                            future::or(
                                async {
                                    let _ = shutdown_rx.recv().await;
                                    debug!("D-Bus worker received shutdown signal");
                                },
                                run_worker(targets, cmd_rx, event_tx),
                            )
                            .await;
                        });
                    }) {
                    Ok(handle) => Some(handle),
                    Err(err) => {
                        warn!(
                            "failed to spawn D-Bus worker thread (continuing without D-Bus): {err}"
                        );
                        None
                    }
                };

            Self {
                cmd_tx: worker.as_ref().map(|_| cmd_tx),
                shutdown_tx: worker.as_ref().map(|_| shutdown_tx),
                worker,
            }
        }

        /// Queue a non-blocking request to place `pid` into a transient systemd user `.scope`.
        pub fn start_transient_scope(&self, pid: u32, app_name: impl Into<String>) {
            self.send_command(DbusCommand::StartTransientScope {
                pid,
                app_name: app_name.into(),
            });
        }

        fn send_command(&self, cmd: DbusCommand) {
            let Some(ref cmd_tx) = self.cmd_tx else {
                return;
            };
            if let Err(err) = cmd_tx.try_send(cmd) {
                match err {
                    TrySendError::Closed(_) => {
                        debug!("D-Bus worker unavailable; dropping command");
                    }
                    TrySendError::Full(_) => {
                        warn!("D-Bus command channel full; dropping command");
                    }
                }
            }
        }
    }

    impl Drop for DbusBridge {
        fn drop(&mut self) {
            if let Some(shutdown_tx) = self.shutdown_tx.take() {
                let _ = shutdown_tx.try_send(());
                shutdown_tx.close();
            }
            if let Some(cmd_tx) = self.cmd_tx.take() {
                cmd_tx.close();
            }
            if let Some(worker) = self.worker.take()
                && let Err(err) = worker.join()
            {
                warn!("D-Bus worker thread panicked during shutdown: {err:?}");
            }
        }
    }

    async fn connect_bus(target: &BusTarget) -> zbus::Result<Connection> {
        match target {
            BusTarget::Session => Connection::session().await,
            BusTarget::System => Connection::system().await,
            #[cfg(test)]
            BusTarget::Address(addr) => ConnectionBuilder::address(addr.as_str())?.build().await,
        }
    }

    async fn run_worker(
        targets: BusTargets,
        cmd_rx: Receiver<DbusCommand>,
        event_tx: CalloopSender<DbusEvent>,
    ) {
        let (session_res, system_res) =
            future::zip(connect_bus(&targets.session), connect_bus(&targets.system)).await;

        let session = match session_res {
            Ok(conn) => {
                info!("connected to D-Bus session bus");
                Some(conn)
            }
            Err(err) => {
                warn!(
                    "D-Bus session bus unavailable (continuing without session D-Bus integrations): {err}"
                );
                None
            }
        };

        let system = match system_res {
            Ok(conn) => {
                info!("connected to D-Bus system bus");
                Some(conn)
            }
            Err(err) => {
                warn!(
                    "D-Bus system bus unavailable (continuing without system D-Bus integrations): {err}"
                );
                None
            }
        };

        if session.is_none() && system.is_none() {
            debug!("neither session nor system D-Bus is available; exiting D-Bus worker");
            return;
        }

        let locale_init = async {
            if let Some(ref conn) = system
                && let Some(defaults) = locale::read_locale1_xkb(conn).await
            {
                let _ = event_tx.send(DbusEvent::Locale1Xkb(defaults));
            }
        };

        let login1_init = async {
            if let Some(ref conn) = system {
                login1::setup_login1(conn, &event_tx).await
            } else {
                None
            }
        };

        let screensaver_init = async {
            if let Some(ref conn) = session {
                screensaver::setup_screensaver(conn, event_tx.clone()).await
            } else {
                None
            }
        };

        let (((), login1_handle), screensaver_handle) =
            future::zip(future::zip(locale_init, login1_init), screensaver_init).await;

        let cmd_loop = async {
            while let Ok(cmd) = cmd_rx.recv().await {
                match cmd {
                    DbusCommand::StartTransientScope { pid, app_name } => {
                        if let Some(ref conn) = session {
                            systemd::start_transient_scope(conn, pid, &app_name).await;
                        } else {
                            debug!(
                                "skipping transient systemd scope for '{app_name}' (pid {pid}): session bus unavailable"
                            );
                        }
                    }
                }
            }
        };

        let ss_watcher = async {
            if let Some((ss_state, ss_stream)) = screensaver_handle {
                screensaver::watch_name_owner_changes(ss_stream, ss_state, event_tx.clone()).await;
            }
            future::pending::<()>().await;
        };

        let login1_watcher = async {
            if let Some((login1_proxy, sleep_stream)) = login1_handle {
                login1::watch_prepare_for_sleep(login1_proxy, sleep_stream, event_tx.clone()).await;
            }
            future::pending::<()>().await;
        };

        future::or(cmd_loop, future::or(ss_watcher, login1_watcher)).await;
    }
}

#[cfg(not(feature = "dbus"))]
mod imp {
    use calloop::LoopHandle;
    use tracing::debug;

    use crate::state::LeafState;

    /// Zero-overhead no-op D-Bus bridge stub compiled when the `dbus` Cargo feature is disabled.
    #[derive(Debug, Default)]
    pub struct DbusBridge;

    impl DbusBridge {
        /// No-op constructor when compiled without `dbus` support.
        #[must_use]
        pub fn start(_loop_handle: &LoopHandle<'static, LeafState>) -> Self {
            debug!("D-Bus support disabled at compile time (--no-default-features)");
            Self
        }

        /// No-op when compiled without `dbus` support.
        pub fn start_transient_scope(&self, _pid: u32, _app_name: impl Into<String>) {}
    }
}

pub use imp::DbusBridge;

#[cfg(test)]
mod tests {
    use leaf_config::Config;

    use crate::backend;
    use crate::backend::headless::HeadlessCompositor;

    #[test]
    fn headless_compositor_and_non_session_services_never_start_dbus_bridge() {
        let mut config = Config::default();
        config.xwayland.enabled = false;
        let mut comp = HeadlessCompositor::new(config);
        assert!(
            comp.state().dbus.is_none(),
            "HeadlessCompositor must remain isolated from host D-Bus"
        );
        assert!(!comp.state().manages_user_session);

        backend::start_session_services(comp.state_mut());
        assert!(
            comp.state().dbus.is_none(),
            "start_session_services must not start DbusBridge when manages_user_session is false"
        );
    }

    #[cfg(feature = "dbus")]
    #[test]
    fn unreachable_buses_degrade_gracefully_and_shut_down_cleanly() {
        use std::time::{Duration, Instant};

        use super::DbusBridge;

        let mut comp = HeadlessCompositor::new(Config::default());
        let invalid_session = "unix:path=/nonexistent/leaf-test-dbus-session.sock";
        let invalid_system = "unix:path=/nonexistent/leaf-test-dbus-system.sock";

        let start_time = Instant::now();
        let bridge = DbusBridge::start_with_addresses(
            &comp.state().loop_handle,
            invalid_session,
            invalid_system,
        );

        // Sending commands must never block or panic even when both buses are unreachable.
        bridge.start_transient_scope(4242, "/usr/bin/alacritty");
        bridge.start_transient_scope(9999, "firefox");

        // Dropping must cleanly join the worker thread without hanging.
        drop(bridge);
        comp.dispatch();

        assert!(
            start_time.elapsed() < Duration::from_secs(5),
            "D-Bus worker failed to degrade and shut down promptly"
        );
    }

    #[cfg(feature = "dbus")]
    #[test]
    fn drop_cancels_stalled_bus_handshake_promptly() {
        use std::env;
        use std::fs;
        use std::os::unix::net::UnixListener;
        use std::process;
        use std::sync::mpsc;
        use std::thread;
        use std::time::{Duration, Instant};

        use super::DbusBridge;

        let sock_path = env::temp_dir().join(format!(
            "leaf-test-stalled-dbus-{}-{:?}.sock",
            process::id(),
            thread::current().id()
        ));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).expect("bind test UnixListener");

        // Accept the worker's connection and intentionally hold it open without responding
        // to the D-Bus SASL handshake so `connect_bus` stalls indefinitely unless canceled.
        let (connected_tx, connected_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let _ = connected_tx.send(());
                let _ = release_rx.recv();
                drop(stream);
            }
        });

        let mut comp = HeadlessCompositor::new(Config::default());
        let stalled_addr = format!("unix:path={}", sock_path.display());
        let invalid_system = "unix:path=/nonexistent/leaf-test-dbus-system.sock";
        let bridge = DbusBridge::start_with_addresses(
            &comp.state().loop_handle,
            stalled_addr,
            invalid_system,
        );

        connected_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("D-Bus worker should connect to test UnixListener");

        let drop_start = Instant::now();
        drop(bridge);
        let drop_elapsed = drop_start.elapsed();
        comp.dispatch();

        let _ = release_tx.send(());
        let _ = server.join();
        let _ = fs::remove_file(&sock_path);

        assert!(
            drop_elapsed < Duration::from_secs(1),
            "DbusBridge::drop blocked for {drop_elapsed:?} on stalled handshake"
        );
    }

    #[test]
    fn locale1_event_applies_fallback_and_reload_reverts_when_override_removed() {
        use super::{DbusEvent, LocaleXkbDefaults};
        use crate::config_reload;
        use crate::input::keybinds;

        let mut config = Config::default();
        config.xwayland.enabled = false;
        let mut comp = HeadlessCompositor::new(config);

        // Deliver locale1 defaults (`de`) when KDL has no explicit layout.
        comp.state_mut()
            .handle_dbus_event(DbusEvent::Locale1Xkb(LocaleXkbDefaults {
                layout: Some("de".to_string()),
                model: None,
                variant: None,
                options: None,
            }));
        let snap = keybinds::snapshot_inputs(comp.state_mut());
        assert!(
            snap.keyboard
                .active_layout_name
                .to_ascii_lowercase()
                .contains("german"),
            "expected locale1 fallback layout 'German', got {:?}",
            snap.keyboard.active_layout_name
        );

        // Reload with an explicit KDL layout (`us`) -> overrides locale1.
        let mut override_cfg = Config::default();
        override_cfg.xwayland.enabled = false;
        override_cfg.input.keyboard.xkb_layout = Some("us".to_string());
        config_reload::apply_config(comp.state_mut(), override_cfg)
            .expect("reload with explicit us layout should succeed");
        let snap = keybinds::snapshot_inputs(comp.state_mut());
        assert!(
            snap.keyboard
                .active_layout_name
                .to_ascii_lowercase()
                .contains("english"),
            "expected explicit KDL layout 'English', got {:?}",
            snap.keyboard.active_layout_name
        );

        // Reload removing explicit KDL override -> reverts cleanly to locale1 (`de`).
        let mut reverted_cfg = Config::default();
        reverted_cfg.xwayland.enabled = false;
        config_reload::apply_config(comp.state_mut(), reverted_cfg)
            .expect("reload reverting to locale1 should succeed");
        let snap = keybinds::snapshot_inputs(comp.state_mut());
        assert!(
            snap.keyboard
                .active_layout_name
                .to_ascii_lowercase()
                .contains("german"),
            "expected reverted locale1 layout 'German', got {:?}",
            snap.keyboard.active_layout_name
        );
    }

    #[test]
    fn dbus_screensaver_inhibit_folds_into_idle_state_and_respects_session_lock() {
        use super::DbusEvent;
        use crate::state::SessionLockState;

        let mut config = Config::default();
        config.xwayland.enabled = false;
        let mut comp = HeadlessCompositor::new(config);

        assert!(!comp.state().dbus_screensaver_inhibited);
        assert!(!comp.state().compute_idle_inhibited());

        // D-Bus ScreenSaver inhibit activates idle inhibition while unlocked.
        comp.state_mut()
            .handle_dbus_event(DbusEvent::ScreenSaverInhibited(true));
        assert!(comp.state().dbus_screensaver_inhibited);
        assert!(comp.state().compute_idle_inhibited());

        // Session lock must prevent D-Bus ScreenSaver inhibitors from blocking screen blanking.
        comp.state_mut().session_lock = SessionLockState::LockedClientDied;
        comp.state_mut().update_idle_inhibit_state();
        assert!(comp.state().dbus_screensaver_inhibited);
        assert!(!comp.state().compute_idle_inhibited());

        // Unlocking restores D-Bus ScreenSaver inhibition while the cookie is still held.
        comp.state_mut().session_lock = SessionLockState::Unlocked;
        comp.state_mut().update_idle_inhibit_state();
        assert!(comp.state().compute_idle_inhibited());

        // Releasing all D-Bus ScreenSaver inhibitors clears idle inhibition.
        comp.state_mut()
            .handle_dbus_event(DbusEvent::ScreenSaverInhibited(false));
        assert!(!comp.state().dbus_screensaver_inhibited);
        assert!(!comp.state().compute_idle_inhibited());
    }

    #[test]
    fn login1_lid_reconciliation_dispatches_and_suppresses_via_leaf_state() {
        use leaf_ipc::ShellAction;
        use smithay::backend::input::{Switch, SwitchState};

        use super::{DbusEvent, LidStateReason};
        use crate::input;

        let mut config = Config::default();
        config.xwayland.enabled = false;
        config.switches.lid_close = Some(ShellAction::OutputDisable {
            name: "eDP-1".to_string(),
        });
        config.switches.lid_open = Some(ShellAction::OutputEnable {
            name: "eDP-1".to_string(),
        });

        // 1. Open-lid / desktop startup: records Some(false) without dispatching lid_open.
        let mut comp_open = HeadlessCompositor::new(config.clone());
        assert_eq!(comp_open.state().last_known_lid_closed, None);
        comp_open
            .state_mut()
            .handle_dbus_event(DbusEvent::Login1LidState {
                closed: false,
                reason: LidStateReason::Startup,
            });
        assert_eq!(comp_open.state().last_known_lid_closed, Some(false));
        assert!(
            !comp_open
                .state()
                .output_enabled_overrides
                .contains_key("eDP-1"),
            "Startup(false) must never spuriously dispatch lid_open"
        );

        // Resume with lid closed transitions false -> true and dispatches lid_close.
        comp_open
            .state_mut()
            .handle_dbus_event(DbusEvent::Login1LidState {
                closed: true,
                reason: LidStateReason::Resume,
            });
        assert_eq!(comp_open.state().last_known_lid_closed, Some(true));
        assert_eq!(
            comp_open.state().output_enabled_overrides.get("eDP-1"),
            Some(&false)
        );

        // Duplicate Resume(true) is a no-op.
        comp_open.state_mut().output_enabled_overrides.clear();
        comp_open
            .state_mut()
            .handle_dbus_event(DbusEvent::Login1LidState {
                closed: true,
                reason: LidStateReason::Resume,
            });
        assert!(
            !comp_open
                .state()
                .output_enabled_overrides
                .contains_key("eDP-1"),
            "duplicate Resume(true) must not re-dispatch lid_close"
        );

        // Resume with lid open transitions true -> false and dispatches lid_open.
        comp_open
            .state_mut()
            .handle_dbus_event(DbusEvent::Login1LidState {
                closed: false,
                reason: LidStateReason::Resume,
            });
        assert_eq!(comp_open.state().last_known_lid_closed, Some(false));
        assert_eq!(
            comp_open.state().output_enabled_overrides.get("eDP-1"),
            Some(&true)
        );

        // 2. Docked closed-lid startup: dispatches lid_close immediately.
        let mut comp_closed = HeadlessCompositor::new(config.clone());
        comp_closed
            .state_mut()
            .handle_dbus_event(DbusEvent::Login1LidState {
                closed: true,
                reason: LidStateReason::Startup,
            });
        assert_eq!(comp_closed.state().last_known_lid_closed, Some(true));
        assert_eq!(
            comp_closed.state().output_enabled_overrides.get("eDP-1"),
            Some(&false)
        );

        // 3. Live libinput toggle takes precedence over late login1 Startup events.
        let mut comp_live = HeadlessCompositor::new(config);
        input::handle_switch_toggle(comp_live.state_mut(), Switch::Lid, SwitchState::On);
        assert_eq!(comp_live.state().last_known_lid_closed, Some(true));
        assert_eq!(
            comp_live.state().output_enabled_overrides.get("eDP-1"),
            Some(&false)
        );

        comp_live.state_mut().output_enabled_overrides.clear();
        comp_live
            .state_mut()
            .handle_dbus_event(DbusEvent::Login1LidState {
                closed: true,
                reason: LidStateReason::Startup,
            });
        assert!(
            !comp_live
                .state()
                .output_enabled_overrides
                .contains_key("eDP-1"),
            "late Startup(true) must not duplicate live libinput lid_close"
        );

        comp_live
            .state_mut()
            .handle_dbus_event(DbusEvent::Login1LidState {
                closed: false,
                reason: LidStateReason::Startup,
            });
        assert_eq!(comp_live.state().last_known_lid_closed, Some(true));
        assert!(
            !comp_live
                .state()
                .output_enabled_overrides
                .contains_key("eDP-1"),
            "late Startup(false) must not clobber live libinput state or dispatch lid_open"
        );
    }

    #[test]
    fn system_resumed_event_sets_pending_flag_and_is_safe_noop_on_headless() {
        use super::DbusEvent;

        let mut config = Config::default();
        config.xwayland.enabled = false;
        let mut comp = HeadlessCompositor::new(config);

        assert!(!comp.state().pending_system_resume);
        comp.state_mut().handle_dbus_event(DbusEvent::SystemResumed);
        assert!(comp.state().pending_system_resume);

        // Dispatching on a non-udev (headless) compositor must remain a safe no-op.
        comp.dispatch();
        assert!(comp.state().running);
    }
}
