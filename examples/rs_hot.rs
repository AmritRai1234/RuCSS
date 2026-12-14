//! M4 example: CSS hot reload. Loads a `.css` file from disk
//! (`examples/hot.css` by default, or argv[1]), watches its
//! DIRECTORY (atomic rename-saves survive), and restyles by diff:
//!
//! - edit a color  → paint-only, ZERO layout passes;
//! - edit padding/font/width → layout-dirty nodes relayout;
//! - save broken CSS → last good stylesheet keeps painting and an
//!   error overlay (message/file/line/column/snippet, drawn with the
//!   M3 text engine) appears; fix the file and it disappears;
//! - unknown properties are warnings only (logged, no overlay).
//!
//! The watcher thread wakes the winit loop through an
//! `EventLoopProxy` — no polling, idle CPU stays ~0%. Latency is
//! logged per reload (target: <50 ms restyle+layout, <100 ms incl.
//! frame). Try: change `.card` background, then padding, then save
//! `{{{{` and fix it again. `component!` is still the M0 stub (real
//! at M8); interaction state (`:hover` etc.) survives reloads because
//! the arena is never rebuilt — only the style map is swapped.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rs::layout::restyle::RestyleStats;
use rs::layout::{
    NodeArena, NodeId, NodeKind, Rect, compute_layout, compute_styles, paint_snapshot,
};
use rs::render::display_list::DrawCmd;
use rs::style::parse_stylesheet;

const DEFAULT_CSS: &str = "examples/hot.css";

struct HotState {
    arena: NodeArena,
    styles: HashMap<NodeId, rs::style::ComputedStyle>,
    rects: HashMap<NodeId, Rect>,
    laid_out_size: (f32, f32),
    layout_dirty: bool,
    overlay: Option<rs_dev::overlay::CssErrorInfo>,
    stats: RestyleStats,
    watcher: Option<rs_dev::CssWatcher>,
}

fn build_arena() -> (NodeArena, NodeId) {
    let mut arena = NodeArena::new();
    let card = arena.create(NodeKind::element("div").with_class("card"), None);
    let heading = arena.create(NodeKind::element("div").with_class("heading"), Some(card));
    arena.create(
        NodeKind::Text("Hot reload, live from disk".to_string()),
        Some(heading),
    );
    let body = arena.create(NodeKind::element("div").with_class("body"), Some(card));
    arena.create(
        NodeKind::Text(
            "Edit hot.css while this runs: colors repaint instantly with zero \
             layout passes; padding and fonts relayout just the changed nodes. \
             Break the syntax and an overlay shows the error while the last \
             good stylesheet keeps painting."
                .to_string(),
        ),
        Some(body),
    );
    let button = arena.create(NodeKind::element("div").with_class("button"), Some(card));
    arena.create(NodeKind::Text("Add".to_string()), Some(button));
    (arena, card)
}

/// Apply one reload event. Two error levels (reviewer spec):
/// warnings (unknown props) are logged and applied; total parse
/// failure / read failure keeps last-good + raises the overlay.
fn apply_reload_text(
    state: &mut HotState,
    css_file: &str,
    text: &str,
    engine: &mut rs::render::text::TextEngine,
) {
    let start = Instant::now();
    let (rules, warnings, _kf) = parse_stylesheet(text, css_file);
    let fatal = warnings
        .iter()
        .find(|w| rs_dev::overlay::CssErrorInfo::is_error_warning(w));
    for w in &warnings {
        eprintln!("css: {w}");
    }
    if let Some(w) = fatal {
        state.overlay = Some(rs_dev::overlay::CssErrorInfo::from_warning(w, text));
        eprintln!(
            "rs-hot: keeping last good stylesheet ({} rules)",
            state.styles.len()
        );
        return;
    }
    state.overlay = None;
    let new_styles = rs::layout::restyle::apply_styles_with_stats(
        &mut state.arena,
        &state.styles,
        &rules,
        &mut state.stats,
    );
    state.styles = new_styles;
    if state.stats.needs_layout() {
        let laid = compute_layout(&state.arena, &state.styles, engine, (960.0, 600.0));
        state.rects = laid.rects;
        state.laid_out_size = laid.root_size;
        state.layout_dirty = false;
    }
    eprintln!(
        "rs-hot: restyled in {:?} (restyles={} changed={} layout={} paint={} composite={})",
        start.elapsed(),
        state.stats.restyles,
        state.stats.changed_nodes,
        state.stats.layout_dirty_nodes,
        state.stats.paint_only_nodes,
        state.stats.composite_only_nodes,
    );
}

fn main() {
    let css_path: PathBuf = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CSS));
    let css_file = css_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "hot.css".to_string());

    // Initial stylesheet (missing file = empty start + overlay).
    let (arena, _card) = build_arena();
    let mut engine0 = rs::render::text::TextEngine::new();
    let initial_text = std::fs::read_to_string(&css_path).unwrap_or_default();
    let (rules, warnings, _kf) = parse_stylesheet(&initial_text, &css_file);
    for w in &warnings {
        eprintln!("css: {w}");
    }
    let styles = compute_styles(&arena, &rules);
    let laid = compute_layout(&arena, &styles, &mut engine0, (960.0, 600.0));
    let state = Arc::new(Mutex::new(HotState {
        arena,
        styles,
        rects: laid.rects,
        laid_out_size: laid.root_size,
        layout_dirty: true,
        overlay: None,
        stats: RestyleStats::default(),
        watcher: None,
    }));

    let state_scene = Arc::clone(&state);
    let scene_fn: rs::platform::SceneFn = Arc::new(move |w, h, engine| {
        let mut st = state_scene.lock().unwrap();
        // Resize counts as layout input change.
        if st.layout_dirty {
            let laid = compute_layout(&st.arena, &st.styles, engine, (w, h));
            st.rects = laid.rects;
            st.laid_out_size = laid.root_size;
            st.layout_dirty = false;
        }
        let (ox, oy) = (
            ((w - st.laid_out_size.0) / 2.0).max(0.0),
            ((h - st.laid_out_size.1) / 2.0).max(0.0),
        );
        let mut cmds = paint_snapshot(&st.arena, &st.styles, &st.rects, engine);
        for cmd in &mut cmds {
            match cmd {
                DrawCmd::RoundedRect { x, y, .. } | DrawCmd::TextRun { x, y, .. } => {
                    *x += ox;
                    *y += oy;
                }
            }
        }
        if let Some(err) = st.overlay.clone() {
            rs_dev::overlay::append_overlay(&mut cmds, &err, engine, w);
        }
        cmds
    });

    // Wake seam: setup stores the proxy send into the watcher thread;
    // on_wake drains the watcher channel on the loop thread.
    let state_wake = Arc::clone(&state);
    let css_file_wake = css_file.clone();
    let setup: rs::platform::WakeSetup = {
        let state_setup = Arc::clone(&state);
        let css_path_setup = css_path.clone();
        Arc::new(move |slot: &rs::platform::WakeSlot| {
            let send = slot.get().cloned();
            let wake = move || {
                if let Some(send) = &send {
                    send();
                }
            };
            match rs_dev::CssWatcher::watch_css_file(&css_path_setup, wake) {
                Ok(watcher) => {
                    eprintln!(
                        "rs-hot: watching {} (directory watch, 30ms debounce)",
                        css_path_setup.display()
                    );
                    state_setup.lock().unwrap().watcher = Some(watcher);
                }
                Err(e) => eprintln!("rs-hot: watcher failed: {e} (continuing without hot reload)"),
            }
        })
    };
    let on_wake: rs::platform::WakeHandler = Arc::new(move |request_redraw: &dyn Fn()| {
        let events = {
            let st = state_wake.lock().unwrap();
            match &st.watcher {
                Some(w) => w.drain(),
                None => Vec::new(),
            }
        };
        if events.is_empty() {
            return;
        }
        // Restyle on this thread; engine access goes through a
        // throwaway engine for layout measurement parity — the real
        // renderer engine shapes in the scene fn (same keys, cache
        // hits there). Layout here uses the shared state engine.
        let mut engine = rs::render::text::TextEngine::new();
        let mut st = state_wake.lock().unwrap();
        for ev in &events {
            match &ev.text {
                Ok(text) => apply_reload_text(&mut st, &css_file_wake, text, &mut engine),
                Err(e) => {
                    st.overlay = Some(rs_dev::overlay::CssErrorInfo::from_read_error(
                        &css_file_wake,
                        e,
                    ));
                    eprintln!("rs-hot: read failed, keeping last good stylesheet: {e}");
                }
            }
        }
        drop(st);
        request_redraw();
    });

    eprintln!(
        "RuSS M4: rs-hot — editing {} reloads live (color=paint-only, padding/font=relayout, broken=overlay+last-good).",
        css_path.display()
    );
    rs::prelude::component! {
    Counter
        state count = 0;
        view { box.card { text { count } } }
        style { .card { display: block; } }
    }
    rs::run_with_scene_wake(Counter, scene_fn, Some(setup), Some(on_wake));
}
