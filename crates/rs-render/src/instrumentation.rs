//! Instrumentation counters (added at M1, per review instruction).
//!
//! Spec §13 ("Instrumentation counters exposed in dev builds so tests can
//! assert **what did not update**") and §12 M5 ("a test proves changing
//! one signal updates only its dependent nodes") both depend on these.
//! Counting is always compiled in — the counters are atomic increments on
//! code paths that already run; there is no dev/release divergence to
//! accidentally test against the wrong binary.

use std::sync::atomic::{AtomicU64, Ordering};

/// Frames actually submitted to the GPU (display list drawn + presented).
static FRAMES_DRAWN: AtomicU64 = AtomicU64::new(0);
/// Display-list rebuilds (scene changed → rebuilt chunks).
static DISPLAY_LIST_REBUILDS: AtomicU64 = AtomicU64::new(0);
/// Layout passes run (added m2.1 review point 5): M5's dirty-tree
/// tests assert a single-node change increments this by at most the
/// affected subtree — i.e. unchanged nodes are NOT relaid out. The
/// counter lives here (with the other always-on counters) so layout,
/// style and render assertions share one baseline-snapshot idiom.
/// Note: with today's rebuild-per-call Taffy tree every
/// `compute_layout` is one full pass; the counter makes that cost
/// visible until the persistent tree lands (deadline: M5).
static LAYOUT_PASSES: AtomicU64 = AtomicU64::new(0);

/// Text shaping runs (M3): one per `TextEngine::shape` cache miss —
/// i.e. per (text, font, width) combination actually shaped. Cache
/// hits do not increment it, so tests can assert an unchanged text
/// node is not reshaped (review instruction for M3).
static SHAPING_RUNS: AtomicU64 = AtomicU64::new(0);

/// Number of text shaping runs since startup.
pub fn shaping_runs() -> u64 {
    SHAPING_RUNS.load(Ordering::Relaxed)
}

pub(crate) fn inc_shaping() {
    SHAPING_RUNS.fetch_add(1, Ordering::Relaxed);
}

/// Number of frames drawn since startup.
pub fn frames_drawn() -> u64 {
    FRAMES_DRAWN.load(Ordering::Relaxed)
}

/// Number of display-list rebuilds since startup.
pub fn display_list_rebuilds() -> u64 {
    DISPLAY_LIST_REBUILDS.load(Ordering::Relaxed)
}

/// Number of layout passes run since startup.
pub fn layout_passes() -> u64 {
    LAYOUT_PASSES.load(Ordering::Relaxed)
}

pub(crate) fn inc_frames() {
    FRAMES_DRAWN.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn inc_rebuilds() {
    DISPLAY_LIST_REBUILDS.fetch_add(1, Ordering::Relaxed);
}

pub fn inc_layout_pass() {
    LAYOUT_PASSES.fetch_add(1, Ordering::Relaxed);
}
