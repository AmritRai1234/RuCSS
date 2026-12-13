//! RuSS dev runtime (spec §11): CSS hot reload (M4), macro/view hot
//! reload (M9). Compiled only under the `hot-reload` feature of the
//! public `rs` crate; release builds ship no dev code and must not
//! pull in `notify` (see `cargo tree` evidence in the M4 report).
//!
//! The three tiers are fixed by the spec: style edits
//! re-parse+restyle (<50 ms, no compile), view-structure edits
//! re-parse+diff+patch (<100 ms, holes/state kept), Rust-expression
//! edits fall back to an incremental rebuild+restart with state
//! restore — the last two land at M9.

/// Debounce window coalescing editor save bursts (~30 ms per spec §11).
pub const DEFAULT_DEBOUNCE_MS: u64 = 30;
/// Pause between a failed/empty read and its single retry. Editors
/// truncate-and-rewrite files on save; a few ms covers the gap.
pub const READ_RETRY_DELAY_MS: u64 = 8;

#[cfg(feature = "hot-reload")]
mod watch;
#[cfg(feature = "hot-reload")]
pub use watch::{CssWatcher, ReloadEvent};

#[cfg(feature = "hot-reload")]
pub mod overlay;

/// Read a CSS file, treating an empty/failed read as a transient
/// mid-save state: wait a few ms and retry once. Returns the file
/// text, or the last error after the retry. (Empty text after retry
/// is returned as `Ok("")` — the caller decides whether an empty
/// stylesheet is an error; the watcher treats it as transient.)
pub fn read_css_with_retry(path: &std::path::Path) -> std::io::Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => Ok(text),
        _ => {
            std::thread::sleep(std::time::Duration::from_millis(READ_RETRY_DELAY_MS));
            std::fs::read_to_string(path)
        }
    }
}

/// Legacy placeholder kept for API compatibility with the M0 scaffold;
/// real watching is [`CssWatcher`] (feature `hot-reload`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Watcher {
    pub debounce_ms: u32,
}
