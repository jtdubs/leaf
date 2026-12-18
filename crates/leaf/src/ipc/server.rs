//! Non-blocking `calloop`-driven Unix domain socket NDJSON IPC server.
//!
//! Handles `Request::Query`, `Request::Action`, and `Request::Subscribe` with
//! bounded per-subscriber outbound queues so slow or wedged subscribers are
//! evicted cleanly without stalling Wayland event dispatch.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::mem;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use calloop::generic::Generic;
use calloop::{
    EventSource, Interest, Mode, Poll, PostAction, Readiness, RegistrationToken, Token,
    TokenFactory,
};
use leaf_ipc::{EventKind, IpcEvent, Query, Request, Response, ResponseData};
use smithay::reexports::rustix::event::{self as rustix_event, PollFd, PollFlags, Timespec};
use smithay::reexports::rustix::net::sockopt;
use smithay::reexports::rustix::process as rustix_process;
use tracing::{debug, info, warn};

use crate::backend::output_config;
use crate::input;
use crate::state::LeafState;

/// Default maximum buffered outbound bytes per client before eviction (64 KiB).
pub const DEFAULT_MAX_SUBSCRIBER_QUEUE_BYTES: usize = 64 * 1024;

/// Default maximum queued outbound frames per client before eviction.
pub const DEFAULT_MAX_SUBSCRIBER_QUEUE_ITEMS: usize = 256;

/// Maximum concurrent connected IPC clients before new connections are rejected.
pub const MAX_IPC_CLIENTS: usize = 64;

/// Maximum new IPC connections accepted in a single event-loop tick.
const MAX_ACCEPTS_PER_TICK: usize = 16;

/// Maximum pipelined NDJSON request lines processed per client in a single tick.
const MAX_REQUESTS_PER_TICK: usize = 32;

/// Maximum single-client inbound buffer size before disconnecting a misbehaving client (1 MiB).
const MAX_READ_BUFFER_BYTES: usize = 1024 * 1024;

/// Unique identifier for a connected IPC client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IpcClientId(u64);

/// `calloop` event source wrapping a client `UnixStream` whose `Interest` can be toggled
/// in-place via `EPOLL_CTL_MOD` (`PostAction::Reregister` inside callbacks or
/// `LoopHandle::update` from outside), avoiding remove+reinsert `EEXIST` errors.
struct ClientSocketSource {
    generic: Generic<Rc<UnixStream>>,
    desired_interest: Rc<Cell<Interest>>,
}

impl ClientSocketSource {
    fn new(stream: Rc<UnixStream>, desired_interest: Rc<Cell<Interest>>) -> Self {
        let initial = desired_interest.get();
        Self {
            generic: Generic::new(stream, initial, Mode::Level),
            desired_interest,
        }
    }
}

impl EventSource for ClientSocketSource {
    type Event = Readiness;
    type Metadata = ();
    type Ret = PostAction;
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> io::Result<PostAction>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        self.generic
            .process_events(readiness, token, |r, _| Ok(callback(r, &mut ())))
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.generic.interest = self.desired_interest.get();
        self.generic.register(poll, token_factory)
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.generic.interest = self.desired_interest.get();
        self.generic.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.generic.unregister(poll)
    }
}

struct IpcClient {
    stream: Rc<UnixStream>,
    desired_interest: Rc<Cell<Interest>>,
    token: Option<RegistrationToken>,
    read_buf: Vec<u8>,
    write_queue: VecDeque<Rc<[u8]>>,
    write_offset: usize,
    queued_bytes: usize,
    subscriptions: Option<HashSet<EventKind>>,
    peer_closed: bool,
    close_after_flush: bool,
    pending_idle: bool,
}

impl IpcClient {
    fn new(stream: Rc<UnixStream>, desired_interest: Rc<Cell<Interest>>) -> Self {
        Self {
            stream,
            desired_interest,
            token: None,
            read_buf: Vec::new(),
            write_queue: VecDeque::new(),
            write_offset: 0,
            queued_bytes: 0,
            subscriptions: None,
            peer_closed: false,
            close_after_flush: false,
            pending_idle: false,
        }
    }

    fn mark_close_after_flush(&mut self) {
        self.close_after_flush = true;
        self.read_buf.clear();
    }

    fn target_interest(&self) -> Interest {
        let stop_reading = self.peer_closed || self.close_after_flush;
        match (stop_reading, !self.write_queue.is_empty()) {
            (true, true) => Interest::WRITE,
            (true, false) => Interest::EMPTY,
            (false, true) => Interest::BOTH,
            (false, false) => Interest::READ,
        }
    }

    fn enqueue_bytes_raw(&mut self, bytes: Rc<[u8]>) {
        self.queued_bytes += bytes.len();
        self.write_queue.push_back(bytes);
    }

    /// Enqueue a response frame while enforcing outbound queue byte and item caps.
    /// Returns `false` if the client's outbound queue overflowed or errored and it should be
    /// disconnected.
    fn enqueue_response(
        &mut self,
        response: &Response,
        max_bytes: usize,
        max_items: usize,
    ) -> bool {
        let bytes: Rc<[u8]> = match leaf_ipc::encode_line(response) {
            Ok(line) => Rc::from(line.into_bytes()),
            Err(err) => {
                warn!("failed to encode IPC response: {err}");
                return true;
            }
        };

        if !self.write_queue.is_empty()
            && (self.queued_bytes.saturating_add(bytes.len()) > max_bytes
                || self.write_queue.len() >= max_items)
        {
            match self.try_flush() {
                Ok(_) => {}
                Err(err) => {
                    debug!("IPC client write error while draining queue: {err}");
                    return false;
                }
            }
            if !self.write_queue.is_empty()
                && (self.queued_bytes.saturating_add(bytes.len()) > max_bytes
                    || self.write_queue.len() >= max_items)
            {
                warn!(
                    "IPC client exceeded outbound queue limit ({} bytes / {} frames queued); disconnecting",
                    self.queued_bytes,
                    self.write_queue.len()
                );
                return false;
            }
        }

        self.enqueue_bytes_raw(bytes);
        true
    }

    /// Attempt to write as much queued data as possible without blocking.
    /// Returns `Ok(true)` if the queue is now empty, `Ok(false)` if `WouldBlock` was hit,
    /// or `Err` if the peer disconnected / errored.
    fn try_flush(&mut self) -> io::Result<bool> {
        while let Some(front) = self.write_queue.front() {
            let slice = &front[self.write_offset..];
            match (&*self.stream).write(slice) {
                Ok(0) => {
                    return Err(io::Error::new(
                        ErrorKind::WriteZero,
                        "IPC client write returned 0 bytes",
                    ));
                }
                Ok(n) => {
                    self.write_offset += n;
                    self.queued_bytes = self.queued_bytes.saturating_sub(n);
                    if self.write_offset >= front.len() {
                        self.write_queue.pop_front();
                        self.write_offset = 0;
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == ErrorKind::WouldBlock => return Ok(false),
                Err(err) => return Err(err),
            }
        }
        Ok(true)
    }
}

/// Active Unix domain socket IPC server owned by [`LeafState`].
pub struct IpcServer {
    socket_path: PathBuf,
    _listener_token: RegistrationToken,
    next_client_id: u64,
    clients: HashMap<IpcClientId, IpcClient>,
    events_scratch: Vec<IpcEvent>,
    pub max_subscriber_queue_bytes: usize,
    pub max_subscriber_queue_items: usize,
}

impl IpcServer {
    /// Path to the bound Unix domain socket.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Number of currently connected IPC clients (both request and subscriber connections).
    #[must_use]
    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// Number of currently active event subscribers.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        self.clients
            .values()
            .filter(|c| c.subscriptions.is_some())
            .count()
    }

    /// Total outbound bytes currently buffered across all connected IPC clients.
    #[must_use]
    pub fn total_queued_bytes(&self) -> usize {
        self.clients.values().map(|c| c.queued_bytes).sum()
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_file(&self.socket_path)
            && err.kind() != ErrorKind::NotFound
        {
            warn!(
                "failed to remove IPC socket {}: {err}",
                self.socket_path.display()
            );
        }
    }
}

/// Bind the Unix domain socket at `socket_path` (restricted to mode `0o600`), register it on
/// `state.loop_handle`, and export `state.leaf_socket`.
pub fn start_server(state: &mut LeafState, socket_path: PathBuf) -> io::Result<PathBuf> {
    if socket_path.exists() {
        let _ = fs::remove_file(&socket_path);
    }

    let listener = UnixListener::bind(&socket_path)?;
    fs::set_permissions(&socket_path, Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;

    let listener_token = state
        .loop_handle
        .insert_source(
            Generic::new(listener, Interest::READ, Mode::Level),
            |_, listener, state| {
                accept_pending_clients(listener, state);
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| io::Error::other(err.to_string()))?;

    let path_str = socket_path.to_string_lossy().into_owned();
    info!("IPC listening on LEAF_SOCKET={path_str}");

    state.leaf_socket = Some(path_str);
    state.ipc_server = Some(IpcServer {
        socket_path: socket_path.clone(),
        _listener_token: listener_token,
        next_client_id: 1,
        clients: HashMap::new(),
        events_scratch: Vec::new(),
        max_subscriber_queue_bytes: DEFAULT_MAX_SUBSCRIBER_QUEUE_BYTES,
        max_subscriber_queue_items: DEFAULT_MAX_SUBSCRIBER_QUEUE_ITEMS,
    });

    Ok(socket_path)
}

fn verify_peer_uid(stream: &UnixStream) -> bool {
    match sockopt::socket_peercred(stream) {
        Ok(cred) => {
            let expected = rustix_process::geteuid();
            if cred.uid == expected {
                true
            } else {
                warn!(
                    "rejecting IPC connection from unauthorized peer uid {} (expected {})",
                    cred.uid.as_raw(),
                    expected.as_raw()
                );
                false
            }
        }
        Err(err) => {
            warn!(
                "failed to query IPC peer credentials (SO_PEERCRED): {err}; rejecting connection"
            );
            false
        }
    }
}

fn accept_pending_clients(listener: &UnixListener, state: &mut LeafState) {
    for _ in 0..MAX_ACCEPTS_PER_TICK {
        match listener.accept() {
            Ok((stream, _addr)) => {
                let at_cap = state
                    .ipc_server
                    .as_ref()
                    .is_some_and(|s| s.clients.len() >= MAX_IPC_CLIENTS);
                if at_cap {
                    warn!("IPC client limit ({MAX_IPC_CLIENTS}) reached; rejecting connection");
                    drop(stream);
                    continue;
                }
                if !verify_peer_uid(&stream) {
                    drop(stream);
                    continue;
                }
                if let Err(err) = stream.set_nonblocking(true) {
                    warn!("failed to set IPC client stream non-blocking: {err}");
                    continue;
                }
                register_client(state, stream);
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => break,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                warn!("IPC accept error: {err}");
                break;
            }
        }
    }
}

fn register_client(state: &mut LeafState, stream: UnixStream) {
    let stream = Rc::new(stream);
    let desired_interest = Rc::new(Cell::new(Interest::READ));
    let Some(server) = state.ipc_server.as_mut() else {
        return;
    };
    let client_id = IpcClientId(server.next_client_id);
    server.next_client_id += 1;

    let source = ClientSocketSource::new(Rc::clone(&stream), Rc::clone(&desired_interest));
    let token = match state
        .loop_handle
        .insert_source(source, move |readiness, _, state| {
            handle_client_event(state, client_id, readiness)
        }) {
        Ok(token) => token,
        Err(err) => {
            warn!("failed to register IPC client on calloop: {err}");
            return;
        }
    };

    let mut client = IpcClient::new(stream, desired_interest);
    client.token = Some(token);
    if let Some(server) = state.ipc_server.as_mut() {
        server.clients.insert(client_id, client);
    }
}

/// Remove a client from outside its own `calloop` callback (e.g., eviction during `broadcast_events`).
fn remove_client(state: &mut LeafState, client_id: IpcClientId) {
    let removed = state
        .ipc_server
        .as_mut()
        .and_then(|server| server.clients.remove(&client_id));
    if let Some(client) = removed
        && let Some(token) = client.token
    {
        state.loop_handle.remove(token);
    }
}

fn interest_eq(a: Interest, b: Interest) -> bool {
    a.readable == b.readable && a.writable == b.writable
}

/// Update a client's `calloop` interest from outside its own callback via `LoopHandle::update`.
fn update_client_interest_external(state: &mut LeafState, client_id: IpcClientId) {
    let token_to_update = state
        .ipc_server
        .as_mut()
        .and_then(|server| server.clients.get_mut(&client_id))
        .and_then(|client| {
            let target = client.target_interest();
            if !interest_eq(client.desired_interest.get(), target) {
                client.desired_interest.set(target);
                client.token
            } else {
                None
            }
        });

    if let Some(token) = token_to_update
        && let Err(err) = state.loop_handle.update(&token)
    {
        warn!("failed to update IPC client calloop interest: {err}");
        remove_client(state, client_id);
    }
}

/// Compute the `PostAction` to return from inside `client_id`'s own `calloop` callback.
fn client_callback_post_action(state: &mut LeafState, client_id: IpcClientId) -> PostAction {
    let Some(server) = state.ipc_server.as_mut() else {
        return PostAction::Remove;
    };
    let Some(client) = server.clients.get_mut(&client_id) else {
        return PostAction::Remove;
    };

    let target = client.target_interest();
    if !interest_eq(client.desired_interest.get(), target) {
        client.desired_interest.set(target);
        PostAction::Reregister
    } else {
        PostAction::Continue
    }
}

/// Check whether the peer has fully closed (`POLLHUP`) or errored (`POLLERR`/`POLLNVAL`).
///
/// `calloop` 0.14 hardcodes `Readiness::error = false`, so an `EPOLLHUP` on a subscriber fd
/// registered with `Interest::EMPTY` wakes up the callback without setting `readiness.error`.
/// A zero-timeout `poll(fd, 0)` reports `POLLHUP` on full peer close while remaining clear on a
/// half-closed (`SHUT_WR`) subscriber whose read end is still open.
fn client_has_hangup(stream: &UnixStream) -> bool {
    let mut fds = [PollFd::new(stream, PollFlags::empty())];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    match rustix_event::poll(&mut fds, Some(&zero)) {
        Ok(n) if n > 0 => fds[0]
            .revents()
            .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL),
        _ => false,
    }
}

fn handle_client_event(
    state: &mut LeafState,
    client_id: IpcClientId,
    readiness: Readiness,
) -> PostAction {
    if readiness.error {
        debug!("IPC client {client_id:?} error readiness; disconnecting");
        if let Some(server) = state.ipc_server.as_mut() {
            server.clients.remove(&client_id);
        }
        return PostAction::Remove;
    }

    if readiness.readable && !read_and_process_client(state, client_id) {
        if let Some(server) = state.ipc_server.as_mut() {
            server.clients.remove(&client_id);
        }
        return PostAction::Remove;
    }

    if readiness.writable && !flush_single_client_in_callback(state, client_id) {
        if let Some(server) = state.ipc_server.as_mut() {
            server.clients.remove(&client_id);
        }
        return PostAction::Remove;
    }

    let should_check_hangup = (!readiness.readable && !readiness.writable)
        || state
            .ipc_server
            .as_ref()
            .and_then(|s| s.clients.get(&client_id))
            .is_some_and(|c| c.peer_closed);
    if should_check_hangup
        && state
            .ipc_server
            .as_ref()
            .and_then(|s| s.clients.get(&client_id))
            .is_some_and(|c| client_has_hangup(&c.stream))
    {
        debug!("IPC client {client_id:?} hangup/error; disconnecting");
        if let Some(server) = state.ipc_server.as_mut() {
            server.clients.remove(&client_id);
        }
        return PostAction::Remove;
    }

    client_callback_post_action(state, client_id)
}

/// Extract up to `MAX_REQUESTS_PER_TICK` complete `\n`-delimited lines from `client.read_buf`
/// using a single `O(N)` cursor pass and one `drain(..consumed)`.
///
/// Returns `Ok((lines, has_more_lines))` or `Err(())` if the client should be disconnected
/// immediately (e.g. outbound queue overflow on an invalid-UTF8 error response).
fn extract_buffered_lines(
    client: &mut IpcClient,
    max_bytes: usize,
    max_items: usize,
) -> Result<(Vec<String>, bool), ()> {
    let mut lines = Vec::new();
    let mut consumed = 0usize;
    let mut has_more_lines = false;

    while consumed < client.read_buf.len() {
        let remaining = &client.read_buf[consumed..];
        let Some(rel_pos) = remaining.iter().position(|&b| b == b'\n') else {
            break;
        };
        if client.subscriptions.is_some() {
            // Subscribed clients are write-only once subscribed; discard any trailing input.
            consumed += rel_pos + 1;
            continue;
        }
        if lines.len() >= MAX_REQUESTS_PER_TICK {
            has_more_lines = true;
            break;
        }
        let line_bytes = &remaining[..=rel_pos];
        consumed += rel_pos + 1;
        match std::str::from_utf8(line_bytes) {
            Ok(line) => lines.push(line.to_owned()),
            Err(err) => {
                if !client.enqueue_response(
                    &Response::err(format!("invalid UTF-8: {err}")),
                    max_bytes,
                    max_items,
                ) {
                    return Err(());
                }
                client.mark_close_after_flush();
                break;
            }
        }
    }

    if consumed > 0 && !client.close_after_flush {
        client.read_buf.drain(..consumed);
    }

    Ok((lines, has_more_lines))
}

fn schedule_buffered_continuation(state: &mut LeafState, client_id: IpcClientId) {
    let should_schedule = state
        .ipc_server
        .as_mut()
        .and_then(|s| s.clients.get_mut(&client_id))
        .is_some_and(|c| {
            if c.pending_idle || c.close_after_flush || c.subscriptions.is_some() {
                false
            } else {
                c.pending_idle = true;
                true
            }
        });

    if should_schedule {
        state.loop_handle.insert_idle(move |state| {
            process_buffered_client(state, client_id);
        });
    }
}

/// Continuation callback invoked via `LoopHandle::insert_idle` when a client pipelined more
/// than `MAX_REQUESTS_PER_TICK` lines in a single read burst.
fn process_buffered_client(state: &mut LeafState, client_id: IpcClientId) {
    let (lines_to_handle, has_more_lines) = {
        let Some(server) = state.ipc_server.as_mut() else {
            return;
        };
        let max_bytes = server.max_subscriber_queue_bytes;
        let max_items = server.max_subscriber_queue_items;
        let Some(client) = server.clients.get_mut(&client_id) else {
            return;
        };
        client.pending_idle = false;
        match extract_buffered_lines(client, max_bytes, max_items) {
            Ok(res) => res,
            Err(()) => {
                remove_client(state, client_id);
                return;
            }
        }
    };

    if !process_extracted_lines(state, client_id, lines_to_handle, has_more_lines, false) {
        remove_client(state, client_id);
        return;
    }

    update_client_interest_external(state, client_id);
}

/// Read available bytes from `client_id`, process up to `MAX_REQUESTS_PER_TICK` complete NDJSON
/// request lines, and attempt an immediate write flush. Returns `false` if the client should be
/// removed.
fn read_and_process_client(state: &mut LeafState, client_id: IpcClientId) -> bool {
    let mut peer_closed = false;

    let (lines_to_handle, has_more_lines) = {
        let Some(server) = state.ipc_server.as_mut() else {
            return false;
        };
        let max_bytes = server.max_subscriber_queue_bytes;
        let max_items = server.max_subscriber_queue_items;
        let Some(client) = server.clients.get_mut(&client_id) else {
            return false;
        };

        let mut buf = [0u8; 4096];
        loop {
            match (&*client.stream).read(&mut buf) {
                Ok(0) => {
                    peer_closed = true;
                    break;
                }
                Ok(n) => {
                    if client.read_buf.len() + n > MAX_READ_BUFFER_BYTES {
                        warn!("IPC client exceeded max read buffer; disconnecting");
                        return false;
                    }
                    client.read_buf.extend_from_slice(&buf[..n]);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) => {
                    debug!("IPC client read error: {err}");
                    return false;
                }
            }
        }

        match extract_buffered_lines(client, max_bytes, max_items) {
            Ok(res) => res,
            Err(()) => return false,
        }
    };

    process_extracted_lines(
        state,
        client_id,
        lines_to_handle,
        has_more_lines,
        peer_closed,
    )
}

fn process_extracted_lines(
    state: &mut LeafState,
    client_id: IpcClientId,
    lines_to_handle: Vec<String>,
    has_more_lines: bool,
    peer_closed_now: bool,
) -> bool {
    for line in lines_to_handle {
        // Stop processing pipelined frames if an earlier frame triggered an error disconnect
        // or switched this connection into write-only subscription mode.
        let stop = state
            .ipc_server
            .as_ref()
            .and_then(|s| s.clients.get(&client_id))
            .is_none_or(|c| c.close_after_flush || c.subscriptions.is_some());
        if stop {
            break;
        }
        if !process_request_line(state, client_id, &line) {
            return false;
        }
    }

    let mut need_continuation = false;
    if let Some(server) = state.ipc_server.as_mut()
        && let Some(client) = server.clients.get_mut(&client_id)
    {
        if peer_closed_now {
            client.peer_closed = true;
        }
        if client.subscriptions.is_some() {
            // Subscribed clients are write-only; discard any remaining unread request bytes.
            client.read_buf.clear();
        } else if !client.close_after_flush {
            if has_more_lines {
                need_continuation = true;
            } else if client.peer_closed {
                // Non-subscriber peer closed its write half and all complete lines are handled.
                client.mark_close_after_flush();
            }
        }
    }

    if need_continuation {
        schedule_buffered_continuation(state, client_id);
    }

    // Flush any queued responses immediately.
    if !flush_single_client_in_callback(state, client_id) {
        return false;
    }

    // Broadcast any IPC events produced by dispatched actions.
    broadcast_events(state);

    true
}

/// Process one decoded NDJSON request line. Returns `false` if the client should be disconnected
/// immediately (e.g. outbound queue overflow).
fn process_request_line(state: &mut LeafState, client_id: IpcClientId, line: &str) -> bool {
    let request = match leaf_ipc::decode_line::<Request>(line) {
        Ok(req) => req,
        Err(err) => {
            if let Some(server) = state.ipc_server.as_mut() {
                let max_bytes = server.max_subscriber_queue_bytes;
                let max_items = server.max_subscriber_queue_items;
                if let Some(client) = server.clients.get_mut(&client_id) {
                    if !client.enqueue_response(
                        &Response::err(err.to_string()),
                        max_bytes,
                        max_items,
                    ) {
                        return false;
                    }
                    client.mark_close_after_flush();
                }
            }
            return true;
        }
    };

    state.reconcile_session_lock();
    if request.is_mutating() && state.is_session_locked() {
        if let Some(server) = state.ipc_server.as_mut() {
            let max_bytes = server.max_subscriber_queue_bytes;
            let max_items = server.max_subscriber_queue_items;
            if let Some(client) = server.clients.get_mut(&client_id) {
                return client.enqueue_response(
                    &Response::err("session is locked; mutating IPC requests are rejected"),
                    max_bytes,
                    max_items,
                );
            }
        }
        return true;
    }

    let response = match request {
        Request::Query(Query::Inputs) => Response::ok(ResponseData::Inputs(
            input::keybinds::snapshot_inputs(state),
        )),
        Request::Query(Query::Version) => {
            Response::ok(ResponseData::Version(leaf_ipc::current_version_snapshot()))
        }
        Request::Query(Query::Perf) => {
            Response::ok(ResponseData::Perf(state.perf_metrics.snapshot()))
        }
        Request::Query(Query::Keybinds { mode }) => {
            match input::keybinds::snapshot_keybinds(state, mode.as_deref()) {
                Ok(snap) => Response::ok(ResponseData::Keybinds(snap)),
                Err(err) => Response::err(err),
            }
        }
        Request::Query(Query::Monitors) => {
            let mut monitors = leaf_ipc::snapshot_monitors(&state.core);
            for mon in &mut monitors {
                mon.mirrors = state.mirrors_for_source(&mon.output_name);
                if let Some(output) = state.outputs.get(&mon.id) {
                    let props = output.physical_properties();
                    mon.make = output_config::non_empty_metadata(&props.make).map(str::to_string);
                    mon.model = output_config::non_empty_metadata(&props.model).map(str::to_string);
                    mon.serial =
                        output_config::non_empty_metadata(&props.serial_number).map(str::to_string);
                }
            }
            Response::ok(ResponseData::Monitors(monitors))
        }
        Request::Query(query) => leaf_ipc::execute_query(&state.core, &query),
        Request::Action(action) => match input::dispatch_shell_action(state, action) {
            Ok(changed) => Response::ok_action(changed),
            Err(err) => Response::err(err),
        },
        Request::Subscribe(kinds) => {
            if let Some(server) = state.ipc_server.as_mut()
                && let Some(client) = server.clients.get_mut(&client_id)
            {
                client.subscriptions = Some(kinds.into_iter().collect());
            }
            Response::ok_empty()
        }
        Request::LayoutSave {
            workspace,
            all,
            with_apps,
        } => match state.handle_layout_save(workspace.as_deref(), all, with_apps) {
            Ok(template) => Response::ok(ResponseData::Layout(template)),
            Err(err) => Response::err(err),
        },
        Request::LayoutRestore {
            template,
            workspace,
            spawn,
            replace,
        } => match state.handle_layout_restore(&template, workspace.as_deref(), spawn, replace) {
            Ok(()) => Response::ok_empty(),
            Err(err) => Response::err(err),
        },
        Request::OutputCreate {
            name,
            mode,
            scale,
            position,
        } => match state.create_virtual_output(name, mode, scale, position) {
            Ok(monitor) => Response::ok(ResponseData::Monitor(monitor)),
            Err(err) => Response::err(err),
        },
        Request::OutputDestroy { name } => match state.destroy_virtual_output(&name) {
            Ok(()) => Response::ok_empty(),
            Err(err) => Response::err(err),
        },
    };

    if let Some(server) = state.ipc_server.as_mut() {
        let max_bytes = server.max_subscriber_queue_bytes;
        let max_items = server.max_subscriber_queue_items;
        if let Some(client) = server.clients.get_mut(&client_id) {
            return client.enqueue_response(&response, max_bytes, max_items);
        }
    }
    true
}

/// Flush a single client's outbound queue from inside its `calloop` callback.
/// Returns `false` if the client should be disconnected (`PostAction::Remove`).
fn flush_single_client_in_callback(state: &mut LeafState, client_id: IpcClientId) -> bool {
    let Some(server) = state.ipc_server.as_mut() else {
        return false;
    };
    let Some(client) = server.clients.get_mut(&client_id) else {
        return false;
    };

    match client.try_flush() {
        Ok(true) => !client.close_after_flush,
        Ok(false) => true,
        Err(err) => {
            debug!("IPC client write error; disconnecting: {err}");
            false
        }
    }
}

/// Drain pending `state.ipc_events` and broadcast each event to subscribed IPC clients.
///
/// When no IPC server is running (e.g. unit/input tests that inspect `state.ipc_events`
/// directly), this is a no-op so tests can inspect buffered events.
pub fn broadcast_events(state: &mut LeafState) {
    if state.ipc_server.is_none() || state.ipc_events.is_empty() {
        return;
    }

    let mut to_evict: Vec<IpcClientId> = Vec::new();
    let mut need_interest_update: Vec<IpcClientId> = Vec::new();

    if let Some(server) = state.ipc_server.as_mut() {
        if server.clients.is_empty() {
            state.ipc_events.clear();
            return;
        }

        server.events_scratch.clear();
        mem::swap(&mut state.ipc_events, &mut server.events_scratch);

        let max_bytes = server.max_subscriber_queue_bytes;
        let max_items = server.max_subscriber_queue_items;

        for event in server.events_scratch.drain(..) {
            let kind = event.kind();
            let has_subscriber = server.clients.iter().any(|(id, c)| {
                !to_evict.contains(id)
                    && c.subscriptions
                        .as_ref()
                        .is_some_and(|subs| subs.contains(&kind))
            });
            if !has_subscriber {
                continue;
            }

            let encoded: Rc<[u8]> = match leaf_ipc::encode_line(&event) {
                Ok(line) => Rc::from(line.into_bytes()),
                Err(err) => {
                    warn!("failed to encode IPC event: {err}");
                    continue;
                }
            };

            for (&client_id, client) in &mut server.clients {
                let Some(ref subs) = client.subscriptions else {
                    continue;
                };
                if !subs.contains(&kind) || to_evict.contains(&client_id) {
                    continue;
                }

                client.enqueue_bytes_raw(Rc::clone(&encoded));
                match client.try_flush() {
                    Ok(true) => {}
                    Ok(false) => {
                        if client.queued_bytes > max_bytes || client.write_queue.len() > max_items {
                            warn!(
                                "evicting slow/wedged IPC subscriber {:?} ({} bytes / {} frames queued)",
                                client_id,
                                client.queued_bytes,
                                client.write_queue.len()
                            );
                            to_evict.push(client_id);
                        } else if !need_interest_update.contains(&client_id) {
                            need_interest_update.push(client_id);
                        }
                    }
                    Err(err) => {
                        debug!("IPC subscriber write error; disconnecting: {err}");
                        to_evict.push(client_id);
                    }
                }
            }
        }
    }

    for client_id in to_evict {
        remove_client(state, client_id);
    }
    for client_id in need_interest_update {
        if state
            .ipc_server
            .as_ref()
            .is_some_and(|s| s.clients.contains_key(&client_id))
        {
            update_client_interest_external(state, client_id);
        }
    }
}
