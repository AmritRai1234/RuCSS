//! M6 input acceptance: synthetic injection through the same
//! dispatch as winit, with exact per-instance counters.
//!
//! The acceptance numbers (spec §13 style, M5 form): hovering a
//! button restyles exactly 1 node and costs 0 layout passes
//! (color-only rule); pressing it restyles exactly 1 node
//! (`:active` background); releasing restyles exactly 1 node
//! (active clears, click fires inside one batch). A text-field
//! edit reshapes only its own node. A static-area move costs
//! zero frames and zero restyles.

use std::cell::RefCell;
use std::rc::Rc;

use rs_layout::input::{InputEvent, Key, MouseButton, physical_to_logical};
use rs_layout::node::{NodeArena, NodeKind};
use rs_layout::{FrameOutcome, Pipeline};
use rs_reactive::Signal;
use rs_style::parse::parse_stylesheet;

/// (fixture, field signal, click log, counter cell)
type Built = (
    Fixture,
    Signal<String>,
    Rc<RefCell<Vec<String>>>,
    Rc<RefCell<i32>>,
);

const CSS: &str = r#"
.root { display: flex; flex-direction: column; gap: 12px; padding: 16px; width: 400px; }
.btn { background: #4f46e5; color: #ffffff; padding: 10px; cursor: pointer; }
.btn:hover { background: #6366f1; }
.btn:disabled { background: #3f3f46; color: #71717a; cursor: not-allowed; }
.btn:focus-visible { border-color: #f59e0b; border-width: 2px; }
.btn:focus { background: #4338ca; }
.btn:active { background: #3730a3; }
.card { padding: 8px; }
.card:hover .title { color: #f87171; }
.title { color: #e5e7eb; }
input.field { background: #1e1f2e; color: #ffffff; padding: 8px; width: 240px; cursor: text; }
input.field:focus { border-color: #f59e0b; border-width: 2px; }
.hidden { display: none; }
.clip { overflow: hidden; width: 100px; height: 60px; background: #26273a; }
.inner { width: 200px; height: 200px; background: #334155; }
.nope { pointer-events: none; background: #ef4444; }
"#;

struct Fixture {
    pipe: Pipeline,
    btn: rs_layout::node::NodeId,
    btn2: rs_layout::node::NodeId,
    field: rs_layout::node::NodeId,
    title: rs_layout::node::NodeId,
    card: rs_layout::node::NodeId,
}

fn build() -> Built {
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
    let card = a.create(NodeKind::element("div").with_classes(&["card"]), Some(root));
    let title = a.create(
        NodeKind::element("span").with_classes(&["title"]),
        Some(card),
    );
    a.create(NodeKind::Text("Hello".into()), Some(title));
    let btn = a.create(
        NodeKind::element("button").with_classes(&["btn"]),
        Some(root),
    );
    a.create(NodeKind::Text("Add".into()), Some(btn));
    let btn2 = a.create(
        NodeKind::element("button").with_classes(&["btn"]),
        Some(root),
    );
    a.create(NodeKind::Text("Nope".into()), Some(btn2));
    // disabled sibling (interaction.disabled is the :disabled source)
    if let Some(n) = a.get_mut(btn2) {
        n.interaction.disabled = true;
    }
    let field = a.create(
        NodeKind::element("input").with_classes(&["field"]),
        Some(root),
    );
    a.create(NodeKind::Text("hi".into()), Some(field));
    let (rules, _w, _kf) = parse_stylesheet(CSS, "test.css");
    let mut pipe = Pipeline::new(a, rules);
    let (outcome, _) = pipe.frame((800.0, 600.0));
    assert_eq!(outcome, FrameOutcome::Drew);

    let clicks = Rc::new(RefCell::new(Vec::<String>::new()));
    let count = Rc::new(RefCell::new(0i32));
    let sig: Signal<String> = Signal::new("hi".to_string());
    pipe.bind_field(field, sig.clone());

    let c1 = clicks.clone();
    pipe.input.borrow_mut().on_click(btn, move |_ev| {
        c1.borrow_mut().push(format!("click:{}", btn.index));
    });

    let fx = Fixture {
        pipe,
        btn,
        btn2,
        field,
        title,
        card,
    };
    (fx, sig, clicks, count)
}

#[test]
fn physical_to_logical_2x() {
    assert!((physical_to_logical(200.0, 2.0) - 100.0).abs() < 0.001);
    assert!((physical_to_logical(200.0, 1.0) - 200.0).abs() < 0.001);
    assert!((physical_to_logical(201.0, 2.0) - 100.5).abs() < 0.001);
    // Degenerate scale factors never produce NaN/inf.
    assert!(physical_to_logical(100.0, 0.0).is_finite());
}

#[test]
fn hover_button_exact_counters() {
    let (mut fx, _sig, _clicks, _count) = build();
    let (bx, by, bw, bh) = fx.pipe.rect_of(fx.btn);
    assert!(bw > 0.0 && bh > 0.0, "button laid out: {bw}x{bh}");
    let (x, y) = (bx + bw / 2.0, by + bh / 2.0);

    let base_changed = fx.pipe.interaction_changed;
    let base_layout = fx.pipe.counters.layout_passes();
    let base_frames = fx.pipe.counters.frames_drawn();

    // Move over the button (coalesced), then frame: exactly one
    // node restyled (:hover background), zero layout passes.
    fx.pipe.dispatch(InputEvent::PointerMove { x, y });
    let (outcome, _) = fx.pipe.frame((800.0, 600.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(
        fx.pipe.interaction_changed - base_changed,
        1,
        "hover restyles exactly one node (.btn:hover)"
    );
    assert_eq!(
        fx.pipe.counters.layout_passes() - base_layout,
        0,
        "color-only hover costs zero layout passes"
    );
    assert_eq!(fx.pipe.counters.frames_drawn() - base_frames, 1);
    assert_eq!(fx.pipe.input.borrow().hover_target(), Some(fx.btn));

    // Move WITHIN the same button: zero frames, zero restyles.
    let c1 = fx.pipe.interaction_changed;
    let f1 = fx.pipe.counters.frames_drawn();
    fx.pipe.dispatch(InputEvent::PointerMove { x: x + 3.0, y });
    let (outcome, _) = fx.pipe.frame((800.0, 600.0));
    assert_eq!(
        outcome,
        FrameOutcome::Clean,
        "static-area move draws nothing"
    );
    assert_eq!(fx.pipe.interaction_changed - c1, 0);
    assert_eq!(fx.pipe.counters.frames_drawn() - f1, 0);

    // Leave the window: hover clears, exactly one restyle.
    fx.pipe.dispatch(InputEvent::PointerLeave);
    let c2 = fx.pipe.interaction_changed;
    let (outcome, _) = fx.pipe.frame((800.0, 600.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(fx.pipe.interaction_changed - c2, 1);
    assert_eq!(fx.pipe.input.borrow().hover_target(), None);
}

#[test]
fn press_release_click_exact_and_capture() {
    let (mut fx, _sig, clicks, _count) = build();
    let (bx, by, bw, bh) = fx.pipe.rect_of(fx.btn);
    let (x, y) = (bx + bw / 2.0, by + bh / 2.0);

    // Press: :active restyles exactly one node.
    let base = fx.pipe.interaction_changed;
    fx.pipe.dispatch(InputEvent::PointerPress {
        x,
        y,
        button: MouseButton::Left,
    });
    let (outcome, _) = fx.pipe.frame((800.0, 600.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(fx.pipe.interaction_changed - base, 1, ":active on one node");
    {
        let a = fx.pipe.arena_ref();
        assert!(a.get(fx.btn).unwrap().interaction.active);
    }

    // Release on the same target: click fires, exactly one restyle
    // back (:active clears; hover was already on).
    let base2 = fx.pipe.interaction_changed;
    fx.pipe.dispatch(InputEvent::PointerRelease {
        x,
        y,
        button: MouseButton::Left,
    });
    let (outcome, _) = fx.pipe.frame((800.0, 600.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(fx.pipe.interaction_changed - base2, 1);
    assert_eq!(clicks.borrow().len(), 1, "one click recorded");
    {
        let a = fx.pipe.arena_ref();
        assert!(!a.get(fx.btn).unwrap().interaction.active);
    }

    // Press, drag OUT, release outside: NO click (capture).
    fx.pipe.dispatch(InputEvent::PointerPress {
        x,
        y,
        button: MouseButton::Left,
    });
    fx.pipe.frame((800.0, 600.0));
    fx.pipe.dispatch(InputEvent::PointerRelease {
        x: 790.0,
        y: 590.0,
        button: MouseButton::Left,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(clicks.borrow().len(), 1, "release outside must not click");
}

#[test]
fn descendant_hover_bounded() {
    let (mut fx, _sig, _clicks, _count) = build();
    // Hover the card (not the button): .card:hover .title must
    // restyle the title descendant — bounded to card + descendants,
    // NOT the button/field in the root.
    let (cx, cy, _cw, _ch) = fx.pipe.rect_of(fx.card);
    let (x, y) = (cx + 4.0, cy + 4.0);
    let base = fx.pipe.interaction_changed;
    fx.pipe.dispatch(InputEvent::PointerMove { x, y });
    let (outcome, _) = fx.pipe.frame((800.0, 600.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    let changed = fx.pipe.interaction_changed - base;
    assert!(
        (1..=2).contains(&changed),
        ".card:hover .title restyles only card/title, got {changed}"
    );
    assert_eq!(fx.pipe.input.borrow().hover_target(), Some(fx.card));
    let a = fx.pipe.arena_ref();
    assert!(a.get(fx.card).unwrap().interaction.hovered);
    assert!(!a.get(fx.title).unwrap().interaction.hovered);
}

#[test]
fn disabled_button_receives_nothing() {
    let (mut fx, _sig, clicks, _count) = build();
    let got = Rc::new(RefCell::new(0));
    let g = got.clone();
    fx.pipe.input.borrow_mut().on_click(fx.btn2, move |_ev| {
        *g.borrow_mut() += 1;
    });
    let (bx, by, bw, bh) = fx.pipe.rect_of(fx.btn2);
    let (x, y) = (bx + bw / 2.0, by + bh / 2.0);
    fx.pipe.dispatch(InputEvent::PointerPress {
        x,
        y,
        button: MouseButton::Left,
    });
    fx.pipe.dispatch(InputEvent::PointerRelease {
        x,
        y,
        button: MouseButton::Left,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(*got.borrow(), 0, "disabled button: no click handler");
    assert_eq!(clicks.borrow().len(), 0);
    assert_ne!(
        fx.pipe.input.borrow().hover_target(),
        Some(fx.btn2),
        "disabled subtree is not a hover target"
    );
}

#[test]
fn focus_tab_order_and_focus_visible() {
    let (mut fx, _sig, _clicks, _count) = build();
    // DOM order focusables: btn, (btn2 disabled skipped), field.
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Tab,
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(fx.pipe.input.borrow().focused(), Some(fx.btn));
    {
        let a = fx.pipe.arena_ref();
        let n = a.get(fx.btn).unwrap();
        assert!(
            n.interaction.focused && n.interaction.focus_visible,
            "keyboard focus sets :focus-visible"
        );
    }
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Tab,
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(
        fx.pipe.input.borrow().focused(),
        Some(fx.field),
        "disabled btn2 skipped"
    );
    // Shift-Tab back.
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Tab,
        shift: true,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(fx.pipe.input.borrow().focused(), Some(fx.btn));

    // Mouse click focuses WITHOUT :focus-visible.
    let (bx, by, bw, bh) = fx.pipe.rect_of(fx.btn);
    fx.pipe.dispatch(InputEvent::PointerPress {
        x: bx + bw / 2.0,
        y: by + bh / 2.0,
        button: MouseButton::Left,
    });
    fx.pipe.frame((800.0, 600.0));
    {
        let a = fx.pipe.arena_ref();
        let n = a.get(fx.btn).unwrap();
        assert!(n.interaction.focused, "mouse click focuses");
        assert!(
            !n.interaction.focus_visible,
            "mouse focus: no :focus-visible"
        );
    }
    // Click empty space blurs.
    fx.pipe.dispatch(InputEvent::PointerPress {
        x: 790.0,
        y: 590.0,
        button: MouseButton::Left,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(
        fx.pipe.input.borrow().focused(),
        None,
        "clicking empty space blurs"
    );
}

#[test]
fn keyboard_button_activation() {
    let (mut fx, _sig, clicks, _count) = build();
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Tab,
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(fx.pipe.input.borrow().focused(), Some(fx.btn));
    for k in [Key::Enter, Key::Space] {
        fx.pipe.dispatch(InputEvent::KeyDown {
            key: k,
            shift: false,
        });
        fx.pipe.frame((800.0, 600.0));
    }
    assert_eq!(clicks.borrow().len(), 2, "Enter and Space activate");
}

#[test]
fn bubbling_and_stop_propagation() {
    let (mut fx, _sig, _clicks, _count) = build();
    let order = Rc::new(RefCell::new(Vec::<String>::new()));
    let root = fx.pipe.arena_ref().root().unwrap();
    let o1 = order.clone();
    fx.pipe
        .input
        .borrow_mut()
        .on_click(fx.btn, move |_ev| o1.borrow_mut().push("btn".into()));
    let o2 = order.clone();
    fx.pipe
        .input
        .borrow_mut()
        .on_click(root, move |_ev| o2.borrow_mut().push("root".into()));
    let (bx, by, bw, bh) = fx.pipe.rect_of(fx.btn);
    let (x, y) = (bx + bw / 2.0, by + bh / 2.0);
    fx.pipe.dispatch(InputEvent::PointerPress {
        x,
        y,
        button: MouseButton::Left,
    });
    fx.pipe.dispatch(InputEvent::PointerRelease {
        x,
        y,
        button: MouseButton::Left,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(
        *order.borrow(),
        vec!["btn".to_string(), "root".to_string()],
        "target→root bubbling"
    );

    // stop_propagation keeps ancestors from running.
    let (mut fx2, _s2, _c2, _n2) = build();
    let root2 = fx2.pipe.arena_ref().root().unwrap();
    let ran = Rc::new(RefCell::new(Vec::<String>::new()));
    let r1 = ran.clone();
    fx2.pipe.input.borrow_mut().on_click(fx2.btn, move |ev| {
        ev.stop_propagation();
        r1.borrow_mut().push("btn-stop".into());
    });
    let r2 = ran.clone();
    fx2.pipe
        .input
        .borrow_mut()
        .on_click(root2, move |_ev| r2.borrow_mut().push("root".into()));
    fx2.pipe.dispatch(InputEvent::PointerPress {
        x,
        y,
        button: MouseButton::Left,
    });
    fx2.pipe.dispatch(InputEvent::PointerRelease {
        x,
        y,
        button: MouseButton::Left,
    });
    fx2.pipe.frame((800.0, 600.0));
    assert_eq!(*ran.borrow(), vec!["btn-stop".to_string()]);
}

#[test]
fn text_field_editing_graphemes() {
    let (mut fx, sig, _clicks, _count) = build();
    // Focus the field by click.
    let (fx0, fy0, fw, fh) = fx.pipe.rect_of(fx.field);
    fx.pipe.dispatch(InputEvent::PointerPress {
        x: fx0 + fw / 2.0,
        y: fy0 + fh / 2.0,
        button: MouseButton::Left,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(fx.pipe.input.borrow().focused(), Some(fx.field));

    let on_input = Rc::new(RefCell::new(0));
    let oi = on_input.clone();
    fx.pipe
        .input
        .borrow_mut()
        .on_input(fx.field, move |_ev| *oi.borrow_mut() += 1);

    // Type "!" → "hi!", signal follows, on_input fires.
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Character("!".into()),
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(sig.peek(), "hi!");
    assert_eq!(*on_input.borrow(), 1);

    // Backspace removes it.
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Backspace,
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(sig.peek(), "hi");

    // Emoji grapheme deletes whole (family emoji is ONE cluster
    // via ZWJ joining in unicode-segmentation).
    fx.pipe.dispatch(InputEvent::TextInput("👨‍👩‍👧".into()));
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(sig.peek(), "hi👨‍👩‍👧");
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Backspace,
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(sig.peek(), "hi", "emoji cluster deleted whole");

    // Accented combining sequence deletes whole too.
    fx.pipe.dispatch(InputEvent::TextInput("e\u{301}".into()));
    fx.pipe.frame((800.0, 600.0));
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Backspace,
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(sig.peek(), "hi");

    // Home, then Delete removes 'h'. End, ArrowLeft, insert X.
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Home,
        shift: false,
    });
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Delete,
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(sig.peek(), "i");
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::End,
        shift: false,
    });
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::ArrowLeft,
        shift: false,
    });
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Character("X".into()),
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(sig.peek(), "Xi");

    // Shift-selection: caret is at 1 ("Xi"); Shift-End selects
    // [1,2) = "i" only — Backspace deletes exactly the selection.
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::End,
        shift: true,
    });
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Backspace,
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(sig.peek(), "X", "shift-selection deleted, anchor side kept");
    // And Shift-Home from the end selects everything.
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Home,
        shift: true,
    });
    fx.pipe.dispatch(InputEvent::KeyDown {
        key: Key::Backspace,
        shift: false,
    });
    fx.pipe.frame((800.0, 600.0));
    assert_eq!(sig.peek(), "", "selection replaced by delete");
}

#[test]
fn caret_blink_at_most_2fps_and_stops_blurred() {
    let (mut fx, _sig, _clicks, _count) = build();
    let (fx0, fy0, fw, fh) = fx.pipe.rect_of(fx.field);
    fx.pipe.dispatch(InputEvent::PointerPress {
        x: fx0 + fw / 2.0,
        y: fy0 + fh / 2.0,
        button: MouseButton::Left,
    });
    fx.pipe.frame((800.0, 600.0));
    assert!(fx.pipe.input.borrow().blink_active());

    // 10 seconds of blink ticks at 500ms: 20 toggles max, each may
    // draw a frame — that's the "~2fps at most" budget. Nothing
    // else runs (no layout: blink is overlay paint only).
    let base_frames = fx.pipe.counters.frames_drawn();
    let base_layout = fx.pipe.counters.layout_passes();
    let mut flips = 0;
    for _ in 0..20 {
        if fx.pipe.advance_clock(500) {
            flips += 1;
            let (outcome, _) = fx.pipe.frame((800.0, 600.0));
            assert_eq!(outcome, FrameOutcome::Drew);
        }
    }
    assert_eq!(flips, 20, "one toggle per 500ms tick while focused");
    assert_eq!(
        fx.pipe.counters.frames_drawn() - base_frames,
        20,
        "exactly the blink frames: 2/s, nothing continuous"
    );
    assert_eq!(
        fx.pipe.counters.layout_passes() - base_layout,
        0,
        "blink never layouts"
    );

    // Blur: blink stops; advance_clock reports no flips (the field
    // is no longer focused — platform stops waking entirely).
    fx.pipe.dispatch(InputEvent::PointerPress {
        x: 790.0,
        y: 590.0,
        button: MouseButton::Left,
    });
    fx.pipe.frame((800.0, 600.0));
    assert!(!fx.pipe.input.borrow().blink_active());
    let f2 = fx.pipe.counters.frames_drawn();
    assert!(!fx.pipe.advance_clock(500));
    let (outcome, _) = fx.pipe.frame((800.0, 600.0));
    assert_eq!(outcome, FrameOutcome::Clean);
    assert_eq!(fx.pipe.counters.frames_drawn() - f2, 0);
}

#[test]
fn hit_testing_clip_pointer_events_and_display_none() {
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
    let clip = a.create(NodeKind::element("div").with_classes(&["clip"]), Some(root));
    let inner = a.create(
        NodeKind::element("div").with_classes(&["inner"]),
        Some(clip),
    );
    let nope = a.create(NodeKind::element("div").with_classes(&["nope"]), Some(root));
    let hidden = a.create(
        NodeKind::element("div").with_classes(&["hidden"]),
        Some(root),
    );
    let under = a.create(
        NodeKind::element("div").with_classes(&["inner"]),
        Some(root),
    );
    // .nope/.hidden sized via classes in CSS? They get default
    // sizes; give explicit ones through more specific CSS below.
    let css = r#"
.root { width: 400px; height: 400px; }
.clip { overflow: hidden; width: 100px; height: 60px; background: #111111; }
.inner { width: 200px; height: 200px; background: #222222; }
.nope { pointer-events: none; width: 50px; height: 50px; background: #ef4444; }
.hidden { display: none; width: 80px; height: 80px; }
"#;
    let (rules, _w, _kf) = parse_stylesheet(css, "hit.css");
    let mut pipe = Pipeline::new(a, rules);
    pipe.frame((800.0, 600.0));

    // Point inside clip but outside inner's start? inner is a
    // 200px box inside a 100x60 clip: point (150, 30) is inside
    // inner's rect but clipped away → hit is root (or nothing at
    // that x past root height? root is 400 tall, so root).
    let hit = pipe.hit_at(150.0, 30.0);
    assert_ne!(hit, Some(inner), "overflow:hidden clips the inner box");
    // Point inside both clip and inner → inner.
    assert_eq!(pipe.hit_at(50.0, 30.0), Some(inner));
    // .nope covers (10,10) region? (nope is after clip in flow;
    // its y is below clip) — pointer-events none: hit passes to
    // whatever is under (root).
    let (nx, ny, nw, nh) = pipe.rect_of(nope);
    if nw > 0.0 {
        let h = pipe.hit_at(nx + nw / 2.0, ny + nh / 2.0);
        assert_ne!(h, Some(nope), "pointer-events:none is never a target");
    }
    // display:none node has no rect → never hit.
    assert_ne!(pipe.hit_at(10.0, 10.0), Some(hidden));
    let _ = under;
}

#[test]
fn hover_survives_reload_styles() {
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
    let btn = a.create(
        NodeKind::element("button").with_classes(&["btn"]),
        Some(root),
    );
    let css1 =
        ".root{width:300px} .btn{background:#111111;padding:10px} .btn:hover{background:#222222}";
    let css2 =
        ".root{width:300px} .btn{background:#333333;padding:10px} .btn:hover{background:#444444}";
    let (r1, _, _kf) = parse_stylesheet(css1, "a.css");
    let mut pipe = Pipeline::new(a, r1);
    pipe.frame((800.0, 600.0));
    let (bx, by, bw, bh) = pipe.rect_of(btn);
    pipe.dispatch(InputEvent::PointerMove {
        x: bx + bw / 2.0,
        y: by + bh / 2.0,
    });
    pipe.frame((800.0, 600.0));
    {
        let ar = pipe.arena_ref();
        assert!(ar.get(btn).unwrap().interaction.hovered);
    }
    let (r2, _, _kf) = parse_stylesheet(css2, "b.css");
    pipe.reload_styles(r2);
    pipe.frame((800.0, 600.0));
    let ar = pipe.arena_ref();
    assert!(
        ar.get(btn).unwrap().interaction.hovered,
        "hover survives reload"
    );
    drop(ar);
    // Focus survives too.
    pipe.dispatch(InputEvent::KeyDown {
        key: Key::Tab,
        shift: false,
    });
    pipe.frame((800.0, 600.0));
    assert_eq!(pipe.input.borrow().focused(), Some(btn));
    let (r3, _, _kf) = parse_stylesheet(css1, "a.css");
    pipe.reload_styles(r3);
    pipe.frame((800.0, 600.0));
    assert_eq!(
        pipe.input.borrow().focused(),
        Some(btn),
        "focus survives reload"
    );
}

/// M6.1 smaller item 1 (lock-in): a `pointer-events: none` or
/// `disabled` ancestor makes its WHOLE subtree unhittable today
/// — CSS would let a child opt back in with
/// `pointer-events: auto`, but the current simplification
/// (`hit_node` early-returns before recursing) is locked in here
/// so changing it later is a deliberate, reviewed decision.
#[test]
fn pointer_events_and_disabled_skip_whole_subtrees() {
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
    // pointer-events:none subtree (child re-enables in CSS).
    let nope = a.create(NodeKind::element("div").with_classes(&["nope"]), Some(root));
    let nope_child = a.create(
        NodeKind::element("button").with_classes(&["auto"]),
        Some(nope),
    );
    // disabled subtree (child is itself enabled).
    let dis = a.create(
        NodeKind::element("div").with_classes(&["disbox"]),
        Some(root),
    );
    let dis_child = a.create(
        NodeKind::element("button").with_classes(&["auto"]),
        Some(dis),
    );
    if let Some(n) = a.get_mut(dis) {
        n.interaction.disabled = true;
    }
    let css = r#"
.root { width: 400px; height: 400px; }
.nope { pointer-events: none; width: 120px; height: 80px; background: #ef4444; }
.auto { pointer-events: auto; width: 80px; height: 40px; background: #22aa66; }
.disbox { width: 120px; height: 80px; background: #333333; }
"#;
    let (rules, w, _kf) = parse_stylesheet(css, "subtree.css");
    assert!(w.is_empty(), "{w:?}");
    let mut pipe = Pipeline::new(a, rules);
    pipe.frame((800.0, 600.0));

    // Child opted back in with pointer-events:auto, but the
    // parent's `none` still wins: the whole subtree is inert.
    let (x, y, w2, h2) = pipe.rect_of(nope_child);
    assert!(w2 > 0.0 && h2 > 0.0, "child has a box");
    let hit = pipe.hit_at(x + w2 / 2.0, y + h2 / 2.0);
    assert_ne!(
        hit,
        Some(nope_child),
        "pointer-events:none parent skips subtree (CSS opt-in deferred)"
    );

    // Same for a disabled container over an enabled child.
    let (x, y, w2, h2) = pipe.rect_of(dis_child);
    assert!(w2 > 0.0 && h2 > 0.0, "child has a box");
    let hit = pipe.hit_at(x + w2 / 2.0, y + h2 / 2.0);
    assert_ne!(
        hit,
        Some(dis_child),
        "disabled parent skips subtree (documented simplification)"
    );
}

/// M6.1 smaller item 4: the resolved cursor for the hovered node
/// is observable as a value (winit can't be observed headless).
/// `cursor: pointer` on the button, `cursor: text` on the field,
/// and a `not-allowed` element all resolve through
/// `InputDispatcher::cursor_for_hover`; no hover resolves to
/// `Default`.
#[test]
fn cursor_value_for_hovered_node() {
    use rs_style::Cursor;
    let (mut fx, _sig, _clicks, _count) = build();
    let pipe = &mut fx.pipe;

    // No hover yet -> Default.
    assert_eq!(
        pipe.input
            .borrow()
            .cursor_for_hover(&pipe.arena_ref(), pipe.styles()),
        Cursor::Default
    );

    // Hover the button -> Pointer (from `.btn { cursor: pointer }`).
    let (bx, by, bw, bh) = pipe.rect_of(fx.btn);
    pipe.dispatch(InputEvent::PointerMove {
        x: bx + bw / 2.0,
        y: by + bh / 2.0,
    });
    pipe.frame((800.0, 600.0));
    assert_eq!(
        pipe.input
            .borrow()
            .cursor_for_hover(&pipe.arena_ref(), pipe.styles()),
        Cursor::Pointer
    );

    // Hover the text field -> Text (`.field { cursor: text }`).
    let (fx_x, fy, fw, fh) = pipe.rect_of(fx.field);
    pipe.dispatch(InputEvent::PointerMove {
        x: fx_x + fw / 2.0,
        y: fy + fh / 2.0,
    });
    pipe.frame((800.0, 600.0));
    assert_eq!(
        pipe.input
            .borrow()
            .cursor_for_hover(&pipe.arena_ref(), pipe.styles()),
        Cursor::Text
    );

    // An ENABLED element with `cursor: not-allowed` resolves to
    // NotAllowed (the disabled fixture button can't hover, so it
    // never demonstrates this — own mini-fixture).
    {
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
        let na = a.create(NodeKind::element("div").with_classes(&["na"]), Some(root));
        let css = ".root{width:300px;height:200px} \
                   .na{cursor:not-allowed;width:100px;height:50px}";
        let (rules, _, _kf) = parse_stylesheet(css, "na.css");
        let mut p2 = Pipeline::new(a, rules);
        p2.frame((800.0, 600.0));
        let (x, y, w2, h2) = p2.rect_of(na);
        p2.dispatch(InputEvent::PointerMove {
            x: x + w2 / 2.0,
            y: y + h2 / 2.0,
        });
        p2.frame((800.0, 600.0));
        assert_eq!(
            p2.input
                .borrow()
                .cursor_for_hover(&p2.arena_ref(), p2.styles()),
            Cursor::NotAllowed
        );
    }

    // Leave the window -> hover clears -> Default again.
    pipe.dispatch(InputEvent::PointerLeave);
    pipe.frame((800.0, 600.0));
    assert_eq!(
        pipe.input
            .borrow()
            .cursor_for_hover(&pipe.arena_ref(), pipe.styles()),
        Cursor::Default
    );
}
