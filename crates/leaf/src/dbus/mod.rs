//! Feature-gated (`dbus`), non-blocking D-Bus integration backed by a single `async-io`
//! background worker thread bridged to the compositor's `calloop` event loop.
//!
//! The worker owns one shared session-bus connection (`systemd1`, and future session services)
//! and one shared system-bus connection (future `locale1` / `login1` services). If either bus
//! is unreachable, the worker logs once and degrades gracefully to a no-op.

#[cfg(feature = "dbus")]
pub mod systemd;

/// Asynchronous events emitted by the background D-Bus worker into the compositor's `calloop`
/// event loop.
#[derive(Debug)]
pub enum DbusEvent {}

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

    use super::{DbusCommand, DbusEvent, systemd};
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
        _event_tx: CalloopSender<DbusEvent>,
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
}
