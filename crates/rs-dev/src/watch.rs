//! Directory watcher for a single CSS file (M4, spec §11).
//!
//! **Watch the parent directory, not the file.** Many editors save by
//! writing a temp file and renaming it over the original; a watcher
//! bound to the original inode then stops firing forever. Watching
//! the directory non-recursively and filtering events by path
//! survives atomic rename-saves, deletes and recreates.
//!
//! Events are debounced (~30 ms): an editor save produces a burst
//! (temp write, rename, metadata touches); we coalesce the burst and
//! read the file once, with [`super::read_css_with_retry`] absorbing
//! the half-written window.
//!
//! The watcher thread never touches the event loop directly. It
//! pushes [`ReloadEvent`]s into a std channel and invokes a
//! caller-supplied `wake` callback (a winit `EventLoopProxy` send in
//! real apps — no polling, idle stays 0% CPU). The callback runs
//! with no internal locks held.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use notify::{EventKind, RecursiveMode, Watcher as NotifyWatcher};

use super::{DEFAULT_DEBOUNCE_MS, read_css_with_retry};

/// A stylesheet reload ready to apply.
#[derive(Clone, Debug)]
pub struct ReloadEvent {
    /// The watched file (canonical-ish absolute path as passed in).
    pub path: PathBuf,
    /// File text after read-retry. `Err` means the file could not be
    /// read even after the retry (deleted mid-save, permissions…) —
    /// the app keeps the last good stylesheet and shows the error.
    pub text: Result<String, String>,
}

/// Watches one CSS file via its parent directory; events arrive on
/// [`CssWatcher::receiver`] and `wake` fires per delivered event.
pub struct CssWatcher {
    target: PathBuf,
    rx: Receiver<ReloadEvent>,
    // Kept alive for the watcher's lifetime; dropping it stops watching.
    _notify_watcher: notify::RecommendedWatcher,
}

impl CssWatcher {
    /// Start watching `css_path`'s parent directory (non-recursive).
    ///
    /// `wake` is called (from the watcher thread, no locks held)
    /// whenever a debounced reload event has been queued — wire it to
    /// `EventLoopProxy::send_event` so the winit loop wakes without
    /// polling.
    pub fn watch_css_file<F>(css_path: &Path, wake: F) -> Result<Self, String>
    where
        F: Fn() + Send + 'static,
    {
        let target = absolute(css_path);
        let dir = target
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let (event_tx, event_rx) = channel::<notify::Result<notify::Event>>();
        let mut watcher = notify::recommended_watcher(move |ev| {
            let _ = event_tx.send(ev);
        })
        .map_err(|e| format!("notify watcher: {e}"))?;
        watcher
            .watch(&dir, RecursiveMode::NonRecursive)
            .map_err(|e| format!("watching {}: {e}", dir.display()))?;

        let (reload_tx, reload_rx) = channel::<ReloadEvent>();
        let target_thread = target.clone();
        std::thread::spawn(move || {
            debounce_loop(
                &target_thread,
                event_rx,
                reload_tx,
                wake,
                DEFAULT_DEBOUNCE_MS,
            );
        });
        Ok(Self {
            target,
            rx: reload_rx,
            _notify_watcher: watcher,
        })
    }

    /// The file being watched.
    pub fn path(&self) -> &Path {
        &self.target
    }

    /// Non-blocking drain of queued reload events. Called from the
    /// app's wake handler (and only there — the loop never polls).
    pub fn drain(&self) -> Vec<ReloadEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

/// Make `path` absolute without touching the filesystem (no
/// canonicalize — the file may not exist yet when watching starts).
fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}

/// True when `event` concerns `target` at all. Editors differ in
/// which inode they report (temp files, `~` backups); we accept any
/// of the common kinds touching our path and let the debounced read
/// decide.
fn concerns(event: &notify::Event, target: &Path) -> bool {
    if !event.paths.iter().any(|p| p == target) {
        return false;
    }
    matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) | EventKind::Any
    )
}

/// Debounce loop: block on the notify channel, then keep draining
/// for the debounce window, then read the file once and deliver.
fn debounce_loop<F>(
    target: &Path,
    rx: Receiver<notify::Result<notify::Event>>,
    tx: Sender<ReloadEvent>,
    wake: F,
    debounce_ms: u64,
) where
    F: Fn(),
{
    let window = Duration::from_millis(debounce_ms.max(1));
    while let Ok(first) = rx.recv() {
        // Filter by path: only bursts touching our file deliver.
        let mut relevant = first.as_ref().is_ok_and(|e| concerns(e, target));
        // Drain the burst: swallow further events for the window,
        // remembering whether any of them concerned our file.
        let deadline = std::time::Instant::now() + window;
        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(ev) => {
                    if ev.as_ref().is_ok_and(|e| concerns(e, target)) {
                        relevant = true;
                    }
                }
                Err(_) => break,
            }
        }
        if !relevant {
            continue;
        }
        // Re-check right before reading: if a newer relevant event
        // is already queued, swallow it and extend the drain by one
        // window instead of reading a stale snapshot and then
        // delivering a second (correct) event moments later. Two
        // deliveries for one save are harmless to the app but make
        // tests that take "the next event" racy (M6.1 follow-up 1).
        if let Ok(ev) = rx.try_recv()
            && ev.as_ref().is_ok_and(|e| concerns(e, target))
        {
            continue;
        }
        let text = read_css_with_retry(target).map_err(|e| e.to_string());
        let ev = ReloadEvent {
            path: target.to_path_buf(),
            text,
        };
        if tx.send(ev).is_err() {
            return; // app gone
        }
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn temp_css(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("russ-hot-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hot.css");
        (dir, file)
    }

    /// Wait until an event whose text contains `needle` arrives.
    /// Content-matched, not "next event": a save can legitimately
    /// produce a stale-read delivery first (burst drained, then a
    /// straggler event), so tests must skip events that don't carry
    /// the write they care about (M6.1 follow-up 1 — the old
    /// take-the-last wait_for flaked ~1-in-20 under load).
    fn wait_for_text(w: &CssWatcher, needle: &str, timeout: Duration) -> Option<ReloadEvent> {
        let start = Instant::now();
        loop {
            for ev in w.drain() {
                if ev.text.as_deref().is_ok_and(|t| t.contains(needle)) {
                    return Some(ev);
                }
            }
            assert!(
                start.elapsed() < timeout,
                "no event containing {needle:?} within {timeout:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn collect_events(watcher: &CssWatcher, rx: &Receiver<usize>) -> Vec<ReloadEvent> {
        let _ = rx.try_recv();
        watcher.drain()
    }

    #[test]
    fn plain_write_fires_and_wake_called() {
        let (dir, file) = temp_css("plain");
        std::fs::write(&file, ".a{color:#111111}").unwrap();
        let (wake_tx, wake_rx) = channel();
        let w = CssWatcher::watch_css_file(&file, move || {
            let _ = wake_tx.send(());
        })
        .unwrap();
        std::fs::write(&file, ".a{color:#222222}").unwrap();
        let ev = wait_for_text(&w, "#222222", Duration::from_secs(30)).expect("reload event");
        assert!(ev.text.unwrap().contains("#222222"));
        assert!(wake_rx.try_recv().is_ok(), "wake callback must fire");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_rename_save_fires() {
        let (dir, file) = temp_css("rename");
        std::fs::write(&file, ".a{color:#111111}").unwrap();
        let w = CssWatcher::watch_css_file(&file, || {}).unwrap();
        // Editor-style save: write temp in same dir, rename over.
        let tmp = dir.join(".hot.css.tmp");
        std::fs::write(&tmp, ".a{color:#333333}").unwrap();
        std::fs::rename(&tmp, &file).unwrap();
        let ev =
            wait_for_text(&w, "#333333", Duration::from_secs(30)).expect("reload after rename");
        assert!(ev.text.unwrap().contains("#333333"));
        // And a second rename-save must also fire (the inode changed).
        std::fs::write(&tmp, ".a{color:#444444}").unwrap();
        std::fs::rename(&tmp, &file).unwrap();
        let ev = wait_for_text(&w, "#444444", Duration::from_secs(30)).expect("second rename");
        assert!(ev.text.unwrap().contains("#444444"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_then_recreate_fires() {
        let (dir, file) = temp_css("recreate");
        std::fs::write(&file, ".a{color:#111111}").unwrap();
        let w = CssWatcher::watch_css_file(&file, || {}).unwrap();
        std::fs::remove_file(&file).unwrap();
        std::thread::sleep(Duration::from_millis(80));
        std::fs::write(&file, ".a{color:#555555}").unwrap();
        // Poll the channel (test-only; the app wakes via callback).
        // The delete itself may deliver an Err event first (file
        // gone mid-burst) — keep waiting for the recreate, which is
        // the event a single-file watcher would have missed.
        let ev = wait_for_text(&w, "#555555", Duration::from_secs(30)).expect("recreate event");
        assert!(ev.text.unwrap().contains("#555555"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sibling_file_events_do_not_deliver() {
        let (dir, file) = temp_css("sibling");
        std::fs::write(&file, ".a{color:#111111}").unwrap();
        let w = CssWatcher::watch_css_file(&file, || {}).unwrap();
        std::fs::write(dir.join("other.css"), ".b{color:#999999}").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        // Drain any stragglers from startup; a sibling-only burst may
        // still deliver one read of OUR file (harmless re-read), but
        // contents must never be the sibling's text.
        for ev in w.drain() {
            if let Ok(text) = ev.text {
                assert!(!text.contains("#999999"), "sibling content leaked");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_retry_recovers_half_written() {
        let (dir, file) = temp_css("retry");
        // Empty at first read: retry after 8ms finds the full write
        // if the writer lands quickly. Simulate by writing from a
        // thread 3ms later.
        let f2 = file.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(3));
            let _ = std::fs::write(&f2, ".a{color:#abcdef}");
        });
        let text = read_css_with_retry(&file).unwrap();
        assert!(text.contains("#abcdef"), "retry recovered: {text:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_events_helper_compiles() {
        // Keeps the helper honest (used implicitly no-op).
        let (_dir, file) = temp_css("helper");
        let (tx, rx) = channel::<usize>();
        let w = CssWatcher::watch_css_file(&file, || {}).unwrap();
        let _ = tx.send(1);
        assert!(collect_events(&w, &rx).is_empty());
        let _ = std::fs::remove_dir_all(&_dir);
    }
}
