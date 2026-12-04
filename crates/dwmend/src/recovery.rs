//! Crash-recovery: persist the set of windows DWMend is keeping hidden so
//! that, if DWMend dies hard, they can be made visible again. The next
//! daemon start does that automatically; `dwmend restore` does it on demand.
//!
//! File: `%LOCALAPPDATA%\dwmend\hwnds.json`
//! Format: `[{"hwnd": <isize>, "pid": <u32>, "started": <u64>}, ...]` — the
//! windows DWMend hid (other workspaces, inactive stack members), each with
//! its owning process's id and start time. Windows recycles window handles,
//! so by the time a snapshot is read (after a reboot, say) a handle can name
//! an unrelated window; an entry is only acted on while the same process
//! still owns it. Windows an app hid itself (e.g. minimised to the tray) are
//! left out so recovery never pops them open. Older versions wrote bare
//! handles for every managed window; `dwmend restore` still accepts those,
//! automatic recovery skips them.
//!
//! Writes are atomic: write to `.tmp` then rename. The reaper does NOT
//! manage this file — only `manage` / `unmanage` paths in main do.
//!
//! ## Locking discipline
//!
//! Disk I/O — including the atomic rename — can stall arbitrarily on slow
//! storage (OneDrive sync, antivirus scan, network home). The main event
//! loop must therefore NOT hold the `Mutex<WindowManager>` across these
//! writes. `save_ids` takes a borrowed slice prepared by the caller from
//! a short critical section; `save(&WindowManager)` is a convenience for
//! one-shot startup writes where no other thread can possibly be waiting
//! on the lock.
//!
//! ## Periodic snapshot writer thread
//!
//! [`Writer`] dedicates a thread to the periodic snapshot path so a
//! stalled disk never freezes the event loop. The daemon `try_send`s a
//! sorted id-list each tick; the worker drains, coalesces, and writes.
//! The bounded(1) channel intentionally drops on overflow — a newer
//! snapshot supersedes any pending older one.
//!
//! ## Writing ahead of a hide
//!
//! The tick runs after each command, so on its own it would miss windows
//! hidden by a command that crashed or hung partway through (a workspace
//! switch hides the old workspace before showing the new one). So before
//! DWMend hides a window the snapshot doesn't list yet, it writes the
//! snapshot synchronously ([`save_ahead`], from
//! `WindowManager::record_before_hiding`): one write per workspace switch
//! at most. Every write carries a generation number, and an older one is
//! skipped, so the writer thread can't replace a newer list with a stale
//! one.
use crate::config::data_dir;
use crate::state::WindowManager;
use color_eyre::Result;
use color_eyre::eyre::eyre;
use crossbeam_channel::{Sender, TrySendError, bounded};
use dwmend_platform::window::Window;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;

/// A hidden window as recorded in the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct HiddenWindow {
    hwnd: isize,
    pid: u32,
    /// Start time of process `pid` (`FILETIME` ticks); 0 if it couldn't be read.
    started: u64,
}

impl HiddenWindow {
    /// `hwnd` with its current owning process, or `None` if it's gone.
    fn capture(hwnd: isize) -> Option<Self> {
        let w = Window(hwnd);
        let pid = w.process_id();
        (pid != 0).then(|| Self {
            hwnd,
            pid,
            started: w.process_start_time().unwrap_or(0),
        })
    }

    /// The window, if it still exists and the same process owns it.
    fn live_window(self) -> Option<Window> {
        (Self::capture(self.hwnd) == Some(self)).then_some(Window(self.hwnd))
    }
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(untagged)]
enum SnapshotEntry {
    Checked(HiddenWindow),
    /// A bare handle, as written by older versions.
    Legacy(isize),
}

fn parse_snapshot(bytes: &[u8]) -> serde_json::Result<Vec<SnapshotEntry>> {
    serde_json::from_slice(bytes)
}

pub fn snapshot_path() -> Result<PathBuf> {
    let dir = data_dir()?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join("hwnds.json"))
}

/// Atomically write the windows `ids` to the snapshot file, each with its
/// owning process. Caller is expected to already have copied the id list
/// out of `WindowManager` so this function can be invoked WITHOUT holding
/// the WM mutex — everything here is process queries and disk I/O.
pub fn save_ids(ids: &[isize]) -> Result<()> {
    let entries: Vec<HiddenWindow> = ids
        .iter()
        .filter_map(|&id| HiddenWindow::capture(id))
        .collect();
    let path = snapshot_path()?;
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec(&entries).map_err(|e| eyre!("serialize hwnds: {e}"))?;
    std::fs::write(&tmp, bytes).map_err(|e| eyre!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| eyre!("rename {}: {e}", path.display()))?;
    Ok(())
}

/// Convenience wrapper over [`save_ids`] for callers that already hold a
/// `WindowManager` reference (initial setup pass). Do NOT call this from
/// the event loop while holding `wm.lock()` — copy the ids first and use
/// `save_ids` instead.
pub fn save(wm: &WindowManager) -> Result<()> {
    save_at(next_generation(), &wm.hidden_window_ids())
}

/// Orders snapshot writes. The periodic writer thread and
/// [`save_ahead`] both write the file; each snapshot takes a number when
/// it's captured (under the WM lock), and one older than the last written
/// is skipped, so a slow periodic write can't replace a newer list.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// The generation on disk. Held for the whole write.
static WRITTEN: Mutex<u64> = Mutex::new(0);

/// Number a snapshot being captured now.
pub fn next_generation() -> u64 {
    GENERATION.fetch_add(1, Ordering::SeqCst) + 1
}

/// Write snapshot `generation` unless a newer one is already on disk.
pub fn save_at(generation: u64, ids: &[isize]) -> Result<()> {
    let mut written = WRITTEN.lock();
    if generation <= *written {
        return Ok(());
    }
    save_ids(ids)?;
    *written = generation;
    Ok(())
}

/// Write `ids` now, before the windows are hidden (see
/// `WindowManager::record_before_hiding`). Runs on the caller's thread.
pub fn save_ahead(ids: &[isize]) -> Result<()> {
    save_at(next_generation(), ids)
}

/// Called at daemon startup, before anything overwrites the snapshot. A
/// snapshot only survives an unclean exit (a clean one deletes it), so any
/// window it lists that is still hidden was hidden by a DWMend that crashed
/// or was killed: show it again so this session can manage it. Returns how
/// many windows were shown.
pub fn unhide_after_unclean_exit() -> usize {
    let entries = match snapshot_path()
        .and_then(|p| std::fs::read(&p).map_err(|e| eyre!("read {}: {e}", p.display())))
    {
        Ok(bytes) => parse_snapshot(&bytes).unwrap_or_default(),
        Err(_) => return 0, // no snapshot: the last session exited cleanly
    };
    let mut shown = 0;
    for entry in entries {
        // Bare handles can't be checked, and older versions also listed
        // windows apps had hidden themselves.
        let SnapshotEntry::Checked(hidden) = entry else {
            continue;
        };
        if let Some(w) = hidden.live_window()
            && !w.is_visible()
            && w.show().is_ok()
        {
            shown += 1;
        }
    }
    if shown > 0 {
        tracing::warn!(
            shown,
            "previous session ended uncleanly; showed the windows it had hidden"
        );
    }
    shown
}

/// Remove the snapshot — called on clean shutdown so a subsequent `restore`
/// is a no-op rather than touching live windows from a previous session.
pub fn clear() -> Result<()> {
    let path = snapshot_path()?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(eyre!("remove {}: {e}", path.display())),
    }
}

/// The `dwmend restore` subcommand: read the snapshot file, then for each HWND
/// uncloak + restore. Failures are non-fatal (some HWNDs will be dead).
pub fn run_restore() -> Result<()> {
    let path = snapshot_path()?;
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!("no snapshot to restore at {}", path.display());
            return Ok(());
        }
        Err(e) => return Err(eyre!("read {}: {e}", path.display())),
    };
    let entries =
        parse_snapshot(&bytes).map_err(|e| eyre!("parse snapshot {}: {e}", path.display()))?;

    let mut ok = 0usize;
    let mut gone = 0usize;
    for entry in entries {
        let window = match entry {
            SnapshotEntry::Checked(hidden) => hidden.live_window(),
            SnapshotEntry::Legacy(hwnd) => Some(Window(hwnd)).filter(|w| w.is_alive()),
        };
        let Some(w) = window else {
            gone += 1;
            continue;
        };
        // `show()` is `ShowWindowAsync(SW_SHOWNOACTIVATE)` — brings the
        // window back without stealing focus. `restore` un-minimises any
        // window that was minimised when DWMend died.
        let _ = w.show();
        let _ = w.restore();
        ok += 1;
    }
    tracing::info!(restored = ok, gone, "restore complete");
    // Whether successful or not, drop the snapshot — the next normal run
    // will rebuild it from scratch.
    let _ = std::fs::remove_file(&path);
    Ok(())
}

/// Background writer for periodic recovery snapshots.
///
/// Owns a worker thread that drains a bounded queue of id-lists and
/// writes the most recent one via [`save_ids`]. The producer side
/// (`submit`) is non-blocking: if the queue is full, the new snapshot is
/// dropped on the floor — a newer one is already inbound, and dropping
/// the oldest is the right policy because each snapshot is a complete
/// replacement of the previous file.
///
/// The daemon owns one of these. Dropping the [`Writer`] (or calling
/// [`Writer::shutdown`]) closes the channel; the worker drains its
/// remaining queue and exits.
pub struct Writer {
    tx: Sender<(u64, Vec<isize>)>,
    handle: Option<JoinHandle<()>>,
}

impl Writer {
    /// Spawn the worker thread. The worker reads `Vec<isize>` snapshots
    /// from a bounded(1) channel, coalesces consecutive items (always
    /// taking the latest), and writes to `hwnds.json`.
    pub fn start() -> Result<Self> {
        let (tx, rx) = bounded::<(u64, Vec<isize>)>(1);
        let handle = std::thread::Builder::new()
            .name("dwmend-recovery-writer".into())
            .spawn(move || {
                while let Ok(first) = rx.recv() {
                    // Coalesce: drain anything else queued (cap 1 means
                    // at most one) so we always write the freshest set.
                    let mut latest = first;
                    while let Ok(newer) = rx.try_recv() {
                        latest = newer;
                    }
                    if let Err(e) = save_at(latest.0, &latest.1) {
                        tracing::warn!(error = %e, "recovery snapshot write failed");
                    }
                }
                tracing::debug!("recovery writer thread exited");
            })
            .map_err(|e| eyre!("spawn dwmend-recovery-writer: {e}"))?;
        Ok(Self {
            tx,
            handle: Some(handle),
        })
    }

    /// Submit a snapshot for asynchronous write. Returns `true` if the
    /// snapshot was queued, `false` if the worker is still busy with a
    /// previous write (in which case the caller should retry next tick
    /// rather than treating the write as having happened).
    pub fn submit(&self, generation: u64, ids: Vec<isize>) -> bool {
        match self.tx.try_send((generation, ids)) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                // Worker still flushing the previous snapshot — typical
                // when the disk is briefly slow. The caller's diff check
                // will trip again next tick; nothing to log at warn here.
                tracing::trace!("recovery writer busy; deferring snapshot");
                false
            }
            Err(TrySendError::Disconnected(_)) => {
                tracing::warn!("recovery writer channel disconnected");
                false
            }
        }
    }

    /// Close the channel and wait for the worker to finish any pending
    /// write. Idempotent — a no-op if already shut down.
    pub fn shutdown(&mut self) {
        // Replacing `tx` with a closed channel drops the original sender
        // and lets the worker observe the disconnect on its next recv.
        let (closed_tx, closed_rx) = bounded::<(u64, Vec<isize>)>(0);
        drop(closed_rx);
        let live = std::mem::replace(&mut self.tx, closed_tx);
        drop(live);
        if let Some(h) = self.handle.take() {
            // Joining is bounded by however long the in-flight write
            // takes to complete; on a healthy disk this is microseconds.
            let _ = h.join();
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_current_and_legacy_snapshots() {
        let hidden = HiddenWindow {
            hwnd: 0x1234,
            pid: 42,
            started: 133_900_000_000_000_000,
        };
        let current = serde_json::to_vec(&[hidden]).unwrap();
        assert_eq!(
            parse_snapshot(&current).unwrap(),
            vec![SnapshotEntry::Checked(hidden)]
        );
        assert_eq!(
            parse_snapshot(b"[4660, 22]").unwrap(),
            vec![SnapshotEntry::Legacy(4660), SnapshotEntry::Legacy(22)]
        );
    }
}
