//! Daemon-side IPC: JSON request/response over the named pipe.
//!
//! The platform crate's `ipc` module owns the pipe; this module owns the
//! protocol. A dedicated handler thread drains `Receiver<IpcRequest>` and
//! parses each line as a JSON request. Queries are answered from the locked
//! `WindowManager`; commands go to the daemon's main loop, which replies
//! once they've run; subscriptions are registered with [`crate::broadcast`].
//!
//! ## Protocol
//!
//! All messages are single-line UTF-8 JSON.
//!
//! Requests are tagged by `"kind"`:
//!
//! * `{"kind":"cmd","action":"<action string>"}` — same grammar as the
//!   `[keybindings]` section of `config.toml`. The reply comes once the
//!   command has run: `{"ok":true}`, or `{"ok":false,"error":"..."}` if it
//!   failed or DWMend is paused. A successful `reload_config` with
//!   non-fatal config problems replies `{"ok":true,"warnings":[...]}`.
//! * `{"kind":"query","topic":"<topic>"}` — read-only snapshot. Topics
//!   are `state` (everything), `monitors`, `workspaces`, `focused`, and
//!   `ping`. Reply: `{"ok":true,"data":...}`.
//! * `{"kind":"subscribe"}`, optionally with `"events":["focus_changed",...]`
//!   — reply `{"ok":true}`, then one event object per line (see
//!   [`crate::broadcast::Event`]) until either side closes.
//!
//! Anything malformed gets `{"ok":false,"error":"..."}`.

use crate::commands::Command;
use crate::hotkey::parse_action;
use crate::state::WindowManager;
use crossbeam_channel::Sender;
use dwmend_platform::ipc::{IpcReply, IpcRequest};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

// ---- request / response shapes --------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Request {
    Cmd {
        action: String,
    },
    Query {
        topic: String,
    },
    Subscribe {
        #[serde(default)]
        events: Option<Vec<String>>,
    },
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Response {
    Ok { ok: bool },
    OkData { ok: bool, data: serde_json::Value },
    OkWarnings { ok: bool, warnings: Vec<String> },
    Err { ok: bool, error: String },
}

impl Response {
    fn ok() -> Self {
        Self::Ok { ok: true }
    }
    fn ok_data(v: serde_json::Value) -> Self {
        Self::OkData { ok: true, data: v }
    }
    fn err<E: std::fmt::Display>(e: E) -> Self {
        Self::Err {
            ok: false,
            error: e.to_string(),
        }
    }
    fn line(&self) -> String {
        serde_json::to_string(self)
            .unwrap_or_else(|e| format!(r#"{{"ok":false,"error":"serialize: {e}"}}"#))
    }
}

/// A command from an IPC client, for the main loop to run and answer.
pub struct IpcCommand {
    pub cmd: Command,
    reply: Sender<IpcReply>,
}

impl IpcCommand {
    /// Answer the client: `Ok(warnings)` once the command has run, or the
    /// reason it didn't.
    pub fn finish(self, outcome: Result<Vec<String>, String>) {
        let response = match outcome {
            Ok(warnings) if warnings.is_empty() => Response::ok(),
            Ok(warnings) => Response::OkWarnings { ok: true, warnings },
            Err(e) => Response::err(e),
        };
        let _ = self.reply.try_send(IpcReply::Line(response.line()));
    }
}

// ---- query view types -----------------------------------------------------

#[derive(Debug, Serialize)]
struct StateView {
    paused: bool,
    monitors: Vec<MonitorView>,
    workspaces: Vec<WorkspaceView>,
    focused: Option<FocusedView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MonitorView {
    pub id: String,
    pub primary: bool,
    pub dpi: u32,
    pub bounds: RectView,
    pub work_area: RectView,
    pub current_workspace: u32,
}

#[derive(Debug, Serialize)]
struct WorkspaceView {
    id: u32,
    name: Option<String>,
    monitor_id: Option<String>,
    monocle: bool,
    /// `dwindle`, `spiral` or `monocle`.
    layout: &'static str,
    /// A window here flashed for attention and hasn't been focused since.
    attention: bool,
    window_count: usize,
    windows: Vec<WindowView>,
}

#[derive(Debug, Serialize)]
struct WindowView {
    hwnd: isize,
    title: String,
    class: String,
    exe: String,
    mode: &'static str,
    fullscreen: bool,
}

#[derive(Debug, Serialize)]
struct FocusedView {
    monitor_id: String,
    workspace: u32,
    hwnd: Option<isize>,
    title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RectView {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl From<dwmend_platform::Rect> for RectView {
    fn from(r: dwmend_platform::Rect) -> Self {
        Self {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
        }
    }
}

// ---- public entry point ----------------------------------------------------

/// Spawn the JSON handler thread. Reads `IpcRequest`s from the platform
/// pipe server; answers queries and subscriptions itself and passes
/// commands to the main loop on `cmd_tx`, which replies once they've run.
pub fn start(
    rx: crossbeam_channel::Receiver<IpcRequest>,
    wm: Arc<Mutex<WindowManager>>,
    cmd_tx: Sender<IpcCommand>,
) {
    std::thread::Builder::new()
        .name("dwmend-ipc-handler".into())
        .spawn(move || {
            tracing::info!("ipc handler started");
            while let Ok(req) = rx.recv() {
                if let Some(reply) = process(&req.line, &wm, &cmd_tx, &req.reply) {
                    let _ = req.reply.try_send(reply);
                }
            }
            tracing::info!("ipc handler exiting");
        })
        // Best effort — losing the handler is non-fatal; the daemon keeps
        // running and the pipe server will time out individual requests.
        .ok();
}

/// Handle one request line. Returns the reply, or `None` if a command was
/// passed to the main loop, which replies itself.
fn process(
    line: &str,
    wm: &Mutex<WindowManager>,
    cmd_tx: &Sender<IpcCommand>,
    reply: &Sender<IpcReply>,
) -> Option<IpcReply> {
    let response = match parse_request(line) {
        Err(e) => Response::err(e),
        Ok(Request::Cmd { action }) => match parse_action(&action) {
            Ok(cmd) => {
                let req = IpcCommand {
                    cmd,
                    reply: reply.clone(),
                };
                match cmd_tx.send(req) {
                    Ok(()) => return None,
                    Err(e) => Response::err(format!("send: {e}")),
                }
            }
            Err(e) => Response::err(format!("action: {e}")),
        },
        Ok(Request::Query { topic }) => query(&topic, wm),
        Ok(Request::Subscribe { events }) => {
            let filter = match events.as_deref().map(crate::broadcast::parse_filter) {
                None => None,
                Some(Ok(filter)) => Some(filter),
                Some(Err(e)) => return Some(IpcReply::Line(Response::err(e).line())),
            };
            let lines = crate::broadcast::subscribe(&wm.lock(), filter);
            return Some(IpcReply::Stream {
                first: Response::ok().line(),
                lines,
            });
        }
    };
    Some(IpcReply::Line(response.line()))
}

fn parse_request(line: &str) -> Result<Request, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty request".to_string());
    }
    serde_json::from_str(trimmed).map_err(|e| format!("parse: {e}"))
}

fn query(topic: &str, wm: &Mutex<WindowManager>) -> Response {
    let result = match topic {
        "ping" => return Response::ok_data(serde_json::json!("pong")),
        "state" => build_state(wm),
        "monitors" => build_monitors(wm),
        "workspaces" => build_workspaces(wm),
        "focused" => build_focused(wm),
        other => return Response::err(format!("unknown topic `{other}`")),
    };
    match result {
        Ok(v) => Response::ok_data(v),
        Err(e) => Response::err(e),
    }
}

// ---- builders --------------------------------------------------------------

fn build_state(wm: &Mutex<WindowManager>) -> Result<serde_json::Value, String> {
    let g = wm.lock();
    let monitors = monitors_view(&g);
    let workspaces = workspaces_view(&g);
    let focused = focused_view(&g);
    let view = StateView {
        paused: g.paused,
        monitors,
        workspaces,
        focused,
    };
    serde_json::to_value(view).map_err(|e| format!("serialize: {e}"))
}

fn build_monitors(wm: &Mutex<WindowManager>) -> Result<serde_json::Value, String> {
    let g = wm.lock();
    serde_json::to_value(monitors_view(&g)).map_err(|e| format!("serialize: {e}"))
}

fn build_workspaces(wm: &Mutex<WindowManager>) -> Result<serde_json::Value, String> {
    let g = wm.lock();
    serde_json::to_value(workspaces_view(&g)).map_err(|e| format!("serialize: {e}"))
}

fn build_focused(wm: &Mutex<WindowManager>) -> Result<serde_json::Value, String> {
    let g = wm.lock();
    serde_json::to_value(focused_view(&g)).map_err(|e| format!("serialize: {e}"))
}

pub(crate) fn monitors_view(g: &WindowManager) -> Vec<MonitorView> {
    g.monitors
        .values()
        .map(|m| MonitorView {
            id: m.id.0.clone(),
            primary: m.info.primary,
            dpi: m.info.dpi,
            bounds: m.info.bounds.into(),
            work_area: m.info.work_area.into(),
            current_workspace: m.current_workspace.0,
        })
        .collect()
}

fn workspaces_view(g: &WindowManager) -> Vec<WorkspaceView> {
    use std::collections::HashMap;
    // Index windows by workspace for one O(n) pass instead of N×O(n).
    let mut by_ws: HashMap<u32, Vec<WindowView>> = HashMap::new();
    for w in g.windows.values() {
        by_ws.entry(w.workspace.0).or_default().push(WindowView {
            hwnd: w.id.0,
            title: w.title.clone(),
            class: w.class.clone(),
            exe: w.exe_name.clone(),
            mode: match w.mode {
                crate::window::WindowMode::Tiled => "tiled",
                crate::window::WindowMode::Floating => "floating",
            },
            fullscreen: w.fullscreen != crate::window::Fullscreen::No,
        });
    }
    let attention = g.attention_workspaces();
    g.workspaces
        .values()
        .map(|ws| {
            let windows = by_ws.remove(&ws.id.0).unwrap_or_default();
            WorkspaceView {
                id: ws.id.0,
                name: ws.name.clone(),
                monitor_id: ws.active_monitor.as_ref().map(|m| m.0.clone()),
                monocle: ws.monocle,
                layout: ws.layout().as_str(),
                attention: attention.contains(&ws.id),
                window_count: windows.len(),
                windows,
            }
        })
        .collect()
}

fn focused_view(g: &WindowManager) -> Option<FocusedView> {
    let mid = g.focused_monitor.as_ref()?;
    let m = g.monitors.get(mid)?;
    let ws = m.current_workspace;
    let (hwnd, title) = match g.focused_window.and_then(|w| g.windows.get(&w)) {
        Some(mw) => (Some(mw.id.0), Some(mw.title.clone())),
        None => (None, None),
    };
    Some(FocusedView {
        monitor_id: mid.0.clone(),
        workspace: ws.0,
        hwnd,
        title,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- Request deserialization ----------------------------------------
    //
    // Locks down the wire shape for `dwmend cmd` / `dwmend query` so a
    // serde-attribute change can't silently break every downstream
    // script. The request side runs against arbitrary user input from
    // the named pipe, so robust rejection is the contract.

    #[test]
    fn cmd_request_with_action_string_parses() {
        let line = r#"{"kind":"cmd","action":"focus left"}"#;
        match serde_json::from_str::<Request>(line).unwrap() {
            Request::Cmd { action } => assert_eq!(action, "focus left"),
            other => panic!("expected Cmd, got {other:?}"),
        }
    }

    #[test]
    fn query_request_state_topic_parses() {
        let line = r#"{"kind":"query","topic":"state"}"#;
        match serde_json::from_str::<Request>(line).unwrap() {
            Request::Query { topic } => assert_eq!(topic, "state"),
            other => panic!("expected Query, got {other:?}"),
        }
    }

    #[test]
    fn unknown_kind_rejected() {
        // Catches a typo'd subcommand at the boundary instead of letting
        // it through to a downstream `match` that would silently no-op.
        let line = r#"{"kind":"explode","action":"focus left"}"#;
        assert!(serde_json::from_str::<Request>(line).is_err());
    }

    #[test]
    fn missing_kind_rejected() {
        // `kind` is the discriminator; without it serde can't pick a
        // variant. A malformed client should not be able to bypass
        // dispatch by omitting the tag.
        let line = r#"{"action":"focus left"}"#;
        assert!(serde_json::from_str::<Request>(line).is_err());
    }

    #[test]
    fn missing_action_in_cmd_rejected() {
        let line = r#"{"kind":"cmd"}"#;
        assert!(serde_json::from_str::<Request>(line).is_err());
    }

    #[test]
    fn missing_topic_in_query_rejected() {
        let line = r#"{"kind":"query"}"#;
        assert!(serde_json::from_str::<Request>(line).is_err());
    }

    #[test]
    fn extra_fields_ignored() {
        // Forwards-compat: a future protocol revision can add fields
        // and v0 daemons must still parse the request, ignoring extras.
        let line = r#"{"kind":"cmd","action":"focus left","priority":"high"}"#;
        assert!(serde_json::from_str::<Request>(line).is_ok());
    }

    // ---- Response serialization -----------------------------------------
    //
    // The `untagged` enum can shadow variants if their key sets overlap.
    // These tests freeze the wire shapes the CLI consumer sees.

    #[test]
    fn ok_response_is_just_ok_true() {
        let s = serde_json::to_string(&Response::ok()).unwrap();
        assert_eq!(s, r#"{"ok":true}"#);
    }

    #[test]
    fn ok_data_response_contains_data_field() {
        let s = serde_json::to_string(&Response::ok_data(serde_json::json!("pong"))).unwrap();
        assert_eq!(s, r#"{"ok":true,"data":"pong"}"#);
    }

    #[test]
    fn err_response_carries_error_message() {
        let s = serde_json::to_string(&Response::err("boom")).unwrap();
        assert_eq!(s, r#"{"ok":false,"error":"boom"}"#);
    }

    #[test]
    fn subscribe_request_parses_with_and_without_a_filter() {
        match serde_json::from_str::<Request>(r#"{"kind":"subscribe"}"#).unwrap() {
            Request::Subscribe { events: None } => {}
            other => panic!("expected Subscribe without a filter, got {other:?}"),
        }
        let line = r#"{"kind":"subscribe","events":["focus_changed"]}"#;
        match serde_json::from_str::<Request>(line).unwrap() {
            Request::Subscribe { events: Some(e) } => assert_eq!(e, ["focus_changed"]),
            other => panic!("expected Subscribe with a filter, got {other:?}"),
        }
    }

    fn finished(outcome: Result<Vec<String>, String>) -> String {
        let (tx, rx) = crossbeam_channel::bounded(1);
        IpcCommand {
            cmd: Command::Quit,
            reply: tx,
        }
        .finish(outcome);
        match rx.try_recv().unwrap() {
            IpcReply::Line(line) => line,
            IpcReply::Stream { .. } => panic!("a command reply is one line"),
        }
    }

    #[test]
    fn command_replies_carry_the_outcome() {
        assert_eq!(finished(Ok(vec![])), r#"{"ok":true}"#);
        assert_eq!(
            finished(Ok(vec!["unknown key general.gapp".to_string()])),
            r#"{"ok":true,"warnings":["unknown key general.gapp"]}"#
        );
        assert_eq!(
            finished(Err("workspace 42 does not exist".to_string())),
            r#"{"ok":false,"error":"workspace 42 does not exist"}"#
        );
    }

    #[test]
    fn a_bad_subscribe_filter_is_rejected_with_one_line() {
        let wm = Mutex::new(test_wm());
        let (tx, _rx) = crossbeam_channel::bounded(1);
        let (cmd_tx, _cmd_rx) = crossbeam_channel::unbounded();
        let line = r#"{"kind":"subscribe","events":["focus"]}"#;
        match process(line, &wm, &cmd_tx, &tx) {
            Some(IpcReply::Line(line)) => {
                assert_eq!(line, r#"{"ok":false,"error":"unknown event `focus`"}"#)
            }
            _ => panic!("expected a one-line error"),
        }
    }

    fn test_wm() -> WindowManager {
        let rect = dwmend_platform::Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let info = dwmend_platform::monitor::MonitorInfo {
            hmonitor: 1,
            stable_id: "M1".to_string(),
            friendly_name: "Fake".to_string(),
            bounds: rect,
            work_area: rect,
            dpi: 96,
            primary: true,
        };
        WindowManager::new(
            vec![info],
            2,
            crate::state::Gaps::default(),
            crate::state::AlreadyVisibleBehaviour::Swap,
        )
        .unwrap()
    }
}
