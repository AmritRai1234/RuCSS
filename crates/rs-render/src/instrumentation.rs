//! Instrumentation counters (added at M1, moved to per-instance at
//! M5 per the reviewer: "move the remaining global counters to app
//! context at START of M5").
//!
//! Spec §13 ("Instrumentation counters exposed in dev builds so
//! tests can assert **what did not update**") and §12 M5 ("a test
//! proves changing one signal updates only its dependent nodes")
//! both depend on these. Counting is always compiled in — no
//! dev/release divergence. These counters are owned by the
//! `Renderer` (frames/rebuilds/layout passes) or the layout
//! pipeline the caller drives — never process-global — so tests
//! run in parallel and assert absolute numbers instead of deltas
//! against a shared baseline. The shaping counter has lived on
//! `TextEngine` since M3.1.

/// Per-instance instrumentation counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    frames_drawn: u64,
    display_list_rebuilds: u64,
    layout_passes: u64,
}

impl Counters {
    pub fn new() -> Self {
        Self::default()
    }

    /// Frames actually submitted to the GPU.
    pub fn frames_drawn(&self) -> u64 {
        self.frames_drawn
    }

    /// Display-list rebuilds (scene changed → rebuilt chunks).
    pub fn display_list_rebuilds(&self) -> u64 {
        self.display_list_rebuilds
    }

    /// Layout passes run through this counter's pipeline.
    pub fn layout_passes(&self) -> u64 {
        self.layout_passes
    }

    pub fn inc_frames(&mut self) {
        self.frames_drawn += 1;
    }

    pub fn inc_rebuilds(&mut self) {
        self.display_list_rebuilds += 1;
    }

    pub fn inc_layout_pass(&mut self) {
        self.layout_passes += 1;
    }
}
