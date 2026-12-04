//! Watcher for `%APPDATA%\dwmend\config.toml`.
//!
//! Editors save in several steps (truncate then write, or write a swap file
//! and rename it over the original), each raising its own event. Reading the
//! file after the first one can catch it empty or half-written, which still
//! parses: an empty file is a valid config that resets every setting and
//! rule to its default. So a burst of events becomes a single reload once
//! the file has been quiet for [`SETTLE`].

use crate::commands::Command;
use color_eyre::Result;
use color_eyre::eyre::eyre;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;
use std::time::Duration;

/// How long the config file must go without changing before it's reloaded.
const SETTLE: Duration = Duration::from_millis(200);

/// Spawn the file watcher. Holds the `Watcher` on the heap for its lifetime
/// (dropping it would unwatch the file). Returns the Watcher so main.rs can
/// keep it alive.
pub fn start(path: &Path, tx: Sender<Command>) -> Result<RecommendedWatcher> {
    let parent = path
        .parent()
        .ok_or_else(|| eyre!("config path `{}` has no parent directory", path.display()))?;
    let file = path.to_path_buf();

    let (changed_tx, changed_rx) = unbounded::<()>();
    std::thread::Builder::new()
        .name("dwmend-config-watch".into())
        .spawn(move || forward_settled(&changed_rx, SETTLE, &tx))
        .map_err(|e| eyre!("failed to spawn config watcher thread: {e}"))?;

    let mut watcher = RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            // Surface notify errors instead of silently dropping them — a
            // persistent failure here means hot-reload is dead and the user
            // would otherwise have no signal beyond "my edits don't take."
            let ev = match res {
                Ok(ev) => ev,
                Err(e) => {
                    tracing::warn!(error = %e, "config watcher error");
                    return;
                }
            };
            // Only react to events on our specific file.
            if !ev.paths.iter().any(|p| p == &file) {
                return;
            }
            match ev.kind {
                EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_) => {
                    let _ = changed_tx.send(());
                }
                _ => {}
            }
        },
        Config::default(),
    )?;

    // Watch the directory rather than the file so file-replace-via-rename
    // (Notepad / VS) still fires events.
    watcher.watch(parent, RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

/// Turn each burst of change notifications into one reload, sent once
/// `settle` has passed without another. Returns when either channel closes
/// (the watcher was dropped, or the daemon is gone).
fn forward_settled(changes: &Receiver<()>, settle: Duration, reload: &Sender<Command>) {
    while changes.recv().is_ok() {
        loop {
            match changes.recv_timeout(settle) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if reload.send(Command::ConfigChanged).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_burst_of_changes_reloads_once_after_it_settles() {
        let (changes_tx, changes_rx) = unbounded();
        let (reload_tx, reload_rx) = unbounded();
        let settle = Duration::from_millis(100);
        let worker = std::thread::spawn(move || forward_settled(&changes_rx, settle, &reload_tx));

        changes_tx.send(()).unwrap();
        changes_tx.send(()).unwrap();
        let before_last_change = Instant::now();
        changes_tx.send(()).unwrap();

        assert!(matches!(
            reload_rx.recv_timeout(Duration::from_secs(5)),
            Ok(Command::ConfigChanged)
        ));
        // Not on the first event: only once the file stopped changing.
        assert!(before_last_change.elapsed() >= settle);
        assert!(reload_rx.recv_timeout(settle * 3).is_err());

        drop(changes_tx);
        worker.join().unwrap();
    }

    #[test]
    fn a_half_written_save_reloads_once_and_other_files_are_ignored() {
        let dir = std::env::temp_dir().join(format!("dwmend-watch-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        std::fs::write(&config, "").unwrap();

        let (tx, rx) = unbounded();
        let watcher = start(&config, tx).unwrap();

        std::fs::write(dir.join("other.toml"), "x = 1").unwrap();
        assert!(rx.recv_timeout(SETTLE * 3).is_err());

        std::fs::write(&config, "[general]\n").unwrap();
        std::thread::sleep(SETTLE / 4);
        std::fs::write(&config, "[general]\nworkspace_count = 5\n").unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(Command::ConfigChanged)
        ));
        assert!(rx.recv_timeout(SETTLE * 3).is_err());

        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
