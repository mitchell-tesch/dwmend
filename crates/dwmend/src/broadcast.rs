//! Event stream for IPC subscribers (`{"kind":"subscribe"}`).
//!
//! Events aren't raised at each mutation. Instead [`publish`] runs wherever
//! the bar is refreshed, takes a [`Snapshot`] of what subscribers can see,
//! and compares it with the previous one. Every change path already ends in
//! a bar refresh, so nothing is missed, and a burst of changes between two
//! refreshes is reported as its net effect.
//!
//! Each subscriber has a bounded queue. One that stops reading is
//! disconnected once [`QUEUE_LEN`] events are waiting, so it sees the
//! stream end rather than silently missing events.

use crate::ipc::{MonitorView, monitors_view};
use crate::state::WindowManager;
use crate::window::{Fullscreen, WindowMode};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

/// Events a subscriber may queue before it's disconnected.
pub const QUEUE_LEN: usize = 256;

/// One event, serialised as a flat JSON object tagged by `"event"`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    MonitorsChanged {
        monitors: Vec<MonitorView>,
    },
    WindowUnmanaged {
        hwnd: isize,
    },
    WindowManaged {
        hwnd: isize,
        title: String,
        class: String,
        exe: String,
        workspace: u32,
        mode: &'static str,
    },
    WindowMoved {
        hwnd: isize,
        workspace: u32,
        previous: u32,
    },
    /// A window went full screen or left it (the app did, or
    /// `toggle_fullscreen`). Also sent for a window managed while already
    /// full screen.
    FullscreenChanged {
        hwnd: isize,
        fullscreen: bool,
    },
    WorkspaceChanged {
        monitor_id: String,
        workspace: u32,
        previous: u32,
    },
    /// The focused window, workspace or monitor changed. The window fields
    /// are null when the focused workspace is empty.
    FocusChanged {
        hwnd: Option<isize>,
        title: Option<String>,
        exe: Option<String>,
        workspace: Option<u32>,
        monitor_id: Option<String>,
    },
    /// The focused window's title changed.
    TitleChanged {
        hwnd: isize,
        title: String,
    },
    PauseChanged {
        paused: bool,
    },
    /// The config was reloaded; `warnings` are its non-fatal problems.
    ConfigReloaded {
        warnings: Vec<String>,
    },
}

/// Every event name, as used in a subscribe filter.
pub const EVENT_NAMES: [&str; 10] = [
    "focus_changed",
    "title_changed",
    "workspace_changed",
    "window_managed",
    "window_unmanaged",
    "window_moved",
    "fullscreen_changed",
    "pause_changed",
    "monitors_changed",
    "config_reloaded",
];

impl Event {
    pub fn name(&self) -> &'static str {
        match self {
            Event::MonitorsChanged { .. } => "monitors_changed",
            Event::WindowUnmanaged { .. } => "window_unmanaged",
            Event::WindowManaged { .. } => "window_managed",
            Event::WindowMoved { .. } => "window_moved",
            Event::FullscreenChanged { .. } => "fullscreen_changed",
            Event::WorkspaceChanged { .. } => "workspace_changed",
            Event::FocusChanged { .. } => "focus_changed",
            Event::TitleChanged { .. } => "title_changed",
            Event::PauseChanged { .. } => "pause_changed",
            Event::ConfigReloaded { .. } => "config_reloaded",
        }
    }
}

/// What subscribers can observe, captured at one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    monitors: Vec<MonitorView>,
    /// Monitor id → the workspace it shows.
    shown: BTreeMap<String, u32>,
    windows: HashMap<isize, WindowSnap>,
    focus: FocusSnap,
    paused: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct WindowSnap {
    workspace: u32,
    title: String,
    class: String,
    exe: String,
    mode: &'static str,
    fullscreen: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct FocusSnap {
    monitor_id: Option<String>,
    workspace: Option<u32>,
    hwnd: Option<isize>,
    title: Option<String>,
    exe: Option<String>,
}

impl Snapshot {
    pub fn of(wm: &WindowManager) -> Self {
        let windows = wm
            .windows
            .values()
            .map(|w| {
                let snap = WindowSnap {
                    workspace: w.workspace.0,
                    title: w.title.clone(),
                    class: w.class.clone(),
                    exe: w.exe_name.clone(),
                    mode: mode_name(w.mode),
                    fullscreen: w.fullscreen != Fullscreen::No,
                };
                (w.id.0, snap)
            })
            .collect();
        let focused = wm.focused_window.and_then(|w| wm.windows.get(&w));
        let focus = FocusSnap {
            monitor_id: wm.focused_monitor.as_ref().map(|m| m.0.clone()),
            workspace: wm.focused_workspace_id().map(|ws| ws.0),
            hwnd: focused.map(|w| w.id.0),
            title: focused.map(|w| w.title.clone()),
            exe: focused.map(|w| w.exe_name.clone()),
        };
        Self {
            monitors: monitors_view(wm),
            shown: wm
                .monitors
                .values()
                .map(|m| (m.id.0.clone(), m.current_workspace.0))
                .collect(),
            windows,
            focus,
            paused: wm.paused,
        }
    }

    /// The events that turn `self` into `next`, in a fixed order: monitors,
    /// unmanaged, managed, moved, fullscreen, workspace, focus, title, pause.
    pub fn diff(&self, next: &Snapshot) -> Vec<Event> {
        let mut events = Vec::new();

        // Which workspace each monitor shows is reported separately, so it
        // doesn't count as a monitor change.
        let layout = |monitors: &[MonitorView]| -> Vec<MonitorView> {
            monitors
                .iter()
                .map(|m| MonitorView {
                    current_workspace: 0,
                    ..m.clone()
                })
                .collect()
        };
        if layout(&self.monitors) != layout(&next.monitors) {
            events.push(Event::MonitorsChanged {
                monitors: next.monitors.clone(),
            });
        }

        let mut gone: Vec<isize> = self
            .windows
            .keys()
            .filter(|hwnd| !next.windows.contains_key(hwnd))
            .copied()
            .collect();
        gone.sort();
        events.extend(gone.into_iter().map(|hwnd| Event::WindowUnmanaged { hwnd }));

        let mut current: Vec<(&isize, &WindowSnap)> = next.windows.iter().collect();
        current.sort_by_key(|(hwnd, _)| **hwnd);
        let mut moved = Vec::new();
        let mut fullscreen = Vec::new();
        for (&hwnd, w) in current {
            let was_fullscreen = match self.windows.get(&hwnd) {
                None => {
                    events.push(Event::WindowManaged {
                        hwnd,
                        title: w.title.clone(),
                        class: w.class.clone(),
                        exe: w.exe.clone(),
                        workspace: w.workspace,
                        mode: w.mode,
                    });
                    false
                }
                Some(old) => {
                    if old.workspace != w.workspace {
                        moved.push(Event::WindowMoved {
                            hwnd,
                            workspace: w.workspace,
                            previous: old.workspace,
                        });
                    }
                    old.fullscreen
                }
            };
            if was_fullscreen != w.fullscreen {
                fullscreen.push(Event::FullscreenChanged {
                    hwnd,
                    fullscreen: w.fullscreen,
                });
            }
        }
        events.extend(moved);
        events.extend(fullscreen);

        for (monitor_id, &workspace) in &next.shown {
            if let Some(&previous) = self.shown.get(monitor_id)
                && previous != workspace
            {
                events.push(Event::WorkspaceChanged {
                    monitor_id: monitor_id.clone(),
                    workspace,
                    previous,
                });
            }
        }

        let (old, new) = (&self.focus, &next.focus);
        if (&old.monitor_id, old.workspace, old.hwnd) != (&new.monitor_id, new.workspace, new.hwnd)
        {
            events.push(Event::FocusChanged {
                hwnd: new.hwnd,
                title: new.title.clone(),
                exe: new.exe.clone(),
                workspace: new.workspace,
                monitor_id: new.monitor_id.clone(),
            });
        } else if let (Some(hwnd), Some(title)) = (new.hwnd, &new.title)
            && old.title.as_ref() != Some(title)
        {
            events.push(Event::TitleChanged {
                hwnd,
                title: title.clone(),
            });
        }

        if self.paused != next.paused {
            events.push(Event::PauseChanged {
                paused: next.paused,
            });
        }
        events
    }
}

fn mode_name(mode: WindowMode) -> &'static str {
    match mode {
        WindowMode::Tiled => "tiled",
        WindowMode::Floating => "floating",
    }
}

struct Subscriber {
    tx: Sender<String>,
    /// Event names to send; `None` for all.
    filter: Option<Vec<&'static str>>,
}

#[derive(Default)]
struct Hub {
    /// The state last published, kept only while anyone is subscribed.
    last: Option<Snapshot>,
    subscribers: Vec<Subscriber>,
}

impl Hub {
    fn send(&mut self, events: &[Event]) {
        for event in events {
            let Ok(line) = serde_json::to_string(event) else {
                continue;
            };
            self.subscribers.retain(|sub| {
                if sub
                    .filter
                    .as_ref()
                    .is_some_and(|f| !f.contains(&event.name()))
                {
                    return true;
                }
                match sub.tx.try_send(line.clone()) {
                    Ok(()) => true,
                    Err(TrySendError::Full(_)) => {
                        tracing::info!("ipc subscriber stopped reading; disconnecting it");
                        false
                    }
                    Err(TrySendError::Disconnected(_)) => false,
                }
            });
        }
        if self.subscribers.is_empty() {
            self.last = None;
        }
    }
}

static HUB: Mutex<Hub> = Mutex::new(Hub {
    last: None,
    subscribers: Vec::new(),
});

/// Check a subscribe filter's event names.
pub fn parse_filter(names: &[String]) -> Result<Vec<&'static str>, String> {
    names
        .iter()
        .map(|name| {
            EVENT_NAMES
                .iter()
                .find(|known| **known == name.as_str())
                .copied()
                .ok_or_else(|| format!("unknown event `{name}`"))
        })
        .collect()
}

/// Add a subscriber. Events reach it from the next state change on;
/// `wm` provides the state they're measured against.
pub fn subscribe(wm: &WindowManager, filter: Option<Vec<&'static str>>) -> Receiver<String> {
    let (tx, rx) = bounded(QUEUE_LEN);
    let mut hub = HUB.lock();
    if hub.last.is_none() {
        hub.last = Some(Snapshot::of(wm));
    }
    hub.subscribers.push(Subscriber { tx, filter });
    rx
}

/// Send subscribers the events since the last call. Called with the
/// window manager locked, wherever the bar is refreshed.
pub fn publish(wm: &WindowManager) {
    let mut hub = HUB.lock();
    if hub.subscribers.is_empty() {
        return;
    }
    let next = Snapshot::of(wm);
    let events = hub
        .last
        .as_ref()
        .map(|old| old.diff(&next))
        .unwrap_or_default();
    hub.last = Some(next);
    hub.send(&events);
}

/// Send subscribers an event that isn't a state change, such as a reload.
pub fn emit(event: Event) {
    let mut hub = HUB.lock();
    if !hub.subscribers.is_empty() {
        hub.send(&[event]);
    }
}

/// End every subscription, e.g. at shutdown.
pub fn close_all() {
    let mut hub = HUB.lock();
    hub.subscribers.clear();
    hub.last = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::RectView;

    fn window(workspace: u32, title: &str) -> WindowSnap {
        WindowSnap {
            workspace,
            title: title.to_string(),
            class: "Class".to_string(),
            exe: "app.exe".to_string(),
            mode: "tiled",
            fullscreen: false,
        }
    }

    fn monitor(id: &str, workspace: u32) -> MonitorView {
        let rect = RectView {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        MonitorView {
            id: id.to_string(),
            primary: true,
            dpi: 96,
            bounds: rect.clone(),
            work_area: rect,
            current_workspace: workspace,
        }
    }

    fn snapshot(shown: u32, windows: &[(isize, WindowSnap)], focus: Option<isize>) -> Snapshot {
        let windows: HashMap<isize, WindowSnap> = windows.iter().cloned().collect();
        let focused = focus.and_then(|h| windows.get(&h));
        Snapshot {
            monitors: vec![monitor("M1", shown)],
            shown: [("M1".to_string(), shown)].into_iter().collect(),
            focus: FocusSnap {
                monitor_id: Some("M1".to_string()),
                workspace: Some(shown),
                hwnd: focus,
                title: focused.map(|w| w.title.clone()),
                exe: focused.map(|w| w.exe.clone()),
            },
            windows,
            paused: false,
        }
    }

    fn json(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .map(|e| serde_json::to_string(e).unwrap())
            .collect()
    }

    #[test]
    fn an_unchanged_state_has_no_events() {
        let s = snapshot(1, &[(10, window(1, "A"))], Some(10));
        assert!(s.diff(&s.clone()).is_empty());
    }

    #[test]
    fn events_are_flat_json_in_a_fixed_order() {
        let before = snapshot(1, &[(10, window(1, "A")), (11, window(1, "B"))], Some(10));
        let mut after = snapshot(2, &[(10, window(2, "A")), (12, window(2, "C"))], Some(12));
        after.paused = true;
        assert_eq!(
            json(&before.diff(&after)),
            [
                r#"{"event":"window_unmanaged","hwnd":11}"#,
                r#"{"event":"window_managed","hwnd":12,"title":"C","class":"Class","exe":"app.exe","workspace":2,"mode":"tiled"}"#,
                r#"{"event":"window_moved","hwnd":10,"workspace":2,"previous":1}"#,
                r#"{"event":"workspace_changed","monitor_id":"M1","workspace":2,"previous":1}"#,
                r#"{"event":"focus_changed","hwnd":12,"title":"C","exe":"app.exe","workspace":2,"monitor_id":"M1"}"#,
                r#"{"event":"pause_changed","paused":true}"#,
            ]
        );
    }

    #[test]
    fn fullscreen_changes_follow_moves() {
        let mut video = window(1, "Video");
        video.fullscreen = true;
        let before = snapshot(1, &[(10, window(1, "A")), (11, window(1, "Game"))], None);
        let after = snapshot(
            1,
            &[(10, window(2, "A")), (11, window(1, "Game")), (12, video)],
            None,
        );
        let mut game_left = before.clone();
        game_left.windows.get_mut(&11).unwrap().fullscreen = true;
        let events = json(&before.diff(&after));
        assert_eq!(
            events[1..],
            [
                r#"{"event":"window_moved","hwnd":10,"workspace":2,"previous":1}"#,
                r#"{"event":"fullscreen_changed","hwnd":12,"fullscreen":true}"#,
            ]
        );
        assert_eq!(
            json(&game_left.diff(&before)),
            [r#"{"event":"fullscreen_changed","hwnd":11,"fullscreen":false}"#]
        );
    }

    #[test]
    fn a_focused_title_change_is_its_own_event() {
        let before = snapshot(1, &[(10, window(1, "Old")), (11, window(1, "X"))], Some(10));
        let after = snapshot(1, &[(10, window(1, "New")), (11, window(1, "Y"))], Some(10));
        assert_eq!(
            json(&before.diff(&after)),
            [r#"{"event":"title_changed","hwnd":10,"title":"New"}"#]
        );
    }

    #[test]
    fn focus_on_an_empty_workspace_has_null_window_fields() {
        let before = snapshot(1, &[(10, window(1, "A"))], Some(10));
        let after = snapshot(3, &[(10, window(1, "A"))], None);
        let events = json(&before.diff(&after));
        assert_eq!(
            events.last().unwrap(),
            r#"{"event":"focus_changed","hwnd":null,"title":null,"exe":null,"workspace":3,"monitor_id":"M1"}"#
        );
    }

    #[test]
    fn a_monitor_change_is_reported_once_with_the_new_list() {
        let before = snapshot(1, &[], None);
        let mut after = before.clone();
        after.monitors.push(monitor("M2", 2));
        after.shown.insert("M2".to_string(), 2);
        let events = before.diff(&after);
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(matches!(&events[0], Event::MonitorsChanged { monitors } if monitors.len() == 2));
    }

    #[test]
    fn filters_accept_only_known_event_names() {
        let names = ["focus_changed".to_string(), "config_reloaded".to_string()];
        assert_eq!(
            parse_filter(&names).unwrap(),
            ["focus_changed", "config_reloaded"]
        );
        assert_eq!(
            parse_filter(&["focus".to_string()]).unwrap_err(),
            "unknown event `focus`"
        );
    }

    #[test]
    fn every_event_name_is_listed() {
        let events = [
            Event::MonitorsChanged { monitors: vec![] },
            Event::WindowUnmanaged { hwnd: 0 },
            Event::WindowMoved {
                hwnd: 0,
                workspace: 0,
                previous: 0,
            },
            Event::PauseChanged { paused: false },
            Event::FullscreenChanged {
                hwnd: 0,
                fullscreen: true,
            },
            Event::ConfigReloaded { warnings: vec![] },
            Event::TitleChanged {
                hwnd: 0,
                title: String::new(),
            },
        ];
        for event in events {
            assert!(EVENT_NAMES.contains(&event.name()));
            let tag = serde_json::to_value(&event).unwrap()["event"].clone();
            assert_eq!(tag, event.name());
        }
    }
}
