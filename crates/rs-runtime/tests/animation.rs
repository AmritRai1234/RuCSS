//! M7 animation acceptance — stepped-clock, exact counters.
//!
//! The headline assertion is the composite fast path over 60
//! stepped frames: an animated `scale` changes ONLY the per-node
//! uniform. Across the whole flight: zero additional restyles
//! after the press frame, zero layout passes, zero fragment
//! rebuilds, zero text reshapes; the frame draws (matrix changes)
//! but nothing structural moves. Also covered: interruption from
//! the live interpolated value, reload snap, mount-no-transition,
//! keyframes (infinite alternate pulse, finite forwards fill,
//! omitted endpoint), layout/paint-property animations paying
//! their honest category costs, node-removal cancellation,
//! reduced motion, and inverse-transform hit testing.

use rs_layout::anim::{AnimValue, TransformFn};
use rs_layout::input::{InputEvent, MouseButton};
use rs_layout::node::{NodeArena, NodeId, NodeKind};
use rs_layout::{FrameOutcome, Pipeline};
use rs_render::display_list::Affine2;
use rs_style::parse::parse_stylesheet;

const AVAIL: (f32, f32) = (800.0, 600.0);

/// (pipeline, root, button)
fn build(css: &str) -> (Pipeline, NodeId, NodeId) {
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
    let btn = a.create(
        NodeKind::element("button").with_classes(&["btn"]),
        Some(root),
    );
    a.create(NodeKind::Text("Add".into()), Some(btn));
    let (rules, warnings, kf) = parse_stylesheet(css, "test.css");
    assert!(warnings.is_empty(), "fixture CSS clean: {warnings:?}");
    let mut pipe = Pipeline::new(a, rules);
    pipe.set_keyframes(kf);
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    (pipe, root, btn)
}

fn scale_of(v: Option<AnimValue>) -> f32 {
    match v {
        Some(AnimValue::TransformList(fns)) => fns.iter().find_map(|f| match f {
            TransformFn::Scale(x, _) => Some(*x),
            _ => None,
        }),
        Some(AnimValue::Matrix(m)) => Some(m.a),
        _ => None,
    }
    .unwrap_or(f32::NAN)
}

fn opacity_of(v: Option<AnimValue>) -> f32 {
    match v {
        Some(AnimValue::Number(x)) => x,
        _ => f32::NAN,
    }
}

/// Advance the stepped clock by `dt` and run one frame (the loop
/// the platform's vsync would drive: `advance_time` + `frame`).
fn step(pipe: &mut Pipeline, dt: u64) -> FrameOutcome {
    pipe.advance_time(dt);
    pipe.frame(AVAIL).0
}

/// Class driver: a `Signal<Vec<String>>` bound via `bind_classes`
/// (the same hole the macro will emit). Toggling the signal runs
/// its effect, which sets `restyle_needed`, so the next frame's
/// class-hole block recomputes the style and starts transitions —
/// the path a real click handler takes. (Writing the arena
/// directly would bypass the pipeline entirely.)
fn class_signal(pipe: &Pipeline, btn: NodeId) -> rs_reactive::Signal<Vec<String>> {
    let sig = rs_reactive::Signal::new(vec!["btn".to_string()]);
    // Effect is a Copy arena handle (dropping it does not dispose
    // the subscription), so the hole lives for the test's runtime.
    let _hole = pipe.bind_classes(btn, sig.clone());
    let _ = _hole;
    sig
}

fn toggle(sig: &rs_reactive::Signal<Vec<String>>, on: bool) {
    sig.set(if on {
        vec!["btn".to_string(), "on".to_string()]
    } else {
        vec!["btn".to_string()]
    });
}

// ---------------------------------------------------------------- fast path

/// M7 acceptance: `.primary:active { scale: 0.96 }` + a 200 ms
/// linear transition, over 60 stepped frames at 16 ms. After the
/// press frame EVERY flight frame must show: restyles +0, layout
/// passes +0, fragment rebuilds +0, reshapes +0 — while still
/// drawing each frame (the matrix moved) and landing exactly on
/// 0.96, about the button's center.
#[test]
fn active_scale_fast_path_sixty_frames_zero_counters() {
    let css = r#"
        .root { display: flex; flex-direction: column; padding: 20px; width: 400px; }
        .btn { background: #4f46e5; color: #ffffff; padding: 10px 20px;
               transition: scale 200ms linear; }
        .btn:active { scale: 0.96; }
    "#;
    let (mut pipe, _root, btn) = build(css);
    let (bx, by, bw, bh) = pipe.rect_of(btn);
    let (cx, cy) = (bx + bw / 2.0, by + bh / 2.0);

    pipe.dispatch(InputEvent::PointerPress {
        x: cx,
        y: cy,
        button: MouseButton::Left,
    });
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);

    // t=0 value: still pristine (no scale) — and no matrix needed.
    let s0 = scale_of(pipe.animated_value(btn, "scale"));
    assert!(
        !s0.is_finite() || (s0 - 1.0).abs() < 1e-6,
        "t=0 scale: {s0}"
    );

    let restyles0 = pipe.interaction_changed;
    let layouts0 = pipe.counters.layout_passes();
    let frags0 = pipe.paint_cache().fragments_rebuilt();
    let reshapes0 = pipe.engine().shaping_runs();

    let mut drew = 0u32;
    for _ in 0..60 {
        match step(&mut pipe, 16) {
            FrameOutcome::Drew => drew += 1,
            FrameOutcome::Clean => {}
        }
    }
    // 200ms / 16ms ≈ 13 flight frames; the rest must be Clean.
    assert!(
        (11..=15).contains(&drew),
        "flight frames drawn: {drew} (expected ~13)"
    );
    assert_eq!(
        pipe.interaction_changed - restyles0,
        0,
        "zero restyles during the flight"
    );
    assert_eq!(
        pipe.counters.layout_passes() - layouts0,
        0,
        "zero layout passes during the flight"
    );
    assert_eq!(
        pipe.paint_cache().fragments_rebuilt() - frags0,
        0,
        "zero fragment rebuilds during the flight"
    );
    assert_eq!(
        pipe.engine().shaping_runs() - reshapes0,
        0,
        "zero text reshapes during the flight"
    );
    // Settled: no live animations, frames Clean.
    assert_eq!(pipe.live_animations(), 0, "transition retired at end");
    assert_eq!(step(&mut pipe, 16), FrameOutcome::Clean);

    // Final matrix: uniform 0.96 about the button center.
    let m = pipe
        .world_matrices()
        .get(&btn)
        .copied()
        .unwrap_or(Affine2::IDENTITY);
    assert!(
        (m.a - 0.96).abs() < 1e-4 && (m.d - 0.96).abs() < 1e-4,
        "scale matrix: {m:?}"
    );
    assert!((m.apply(cx, cy).0 - cx).abs() < 1e-3, "center x invariant");
    assert!((m.apply(cx, cy).1 - cy).abs() < 1e-3, "center y invariant");

    // Release: transition runs back to 1.0 with the same zeroes.
    pipe.dispatch(InputEvent::PointerRelease {
        x: cx,
        y: cy,
        button: MouseButton::Left,
    });
    pipe.frame(AVAIL);
    let layouts1 = pipe.counters.layout_passes();
    let frags1 = pipe.paint_cache().fragments_rebuilt();
    for _ in 0..20 {
        step(&mut pipe, 16);
    }
    assert_eq!(pipe.counters.layout_passes() - layouts1, 0);
    assert_eq!(pipe.paint_cache().fragments_rebuilt() - frags1, 0);
    let m = pipe
        .world_matrices()
        .get(&btn)
        .copied()
        .unwrap_or(Affine2::IDENTITY);
    assert!(m.is_identity(), "back to identity after release: {m:?}");
}

// ---------------------------------------------------------------- interruption

/// A transition retargeted mid-flight starts from the CURRENT
/// interpolated value, not the old end. Opacity 0 → 1 over
/// 1000 ms linear; at t=400 (value 0.4) toggle the class off;
/// the return flight must pass through ~0.2 at its midpoint and
/// land on 0 at +1000 ms.
#[test]
fn interruption_starts_from_current_value() {
    let css = r#"
        .root { display: flex; padding: 10px; width: 300px; }
        .btn { background: #3366ff; padding: 10px; opacity: 0;
               transition: opacity 1000ms linear; }
        .btn.on { opacity: 1; }
    "#;
    let (mut pipe, _root, btn) = build(css);
    let sig = class_signal(&pipe, btn);

    // Class on -> 0→1 flight.
    toggle(&sig, true);
    pipe.frame(AVAIL);
    for _ in 0..25 {
        step(&mut pipe, 16); // ~400 ms
    }
    let mid = opacity_of(pipe.animated_value(btn, "opacity"));
    assert!(
        (mid - 0.4).abs() < 0.03,
        "mid-flight opacity ~0.4, got {mid}"
    );

    // Retarget at t≈400: 0.4 → 0 over 1000 ms.
    toggle(&sig, false);
    pipe.frame(AVAIL);
    // One frame at the toggle instant: value still ≈0.4 (the new
    // flight starts FROM current; it must not snap to 1.0 or 0).
    let at_toggle = opacity_of(pipe.animated_value(btn, "opacity"));
    assert!(
        (at_toggle - 0.4).abs() < 0.05,
        "retarget starts from live value, got {at_toggle}"
    );
    for _ in 0..31 {
        step(&mut pipe, 16); // ~+500 ms → halfway back ≈ 0.2
    }
    let half_back = opacity_of(pipe.animated_value(btn, "opacity"));
    assert!(
        (half_back - 0.2).abs() < 0.04,
        "halfway back ~0.2, got {half_back}"
    );
    for _ in 0..40 {
        step(&mut pipe, 16); // past the return flight's end
    }
    assert_eq!(pipe.live_animations(), 0, "return flight retired");
}

// ---------------------------------------------------------------- reload snap

/// Transitions SNAP on reload (the M4 decision, kept for M7):
/// mid-flight, a stylesheet swap lands on the new end value in
/// one frame and drops the running transition.
#[test]
fn reload_snaps_running_transition() {
    let css1 = r#"
        .root { display: flex; padding: 10px; width: 300px; }
        .btn { background: #3366ff; padding: 10px; opacity: 0.2;
               transition: opacity 1000ms linear; }
        .btn.on { opacity: 1; }
    "#;
    let css2 = r#"
        .root { display: flex; padding: 10px; width: 300px; }
        .btn { background: #3366ff; padding: 10px; opacity: 0.8;
               transition: opacity 1000ms linear; }
        .btn.on { opacity: 0.6; }
    "#;
    let (mut pipe, _root, btn) = build(css1);
    let sig = class_signal(&pipe, btn);
    toggle(&sig, true);
    pipe.frame(AVAIL);
    for _ in 0..25 {
        step(&mut pipe, 16); // mid-flight ≈ 0.52
    }
    let mid = opacity_of(pipe.animated_value(btn, "opacity"));
    assert!((mid - 0.52).abs() < 0.06, "mid-flight ~0.52, got {mid}");
    assert!(pipe.live_animations() > 0);

    let (rules2, _w, _kf) = parse_stylesheet(css2, "test.css");
    pipe.reload_styles(rules2);
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(
        pipe.live_animations(),
        0,
        "reload drops running transitions"
    );
    // Pristine style carries the new value immediately (snap):
    // `.btn.on` in css2 resolves 0.6, and the node still carries
    // the `on` class — while the flight was heading for css1's 1.0.
    let eff = pipe.styles().get(&btn).expect("styled").opacity;
    assert!(
        (eff - 0.6).abs() < 1e-6,
        "snapped to new computed 0.6, got {eff}"
    );
    // The composed uniform follows the snap: paint re-splices the
    // node this frame, so its chunk uniform leaves the mid-flight
    // value behind. (1.0 would be css1's target; 0.52 is where
    // the flight was — neither may survive.)
    let uni = pipe.paint_cache().composite_uniform(btn);
    assert!(
        (uni.alpha - 0.6).abs() < 1e-6,
        "uniform snapped to 0.6, got {} (stale {})",
        uni.alpha,
        mid
    );
    // No mid-flight override survives the snap frame either.
    assert!(
        pipe.animated_value(btn, "opacity").is_none(),
        "snap frame leaves no stale override"
    );
    // And it does not resume animating afterwards.
    for _ in 0..10 {
        step(&mut pipe, 16);
    }
    assert_eq!(pipe.live_animations(), 0);
}

/// First style on mount never transitions: with a transition
/// declared, the mount frame lands on the computed value
/// directly and records no live animation.
#[test]
fn mount_does_not_transition() {
    let css = r#"
        .root { display: flex; padding: 10px; width: 300px; }
        .btn { background: #3366ff; padding: 10px; opacity: 0.3;
               transition: opacity 1000ms linear; }
    "#;
    let (mut pipe, _root, btn) = build(css);
    assert_eq!(
        pipe.styles().get(&btn).unwrap().opacity,
        0.3,
        "computed value applied on mount"
    );
    assert_eq!(pipe.live_animations(), 0, "no transition recorded on mount");
    for _ in 0..5 {
        step(&mut pipe, 16);
    }
    assert_eq!(pipe.live_animations(), 0);
}

// ---------------------------------------------------------------- keyframes

/// Infinite alternate pulse: scale 1 → 1.1, 1000 ms, stepped
/// clock reads the ping-pong back and forth.
#[test]
fn keyframes_infinite_alternate_pulse() {
    let css = r#"
        .root { display: flex; padding: 10px; width: 300px; }
        .btn { background: #3366ff; padding: 10px;
               animation: pulse 1000ms linear infinite alternate; }
        @keyframes pulse { from { scale: 1; } to { scale: 1.1; } }
    "#;
    let (mut pipe, _root, btn) = build(css);
    // Mount frame synced the animation; t=0 value is the from-stop.
    let s0 = scale_of(pipe.animated_value(btn, "scale"));
    assert!((s0 - 1.0).abs() < 1e-4, "pulse t=0: {s0}");
    assert_eq!(pipe.live_animations(), 1);

    pipe.set_clock_ms(250);
    pipe.frame(AVAIL);
    let s250 = scale_of(pipe.animated_value(btn, "scale"));
    assert!((s250 - 1.025).abs() < 0.002, "pulse t=250: {s250}");

    pipe.set_clock_ms(1000);
    pipe.frame(AVAIL);
    let s1000 = scale_of(pipe.animated_value(btn, "scale"));
    assert!((s1000 - 1.1).abs() < 0.002, "pulse t=1000 (turn): {s1000}");

    pipe.set_clock_ms(1250);
    pipe.frame(AVAIL);
    let s1250 = scale_of(pipe.animated_value(btn, "scale"));
    assert!(
        (s1250 - 1.075).abs() < 0.002,
        "pulse t=1250 (returning): {s1250}"
    );

    pipe.set_clock_ms(2000);
    pipe.frame(AVAIL);
    let s2000 = scale_of(pipe.animated_value(btn, "scale"));
    assert!(
        (s2000 - 1.0).abs() < 0.002,
        "pulse t=2000 (full cycle): {s2000}"
    );
    assert_eq!(pipe.live_animations(), 1, "infinite animation stays live");
    assert!(pipe.animations_active());
}

/// Finite forwards-fill: after the last iteration the end value
/// holds, the platform idles (`animations_active` false), and
/// further frames are `Clean` (the settled fast path).
#[test]
fn keyframes_forwards_fill_settles_idle() {
    let css = r#"
        .root { display: flex; padding: 10px; width: 300px; }
        .btn { background: #3366ff; padding: 10px;
               animation: grow 500ms linear forwards; }
        @keyframes grow { from { scale: 0.5; } to { scale: 1.5; } }
    "#;
    let (mut pipe, _root, btn) = build(css);
    assert!((scale_of(pipe.animated_value(btn, "scale")) - 0.5).abs() < 1e-4);

    pipe.set_clock_ms(250);
    pipe.frame(AVAIL);
    assert!(
        (scale_of(pipe.animated_value(btn, "scale")) - 1.0).abs() < 0.002,
        "midpoint"
    );

    pipe.set_clock_ms(600);
    pipe.frame(AVAIL);
    assert!(
        (scale_of(pipe.animated_value(btn, "scale")) - 1.5).abs() < 1e-4,
        "end value holds under forwards fill"
    );
    assert!(!pipe.animations_active(), "settled: platform must idle");
    // The entry stays (fill keeps applying) — but frames are Clean.
    assert_eq!(pipe.live_animations(), 1, "fill entry retained");
    let frames0 = pipe.counters.frames_drawn();
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Clean, "settled forwards fill: Clean");
    assert_eq!(pipe.counters.frames_drawn(), frames0);
}

/// Omitted `to` endpoint: synthesized from the computed style.
/// Keyframes declare only `from { opacity: 0 }`; opacity then
/// animates 0 → computed (0.8) over the duration.
#[test]
fn keyframes_missing_endpoint_uses_computed() {
    let css = r#"
        .root { display: flex; padding: 10px; width: 300px; }
        .btn { background: #3366ff; padding: 10px; opacity: 0.8;
               animation: fadein 1000ms linear; }
        @keyframes fadein { from { opacity: 0; } }
    "#;
    let (mut pipe, _root, btn) = build(css);
    assert!((opacity_of(pipe.animated_value(btn, "opacity")) - 0.0).abs() < 1e-4);
    pipe.set_clock_ms(500);
    pipe.frame(AVAIL);
    let mid = opacity_of(pipe.animated_value(btn, "opacity"));
    assert!((mid - 0.4).abs() < 0.01, "halfway to computed 0.8: {mid}");
    // fill none (default): past the end the override drops and
    // the value is the computed 0.8 itself.
    pipe.set_clock_ms(1200);
    pipe.frame(AVAIL);
    assert!(
        pipe.animated_value(btn, "opacity").is_none(),
        "fill:none drops override"
    );
}

// ------------------------------------------------------------ category costs

/// Layout-property animation is legal and expensive — honestly:
/// every flight frame costs one layout pass, and the laid-out
/// rect interpolates.
#[test]
fn layout_property_animation_pays_layout_every_frame() {
    let css = r#"
        .root { display: flex; padding: 10px; width: 400px; }
        .btn { background: #3366ff; padding: 10px; width: 100px;
               transition: width 1000ms linear; }
        .btn.on { width: 200px; }
    "#;
    let (mut pipe, _root, btn) = build(css);
    let sig = class_signal(&pipe, btn);
    assert!((pipe.rect_of(btn).2 - 100.0).abs() < 1.0);
    toggle(&sig, true);
    pipe.frame(AVAIL);
    let layouts0 = pipe.counters.layout_passes();
    for _ in 0..31 {
        step(&mut pipe, 16); // ~500 ms → width ≈ 150
    }
    let w_mid = pipe.rect_of(btn).2;
    assert!(
        (w_mid - 150.0).abs() < 4.0,
        "interpolated rect width: {w_mid}"
    );
    assert!(
        pipe.counters.layout_passes() - layouts0 >= 20,
        "layout passes during width flight: {}",
        pipe.counters.layout_passes() - layouts0
    );
    for _ in 0..40 {
        step(&mut pipe, 16);
    }
    assert!((pipe.rect_of(btn).2 - 200.0).abs() < 1.0, "lands on 200");
    assert_eq!(pipe.live_animations(), 0);
}

/// Paint-property animation: background interpolates through
/// chunk rebuilds with zero layout passes.
#[test]
fn paint_property_animation_rebuilds_without_layout() {
    let css = r#"
        .root { display: flex; padding: 10px; width: 300px; }
        .btn { background: #000000; padding: 10px;
               transition: background-color 1000ms linear; }
        .btn.on { background: #ffffff; }
    "#;
    let (mut pipe, _root, btn) = build(css);
    let sig = class_signal(&pipe, btn);
    toggle(&sig, true);
    pipe.frame(AVAIL);
    let layouts0 = pipe.counters.layout_passes();
    let frags0 = pipe.paint_cache().fragments_rebuilt();
    for _ in 0..31 {
        step(&mut pipe, 16); // mid-flight
    }
    assert_eq!(
        pipe.counters.layout_passes() - layouts0,
        0,
        "paint-only flight costs zero layout"
    );
    assert!(
        pipe.paint_cache().fragments_rebuilt() - frags0 > 10,
        "chunks rebuild per paint frame"
    );
    // Interpolated fill is a mid-grey (premultiplied-linear lerp
    // of black→white at t≈0.5 is 0.5 linear per channel).
    let mid = match pipe.animated_value(btn, "background-color") {
        Some(AnimValue::Color(c)) => c,
        other => panic!("expected Color override, got {other:?}"),
    };
    assert!((mid[0] - 0.5).abs() < 0.08, "mid grey: {:?}", mid[0]);
    for _ in 0..40 {
        step(&mut pipe, 16);
    }
    assert_eq!(pipe.live_animations(), 0);
}

// ---------------------------------------------------------------- lifecycle

/// Removing an animating node cancels its animations — the live
/// count drops to zero after the structural frame (no leak, same
/// contract as reactive scopes).
#[test]
fn node_removal_cancels_animations() {
    let css = r#"
        .root { display: flex; padding: 10px; width: 300px; }
        .btn { background: #3366ff; padding: 10px;
               animation: pulse 1000ms linear infinite; }
        @keyframes pulse { from { scale: 1; } to { scale: 1.2; } }
    "#;
    let (mut pipe, root, btn) = build(css);
    assert_eq!(pipe.live_animations(), 1);
    {
        let cell = pipe.arena();
        let mut a = cell.borrow_mut();
        a.remove(btn);
    }
    pipe.mark_structural();
    let _ = root;
    pipe.frame(AVAIL);
    assert_eq!(pipe.live_animations(), 0, "removal cancels, nothing leaks");
    assert!(pipe.animated_value(btn, "scale").is_none());
    assert!(!pipe.animations_active());
}

/// Reduced motion: transitions jump to their end state on the
/// first frame and keyframes apply their end state without
/// running — then everything idles.
#[test]
fn reduced_motion_jumps_to_end() {
    let css = r#"
        .root { display: flex; padding: 10px; width: 300px; }
        .btn { background: #3366ff; padding: 10px; opacity: 0.2;
               transition: opacity 1000ms linear;
               animation: fade 1000ms linear; }
        .btn.on { opacity: 0.9; }
        @keyframes fade { from { scale: 0.5; } to { scale: 1.5; } }
    "#;
    let (mut pipe, _root, btn) = build(css);
    let sig = class_signal(&pipe, btn);
    pipe.set_reduced_motion(true);
    toggle(&sig, true);
    pipe.frame(AVAIL);
    // Transition jumped: no live transition, computed value on screen.
    let eff = pipe.styles().get(&btn).unwrap().opacity;
    assert!((eff - 0.9).abs() < 1e-6, "opacity snapped to end: {eff}");
    // Keyframe end state (scale 1.5) applied via the zero-duration
    // recording; second frame settles Clean and idles.
    pipe.frame(AVAIL);
    let s = scale_of(pipe.animated_value(btn, "scale"));
    assert!((s - 1.5).abs() < 1e-4, "reduced keyframe end state: {s}");
    assert!(!pipe.animations_active(), "reduced motion idles");
    assert_eq!(step(&mut pipe, 16), FrameOutcome::Clean);
}

// ------------------------------------------------------------- hit testing

/// Inverse-transform hit testing: a statically scaled (0.96)
/// button is hittable only inside its SCALED visual box. Points
/// inside the layout rect but outside the scaled box miss; the
/// center still hits. (World matrices are published by compose;
/// one frame before probing.)
#[test]
fn hit_test_uses_inverse_transform() {
    let css = r#"
        .root { display: block; width: 400px; height: 300px; }
        .btn { width: 100px; height: 40px; background: #3366ff; scale: 0.96; }
    "#;
    let (mut pipe, _root, btn) = build(css);
    let (bx, by, bw, bh) = pipe.rect_of(btn);
    assert!(
        (bw - 100.0).abs() < 0.5 && (bh - 40.0).abs() < 0.5,
        "layout rect stays 100x40"
    );
    let (cx, cy) = (bx + bw / 2.0, by + bh / 2.0);
    // Scaled visual: 96x38.4 about center → inset 2.0 x, 0.8 y.
    // Point 0.5px inside the layout corner is OUTSIDE the visual.
    let miss = pipe.hit_at(bx + 0.5, cy);
    assert_ne!(miss, Some(btn), "corner sliver is outside the scaled box");
    // Center hits the button.
    assert_eq!(pipe.hit_at(cx, cy), Some(btn), "center hits");
    // Just inside the scaled edge (cx ± 47) hits.
    assert_eq!(
        pipe.hit_at(cx - 47.0, cy),
        Some(btn),
        "inside scaled box hits"
    );
    // And hover agrees (same code path via frame step 0).
    pipe.dispatch(InputEvent::PointerMove { x: bx + 0.5, y: cy });
    pipe.frame(AVAIL);
    assert_ne!(
        pipe.input.borrow().hover_target(),
        Some(btn),
        "hover also misses the unscaled corner"
    );
}

// ------------------------------------------------------------- 1000-node bench

/// M7 first-task measurement (the reviewer's headline number):
/// 1,000 nodes animating `scale` simultaneously, stepped at 60
/// frames. The persistent-buffer contract is asserted exactly:
/// after the first frame's growth, ZERO vertex/instance buffer
/// rebuilds; per frame exactly ONE span upload (changed rows
/// only) — no full re-upload while the values move; and the
/// pipeline side stays on the composite fast path — zero layout
/// passes, zero fragment rebuilds, zero text reshapes across
/// every flight frame after the toggle frame. Text runs are
/// deliberately absent (nodes are bare rects): the windowed text
/// pipeline still recompiles on scene change (documented
/// residual in decisions.md), so this measures the rect path the
/// first task targeted. `#[ignore]`d like the M6.1 wallclock
/// scaling test — run in release in CI:
///   cargo test --release -p rs-layout --test animation \
///       bench_1000 -- --ignored --nocapture
#[test]
#[ignore]
fn bench_1000_animated_nodes_persistent_buffers() {
    use std::time::Instant;

    let _guard = rs_reactive::install_runtime();
    let css = r#"
        .root { display: flex; flex-wrap: wrap; padding: 0px; width: 800px; }
        .cell { width: 20px; height: 20px; background: #3366ff;
                transition: scale 1000ms linear; }
        .cell.on { scale: 1.5; }
    "#;
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
    let mut cells = Vec::new();
    for _ in 0..1000 {
        cells.push(a.create(NodeKind::element("div").with_classes(&["cell"]), Some(root)));
    }
    let (rules, warnings, kf) = parse_stylesheet(css, "bench.css");
    assert!(warnings.is_empty(), "bench CSS clean: {warnings:?}");
    let mut pipe = Pipeline::new(a, rules);
    pipe.set_keyframes(kf);
    // One class hole per cell (the `.cell.on` selector needs the
    // class on the node itself). Toggling all 1,000 signals sets
    // `restyle_needed` once (shared flag); the frame's class-hole
    // block then recomputes styles tree-wide ONCE and starts a
    // transition per changed node — the macro path at scale.
    let mut holes = Vec::new();
    let mut sigs = Vec::new();
    for &c in &cells {
        let s = rs_reactive::Signal::new(vec!["cell".to_string()]);
        holes.push(pipe.bind_classes(c, s.clone()));
        sigs.push(s);
    }
    // Effect handles are Copy arena ids: dropping them does not
    // dispose their subscriptions, so the vector can just drop.
    let _ = holes;

    // Mount frame (no animations yet).
    let (outcome, _scene) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);

    // Toggle all 1,000 cells: 1,000 transitions start.
    for s in &sigs {
        s.set(vec!["cell".to_string(), "on".to_string()]);
    }
    let (outcome, scene0) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    assert!(
        pipe.live_animations() >= 1000,
        "transitions live: {}",
        pipe.live_animations()
    );

    // First GPU frame: instance capacity grows to fit 1,000 rows
    // (1000 * 112 B > the 64 KiB seed buffer) — exactly one
    // growth allowed, then never again.
    let Some(mut gpu) = rs_render::headless::HeadlessRenderer::new(
        rs_render::headless::AdapterPreference::Software,
    ) else {
        eprintln!("bench: no headless adapter — skipping GPU half");
        return;
    };
    let img = gpu.render(&scene0, 800, 600, 1.0, wgpu::Color::TRANSPARENT);
    assert!(img.is_some(), "headless render produced a frame");
    let rebuilds0 = gpu.counters().vertex_buffer_rebuilds();
    assert!(rebuilds0 >= 1, "first frame grew the instance buffer");

    let layouts0 = pipe.counters.layout_passes();
    let frags0 = pipe.paint_cache().fragments_rebuilt();
    let reshapes0 = pipe.engine().shaping_runs();
    let uploads0 = gpu.counters().buffer_uploads();
    let bytes0 = gpu.counters().bytes_uploaded();

    // 60 stepped flight frames at 16 ms (~960 ms of the 1000 ms
    // flight): every frame draws, costs zero pipeline layout /
    // fragment rebuilds / reshapes, uploads exactly one span,
    // and rebuilds NO buffers. CPU is split: pipeline (frame
    // compose) vs GPU headless render (upload + software draw +
    // readback map) — the readback is test-harness cost the
    // windowed path never pays.
    let mut worst_cpu = std::time::Duration::ZERO;
    let mut total_cpu = std::time::Duration::ZERO;
    let mut total_pipe = std::time::Duration::ZERO;
    let mut t_adv = std::time::Duration::ZERO;
    for i in 0..60 {
        let t0 = Instant::now();
        pipe.advance_time(16);
        let ta = Instant::now();
        t_adv += ta - t0;
        let (outcome, scene) = pipe.frame(AVAIL);
        assert_eq!(outcome, FrameOutcome::Drew, "flight frame {i} draws");
        let pipe_t = t0.elapsed();
        total_pipe += pipe_t;
        let img = gpu.render(&scene, 800, 600, 1.0, wgpu::Color::TRANSPARENT);
        assert!(img.is_some(), "flight frame {i} rendered");
        total_cpu += t0.elapsed();
        worst_cpu = worst_cpu.max(t0.elapsed());

        assert_eq!(
            gpu.counters().vertex_buffer_rebuilds(),
            rebuilds0,
            "frame {i}: zero buffer rebuilds during flight"
        );
        assert_eq!(
            gpu.counters().buffer_uploads() - uploads0,
            (i + 1) as u64,
            "frame {i}: exactly one span upload per frame"
        );
    }
    assert_eq!(
        pipe.counters.layout_passes() - layouts0,
        0,
        "zero layout passes in flight"
    );
    assert_eq!(
        pipe.paint_cache().fragments_rebuilt() - frags0,
        0,
        "zero fragment rebuilds in flight"
    );
    assert_eq!(
        pipe.engine().shaping_runs() - reshapes0,
        0,
        "zero text reshapes in flight"
    );
    let bytes_per_frame = (gpu.counters().bytes_uploaded() - bytes0) / 60;
    eprintln!(
        "bench 1000 animated nodes: advance_time avg {:.3} ms; \
         pipeline cpu/frame avg {:.3} ms; \
         pipeline+gpu(readback) avg {:.3} ms worst {:.3} ms, \
         bytes uploaded/frame {bytes_per_frame} ({} rows x 112 B), \
         uploads/frame 1, buffer rebuilds after frame 1: 0",
        t_adv.as_secs_f64() * 1000.0 / 60.0,
        total_pipe.as_secs_f64() * 1000.0 / 60.0,
        total_cpu.as_secs_f64() * 1000.0 / 60.0,
        worst_cpu.as_secs_f64() * 1000.0,
        bytes_per_frame / 112,
    );
    // Generous ceiling: the measurement is informational, the
    // structural counters above are the contract. 16 ms is the
    // vsync budget; headless software rendering readback is
    // excluded-insurance only — pipeline+upload must fit well
    // under it even in debug-ish release runs.
    assert!(
        worst_cpu.as_secs_f64() * 1000.0 < 16.0,
        "worst frame cpu {:.3} ms exceeds the 16 ms vsync budget",
        worst_cpu.as_secs_f64() * 1000.0
    );
}
