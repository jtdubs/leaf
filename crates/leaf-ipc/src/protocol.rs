//! Newline-delimited JSON (NDJSON) IPC wire protocol types and codecs.

use leaf_core::{CoreIpcEvent, LayoutTemplate, MonitorId, Point, State, WindowId, WorkspaceId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::action::ShellAction;
use crate::snapshot::{
    self, FocusedSnapshot, HudSnapshot, InputsSnapshot, KeybindsSnapshot, MonitorSnapshot,
    PerfSnapshot, RulesSnapshot, TreeSnapshot, VersionSnapshot, WindowSnapshot, WorkspaceSnapshot,
};

/// Errors produced when encoding or decoding NDJSON IPC frames.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("empty IPC message line")]
    EmptyLine,
    #[error("IPC JSON serialization/deserialization failed: {0}")]
    Json(#[from] serde_json::Error),
}

/// Pure wire representation of an explicit output display mode (`WxH[@Hz]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OutputModeSpec {
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_mhz: Option<u32>,
}

/// Read-only state queries supported by the IPC server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "kebab-case")]
pub enum Query {
    Monitors,
    Workspaces,
    Windows {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
        #[serde(default)]
        floating_only: bool,
        #[serde(default)]
        ring_only: bool,
        #[serde(default)]
        hud_only: bool,
    },
    Hud,
    Tree {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
    },
    Focused,
    Rules,
    Inputs,
    Version,
    Keybinds {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
    },
    Perf,
}

/// Subscription event categories requested by `leafctl subscribe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventKind {
    Monitor,
    Workspace,
    Focus,
    Window,
    Mode,
}

/// Client-to-server NDJSON request frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Request {
    /// Interrogate live compositor state without mutating it.
    Query(Query),
    /// Execute a mutating shell or core action.
    Action(ShellAction),
    /// Subscribe to a stream of IPC events (server replies `{ "ok": true }` then streams events).
    Subscribe(Vec<EventKind>),
    /// Export workspace layout(s) as a reusable [`LayoutTemplate`].
    LayoutSave {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
        #[serde(default)]
        all: bool,
        #[serde(default)]
        with_apps: bool,
    },
    /// Restore a [`LayoutTemplate`] into target workspace(s) with optional app spawning.
    LayoutRestore {
        template: LayoutTemplate,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
        #[serde(default)]
        spawn: bool,
        #[serde(default)]
        replace: bool,
    },
    /// Create a runtime virtual output and return its [`MonitorSnapshot`].
    OutputCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<OutputModeSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position: Option<Point>,
    },
    /// Destroy a runtime virtual output by name.
    OutputDestroy { name: String },
}

impl Request {
    /// Returns `true` if this request mutates compositor state and must be rejected while
    /// `ext-session-lock-v1` is active.
    #[must_use]
    pub const fn is_mutating(&self) -> bool {
        match self {
            Self::Query(_) | Self::Subscribe(_) | Self::LayoutSave { .. } => false,
            Self::Action(_)
            | Self::LayoutRestore { .. }
            | Self::OutputCreate { .. }
            | Self::OutputDestroy { .. } => true,
        }
    }
}

/// Typed payload returned in `Response::data` for successful query/create requests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum ResponseData {
    Monitors(Vec<MonitorSnapshot>),
    Monitor(MonitorSnapshot),
    Workspaces(Vec<WorkspaceSnapshot>),
    Windows(Vec<WindowSnapshot>),
    Hud(HudSnapshot),
    Tree(TreeSnapshot),
    Focused(FocusedSnapshot),
    Rules(RulesSnapshot),
    Inputs(InputsSnapshot),
    Version(VersionSnapshot),
    Keybinds(KeybindsSnapshot),
    Perf(PerfSnapshot),
    Layout(LayoutTemplate),
}

/// Server-to-client NDJSON response frame (`{ "ok": true, "data": ... }`,
/// `{ "ok": true, "changed": true|false }`, or `{ "ok": false, "error": "..." }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<ResponseData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    /// Construct a successful response with no payload (`{ "ok": true }`).
    #[must_use]
    pub const fn ok_empty() -> Self {
        Self {
            ok: true,
            changed: None,
            data: None,
            error: None,
        }
    }

    /// Construct a successful action response (`{ "ok": true, "changed": true|false }`).
    #[must_use]
    pub const fn ok_action(changed: bool) -> Self {
        Self {
            ok: true,
            changed: Some(changed),
            data: None,
            error: None,
        }
    }

    /// Construct a successful response carrying `data` (`{ "ok": true, "data": ... }`).
    #[must_use]
    pub const fn ok(data: ResponseData) -> Self {
        Self {
            ok: true,
            changed: None,
            data: Some(data),
            error: None,
        }
    }

    /// Construct an error response (`{ "ok": false, "error": "..." }`).
    #[must_use]
    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            changed: None,
            data: None,
            error: Some(message.into()),
        }
    }

    #[must_use]
    pub const fn is_ok(&self) -> bool {
        self.ok
    }
}

/// Streaming event frame sent to subscribed IPC clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum IpcEvent {
    MonitorChanged {
        monitor_id: MonitorId,
    },
    WorkspaceChanged {
        workspace_id: WorkspaceId,
    },
    FocusChanged {
        monitor_id: Option<MonitorId>,
        workspace_id: Option<WorkspaceId>,
        window_id: Option<WindowId>,
    },
    WindowChanged {
        window_id: WindowId,
    },
    ModeChanged {
        mode: String,
    },
}

impl IpcEvent {
    /// Returns the subscription category matching this event.
    #[must_use]
    pub const fn kind(&self) -> EventKind {
        match self {
            Self::MonitorChanged { .. } => EventKind::Monitor,
            Self::WorkspaceChanged { .. } => EventKind::Workspace,
            Self::FocusChanged { .. } => EventKind::Focus,
            Self::WindowChanged { .. } => EventKind::Window,
            Self::ModeChanged { .. } => EventKind::Mode,
        }
    }
}

impl From<CoreIpcEvent> for IpcEvent {
    fn from(event: CoreIpcEvent) -> Self {
        match event {
            CoreIpcEvent::MonitorChanged { monitor_id } => Self::MonitorChanged { monitor_id },
            CoreIpcEvent::WorkspaceChanged { workspace_id } => {
                Self::WorkspaceChanged { workspace_id }
            }
            CoreIpcEvent::FocusChanged {
                monitor_id,
                workspace_id,
                window_id,
            } => Self::FocusChanged {
                monitor_id,
                workspace_id,
                window_id,
            },
            CoreIpcEvent::WindowChanged { window_id } => Self::WindowChanged { window_id },
        }
    }
}

/// Execute a read-only [`Query`] against `&leaf_core::State` and construct a [`Response`].
#[must_use]
pub fn execute_query(state: &State, query: &Query) -> Response {
    match query {
        Query::Monitors => Response::ok(ResponseData::Monitors(snapshot::snapshot_monitors(state))),
        Query::Workspaces => Response::ok(ResponseData::Workspaces(snapshot::snapshot_workspaces(
            state,
        ))),
        Query::Windows {
            workspace,
            floating_only,
            ring_only,
            hud_only,
        } => {
            if let Some(ws_name) = workspace
                && state.workspace_by_name(ws_name).is_none()
            {
                return Response::err(format!("unknown workspace '{ws_name}'"));
            }
            Response::ok(ResponseData::Windows(snapshot::snapshot_windows(
                state,
                workspace.as_deref(),
                *floating_only,
                *ring_only,
                *hud_only,
            )))
        }
        Query::Hud => Response::ok(ResponseData::Hud(snapshot::snapshot_hud(state))),
        Query::Tree { workspace } => match snapshot::snapshot_tree(state, workspace.as_deref()) {
            Some(tree_snap) => Response::ok(ResponseData::Tree(tree_snap)),
            None => Response::err(format!(
                "unknown workspace '{}'",
                workspace.as_deref().unwrap_or_default()
            )),
        },
        Query::Focused => Response::ok(ResponseData::Focused(snapshot::snapshot_focused(state))),
        Query::Rules => Response::ok(ResponseData::Rules(snapshot::snapshot_rules(state))),
        Query::Inputs => Response::err("inputs query must be populated by the compositor shell"),
        Query::Version => Response::err("version query must be populated by the compositor shell"),
        Query::Keybinds { .. } => {
            Response::err("keybinds query must be populated by the compositor shell")
        }
        Query::Perf => Response::err("perf query must be populated by the compositor shell"),
    }
}

/// Encode any serializable IPC message as a single newline-terminated JSON line.
pub fn encode_line<T: Serialize>(value: &T) -> Result<String, ProtocolError> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    Ok(line)
}

/// Decode a single NDJSON line (stripping trailing `\r\n`).
pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<T, ProtocolError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err(ProtocolError::EmptyLine);
    }
    Ok(serde_json::from_str(trimmed)?)
}
