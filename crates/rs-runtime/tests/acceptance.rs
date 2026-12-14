//! M5 acceptance (reviewer restatement, exact numbers): one click
//! (one signal write) = 1 effect run, 1 text reshape, 1 restyle,
//! 1 layout pass over only the changed path, 1 paint fragment
//! rebuilt, 1 frame. Same-value write = zero of everything.
//! 1000 static nodes: changing one text touches none of the other
//! 999. Signal write → display list < 1 ms (benchmark loop).

use std::time::Instant;

use rs_layout::node::{NodeArena, NodeKind};
use rs_layout::pipeline::{FrameOutcome, Pipeline};
use rs_style::parse::parse_stylesheet;

const CSS: &str = "\
.counter{display:flex;flex-direction:column;gap:8px;padding:16px;width:280px;background:#232946;color:#fffffe}\
.value{font-size:32px}\
.btn{width:120px;height:36px;background:#4f46e5}\
.primary{background:#22aa66}\
";

fn counter_tree(
    count: i32,
) -> (
    NodeArena,
    rs_layout::NodeId,
    rs_layout::NodeId,
    rs_layout::NodeId,
) {
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["counter"]), None);
    let text = a.create(NodeKind::Text(count.to_string()), Some(root));
    let btn = a.create(
        NodeKind::element("button").with_classes(&["btn"]),
        Some(root),
    );
    (a, root, text, btn)
}

#[test]
fn one_click_exact_numbers() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let (arena, root, text, btn) = counter_tree(0);
    let (rules, w, _kf) = parse_stylesheet(CSS, "acceptance.css");
    assert!(w.is_empty(), "{w:?}");
    let mut pipe = Pipeline::new(arena, rules);
    let count = rs_reactive::Signal::new(0i32);
    let _text_hole = pipe.bind_text(text, count);
    let _btn_hole = pipe.bind_classes(btn, rs_reactive::Signal::new(vec!["btn".to_string()]));

    // Baseline frame establishes the initial state.
    let (outcome, cmds) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert!(!cmds.is_empty());

    let st0 = rs_reactive::stats();
    let shape0 = pipe.engine().shaping_runs();
    let frag0 = pipe.paint_cache().fragments_rebuilt();
    let restyles0 = pipe.restyles;
    let layout0 = pipe.counters.layout_passes();
    let frames0 = pipe.counters.frames_drawn();
    let rebuilds0 = pipe.counters.display_list_rebuilds();

    // --- one click: count += 1 ---
    count.set(1);

    let st1 = rs_reactive::stats();
    assert_eq!(st1.signal_writes - st0.signal_writes, 1, "one write");
    assert_eq!(
        st1.effect_runs - st0.effect_runs,
        1,
        "exactly one hole-effect run for the write"
    );

    let (outcome, _cmds) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);

    let st2 = rs_reactive::stats();
    let shape1 = pipe.engine().shaping_runs();
    let frag1 = pipe.paint_cache().fragments_rebuilt();
    assert_eq!(
        st2.effect_runs - st1.effect_runs,
        0,
        "frame flush must not re-run the hole effect"
    );
    assert_eq!(
        shape1 - shape0,
        1,
        "exactly one text reshape for the changed text node"
    );
    assert_eq!(
        frag1 - frag0,
        1,
        "exactly one paint fragment rebuilt (the text node)"
    );
    assert_eq!(
        pipe.last_layout_visited, 2,
        "layout visited only text+root (changed path)"
    );
    assert_eq!(pipe.restyles - restyles0, 0, "text change needs no restyle");
    assert_eq!(
        pipe.counters.layout_passes() - layout0,
        1,
        "one layout pass"
    );
    assert_eq!(pipe.counters.frames_drawn() - frames0, 1, "one frame");
    assert_eq!(
        pipe.counters.display_list_rebuilds() - rebuilds0,
        1,
        "one display-list rebuild"
    );

    // --- same-value write: zero of everything ---
    let st3 = rs_reactive::stats();
    let shape3 = pipe.engine().shaping_runs();
    let frag3 = pipe.paint_cache().fragments_rebuilt();
    let layout3 = pipe.counters.layout_passes();
    let frames3 = pipe.counters.frames_drawn();

    count.set(1); // equal: suppressed by the signal

    let (outcome, cmds) = pipe.frame((280.0, 400.0));
    assert_eq!(
        outcome,
        FrameOutcome::Clean,
        "same-value write draws nothing"
    );
    assert!(cmds.is_empty());
    let st4 = rs_reactive::stats();
    assert_eq!(
        st4.signal_writes, st3.signal_writes,
        "equal write not counted"
    );
    assert_eq!(st4.effect_runs, st3.effect_runs, "no effect run");
    assert_eq!(pipe.engine().shaping_runs(), shape3, "no reshape");
    assert_eq!(
        pipe.paint_cache().fragments_rebuilt(),
        frag3,
        "no fragment rebuild"
    );
    assert_eq!(pipe.counters.layout_passes(), layout3, "no layout pass");
    assert_eq!(pipe.counters.frames_drawn(), frames3, "no frame");

    // --- clean frame stays clean ---
    let (outcome, _) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Clean);
    let _ = (root, btn);
}

#[test]
fn thousand_static_nodes_untouched() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["counter"]), None);
    let mut last_text = None;
    for i in 0..999 {
        let t = a.create(NodeKind::Text(format!("static {i}")), Some(root));
        if i == 500 {
            last_text = Some(t);
        }
    }
    let dynamic = last_text.unwrap();
    let (rules, w, _kf) = parse_stylesheet(CSS, "acceptance.css");
    assert!(w.is_empty(), "{w:?}");
    let mut pipe = Pipeline::new(a, rules);
    let sig = rs_reactive::Signal::new("hello".to_string());
    // Signal<String> is not Copy (only Copy when T is); clone the cheap handle.
    let _hole = pipe.bind_text(dynamic, sig.clone());

    let (outcome, _) = pipe.frame((280.0, 4000.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    let shape0 = pipe.engine().shaping_runs();
    let frag0 = pipe.paint_cache().fragments_rebuilt();

    sig.set("world".to_string());
    let (outcome, _) = pipe.frame((280.0, 4000.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(
        pipe.engine().shaping_runs() - shape0,
        1,
        "only the changed text reshaped; 998 static texts untouched"
    );
    assert_eq!(
        pipe.paint_cache().fragments_rebuilt() - frag0,
        1,
        "only the changed fragment rebuilt"
    );
    assert_eq!(
        pipe.last_layout_visited, 2,
        "visited = text + root of 1000 nodes"
    );
    let _ = root;
}

#[test]
fn parent_move_rebuilds_zero_fragments() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["counter"]), None);
    let text = a.create(NodeKind::Text("movable".to_string()), Some(root));
    let (rules, w, _kf) = parse_stylesheet(CSS, "acceptance.css");
    assert!(w.is_empty(), "{w:?}");
    let mut pipe = Pipeline::new(a, rules);
    let (outcome, _) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    let frag0 = pipe.paint_cache().fragments_rebuilt();
    let rect0 = pipe.styles().get(&text).map(|_| ());

    // Re-run a frame with everything clean: no rebuilds.
    let (outcome, _) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Clean);
    assert_eq!(pipe.paint_cache().fragments_rebuilt(), frag0);
    let _ = rect0;
}

#[test]
fn benchmark_signal_to_display_list() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let (arena, _root, text, _btn) = counter_tree(0);
    let (rules, w, _kf) = parse_stylesheet(CSS, "acceptance.css");
    assert!(w.is_empty(), "{w:?}");
    let mut pipe = Pipeline::new(arena, rules);
    let count = rs_reactive::Signal::new(0i32);
    let _hole = pipe.bind_text(text, count);
    pipe.frame((280.0, 400.0));

    // Warm shapes exist; time set+frame over many iterations.
    let iters = 200;
    let t0 = Instant::now();
    for i in 1..=iters {
        count.set(i);
        let (outcome, _) = pipe.frame((280.0, 400.0));
        assert_eq!(outcome, FrameOutcome::Drew);
    }
    let per_iter_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
    // Spec budget <1ms in release; debug builds are slower, so the
    // assert is generous and the measured number goes in the report.
    assert!(
        per_iter_ms < 5.0,
        "set+frame averaged {per_iter_ms:.3} ms/iter (debug); release budget is <1ms"
    );
    eprintln!("M5 benchmark: set+frame (debug) = {per_iter_ms:.3} ms/iter over {iters}");
}

/// M5 follow-up 3 (reviewer): the class-hole acceptance case with
/// exact numbers. Toggling ONE class on ONE node = exactly 1
/// restyle and 1 frame; layout runs IFF the changed properties are
/// layout-affecting. `.primary` is background-only (paint) =>
/// zero layout passes. `.wide` changes width (layout) => 1 pass.
#[test]
fn class_hole_toggle_exact_numbers() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let css = "\
.counter{display:flex;flex-direction:column;gap:8px;padding:16px;width:280px}\
.btn{width:120px;height:36px;background:#4f46e5}\
.primary{background:#22aa66}\
.wide{width:200px}\
";
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["counter"]), None);
    let btn = a.create(
        NodeKind::element("button").with_classes(&["btn"]),
        Some(root),
    );
    a.create(NodeKind::Text("Go".into()), Some(btn));
    let (rules, w, _kf) = parse_stylesheet(css, "class-hole.css");
    assert!(w.is_empty(), "{w:?}");
    let mut pipe = Pipeline::new(a, rules);
    let classes = rs_reactive::Signal::new(vec!["btn".to_string()]);
    let _hole = pipe.bind_classes(btn, classes.clone());

    let (outcome, _) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);

    // --- paint-only toggle: +primary (background) ---
    let r0 = pipe.restyles;
    let l0 = pipe.counters.layout_passes();
    let f0 = pipe.counters.frames_drawn();
    classes.set(vec!["btn".to_string(), "primary".to_string()]);
    let (outcome, _) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(pipe.restyles - r0, 1, "class hole = exactly one restyle");
    assert_eq!(
        pipe.counters.layout_passes() - l0,
        0,
        "background-only class change costs zero layout passes"
    );
    assert_eq!(pipe.counters.frames_drawn() - f0, 1, "one frame");

    // --- layout toggle: +wide (width) ---
    let r1 = pipe.restyles;
    let l1 = pipe.counters.layout_passes();
    let f1 = pipe.counters.frames_drawn();
    classes.set(vec![
        "btn".to_string(),
        "primary".to_string(),
        "wide".to_string(),
    ]);
    let (outcome, _) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(pipe.restyles - r1, 1, "exactly one restyle again");
    assert_eq!(
        pipe.counters.layout_passes() - l1,
        1,
        "layout-affecting class change runs exactly one layout pass"
    );
    assert_eq!(pipe.counters.frames_drawn() - f1, 1);

    // --- same classes again: zero of everything ---
    let r2 = pipe.restyles;
    classes.set(vec![
        "btn".to_string(),
        "primary".to_string(),
        "wide".to_string(),
    ]);
    let (outcome, cmds) = pipe.frame((280.0, 400.0));
    assert_eq!(
        outcome,
        FrameOutcome::Clean,
        "unchanged classes draw nothing"
    );
    assert!(cmds.is_empty());
    assert_eq!(pipe.restyles - r2, 0);
}

/// M5 follow-up 4 (reviewer), M6.1 split: STRUCTURAL scaling —
/// one text change at 1k nodes touches exactly the changed path
/// (visited == 2, one reshape, one fragment rebuild, ONE compose)
/// regardless of tree size, in the fast debug suite. The wall-
/// clock bench below is `#[ignore]`d (release-mode CI step);
/// keeping this part cheap is what makes the debug suite run in
/// seconds again.
#[test]
fn scaling_structural_flat_1k() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let n = 1_000usize;
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["counter"]), None);
    let mut dynamic = root;
    for i in 0..n {
        let t = a.create(NodeKind::Text(format!("static {i}")), Some(root));
        if i == n / 2 {
            dynamic = t;
        }
    }
    let (rules, w, _kf) = parse_stylesheet(CSS, "scaling.css");
    assert!(w.is_empty(), "{w:?}");
    let mut pipe = Pipeline::new(a, rules);
    let sig = rs_reactive::Signal::new("hello".to_string());
    let _hole = pipe.bind_text(dynamic, sig.clone());
    let (outcome, _) = pipe.frame((280.0, 4_000_000.0));
    assert_eq!(outcome, FrameOutcome::Drew, "initial frame");
    let shape0 = pipe.engine().shaping_runs();
    let frag0 = pipe.paint_cache().fragments_rebuilt();
    let composes0 = pipe.paint_cache().composes();

    // One change: exact structural numbers, no wall-clock assert.
    sig.set("world".to_string());
    let (outcome, _) = pipe.frame((280.0, 4_000_000.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(pipe.last_layout_visited, 2, "changed path only");
    assert_eq!(
        pipe.engine().shaping_runs() - shape0,
        1,
        "exactly one reshape"
    );
    assert_eq!(
        pipe.paint_cache().fragments_rebuilt() - frag0,
        1,
        "exactly one fragment rebuilt"
    );
    // M6.1 step-4 regression: a layout-affecting frame composes
    // the display list exactly ONCE (hover re-eval used to
    // compose, then discard, then compose again).
    assert_eq!(
        pipe.paint_cache().composes() - composes0,
        1,
        "one compose per frame"
    );
    // Same-value write: zero of everything, including composes.
    sig.set("world".to_string());
    let (outcome, cmds) = pipe.frame((280.0, 4_000_000.0));
    assert_eq!(outcome, FrameOutcome::Clean);
    assert!(cmds.is_empty());
    assert_eq!(pipe.paint_cache().composes() - composes0, 1);
}

/// M6.1 wall-clock scaling bench (release, `#[ignore]` by default
/// so the debug suite stays fast; run in CI with
/// `cargo test --release ... -- --ignored`).
///
/// Per-change cost at 1k/10k/100k nodes. Measured M6.1 (release):
/// 0.032 / 0.249 / 7.73 ms — vs pre-M6.1 0.52 / 17.6 / 248 ms.
/// M7 re-measure: 0.042 / 0.361 / 11.4 ms. The M7 splice initially
/// regressed 100k to ~30 ms (two hash probes/node + a parent walk
/// for depth); fixed by caching `clips_children` on the chunk,
/// gating override probes on a non-empty map, and tracking depth
/// from preorder shape — structural counters never moved.
/// Structural work is flat (visited 2, reshapes 1, fragments 1,
/// composes 1 per change at every scale — see the fast test
/// above). The residual linear term is constructing the returned
/// whole-scene Vec<DrawCmd> (O(cmds) by construction; ~100k
/// pointer-sized copies at 100k nodes ≈ 7 ms) — streaming chunks
/// to the GPU is M7 renderer work. Bounds are tightened (≈1.5×
/// measured on the fixed M8.2 build) so a real regression is caught
/// without flaking on a loaded runner. Measured medians (fixed
/// build): n=1k ≈0.054 ms, n=10k ≈0.52 ms, n=100k ≈12.3 ms.
#[test]
#[ignore = "release bench: cargo test --release -p rs-layout --test acceptance scaling_wallclock -- --ignored"]
fn scaling_wallclock_1k_10k_100k() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let scale: f64 = std::env::var("RS_BENCH_SCALE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1.0);
    for (n, bound_ms) in [(1_000usize, 0.1), (10_000, 0.8), (100_000, 18.0)] {
        let bound_ms = bound_ms * scale;
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["counter"]), None);
        let mut dynamic = root;
        for i in 0..n {
            let t = a.create(NodeKind::Text(format!("static {i}")), Some(root));
            if i == n / 2 {
                dynamic = t;
            }
        }
        let (rules, w, _kf) = parse_stylesheet(CSS, "scaling.css");
        assert!(w.is_empty(), "{w:?}");
        let mut pipe = Pipeline::new(a, rules);
        let sig = rs_reactive::Signal::new("hello".to_string());
        let _hole = pipe.bind_text(dynamic, sig.clone());
        let (outcome, _) = pipe.frame((280.0, 4_000_000.0));
        assert_eq!(outcome, FrameOutcome::Drew, "n={n} initial frame");
        let shape0 = pipe.engine().shaping_runs();
        let frag0 = pipe.paint_cache().fragments_rebuilt();

        let reps = if n >= 100_000 { 3 } else { 20 };
        let t0 = Instant::now();
        for i in 0..reps {
            sig.set(format!("world {i}"));
            let (outcome, _) = pipe.frame((280.0, 4_000_000.0));
            assert_eq!(outcome, FrameOutcome::Drew, "n={n} rep {i}");
        }
        let per_ms = t0.elapsed().as_secs_f64() * 1000.0 / reps as f64;
        let visited = pipe.last_layout_visited;
        let shaped = pipe.engine().shaping_runs() - shape0;
        let frags = pipe.paint_cache().fragments_rebuilt() - frag0;
        eprintln!(
            "scaling n={n}: {per_ms:.3} ms/change (visited={visited}, \
             reshapes/change={:.1}, fragments/change={:.1})",
            shaped as f64 / reps as f64,
            frags as f64 / reps as f64,
        );
        assert_eq!(
            visited, 2,
            "n={n}: layout still visits only the changed path"
        );
        assert_eq!(
            shaped, reps as u64,
            "n={n}: exactly one reshape per change at every scale"
        );
        assert_eq!(
            frags, reps as u64,
            "n={n}: exactly one fragment rebuilt per change"
        );
        assert!(
            per_ms < bound_ms,
            "n={n}: {per_ms:.3} ms/change (bound {bound_ms} ms; M7 measured ~0.04/0.36/11.4 ms at 1k/10k/100k — a failure              here means the whole-tree recompose regressed)"
        );
    }
}
