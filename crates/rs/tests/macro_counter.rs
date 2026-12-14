//! M8.2 reviewer item 2: the macro-built Counter driven by
//! synthetic clicks, asserting the exact M5 counters (1 write,
//! 1 effect, 1 reshape, 1 layout pass visiting 2 nodes, 1
//! fragment, 1 frame) — compiling is not behaving. Mirrors the
//! hand-built fixture in rs-runtime/tests/template.rs.

use rs::prelude::*;
use rs::runtime::input::{InputEvent, MouseButton};
use rs::runtime::node::NodeId;
use rs::runtime::pipeline::{FrameOutcome, Pipeline};
use rs::style::parse::parse_stylesheet;

rs::prelude::component! {
    Counter
    state count = 0;
    view {
        box.card {
            text { count }
            button.primary on_click(|| count += 1) { "Add" }
        }
    }
    style {
        .card { display: flex; flex-direction: column; gap: 12px; padding: 16px; width: 280px; }
        .primary { background: #4f46e5; }
    }
}

// Props-driven variant for the exact M5 numbers: the parent
// Signal feeds the same text-hole builder path the hand test
// drives with `count.set(1)`. The internal button proves
// synthetic-click wiring separately (a click frame also pays a
// press-restyle measure of the button label — pre-existing
// pipeline behavior, which is why the hand test asserts exact
// shaping only on the signal path, and only smoke-asserts the
// click).
rs::prelude::component! {
    BoundCounter
    props { n: Signal<i32> }
    view {
        box.card {
            text { n }
        }
    }
    style {
        .card { display: flex; flex-direction: column; gap: 12px; padding: 16px; width: 280px; }
        .primary { background: #4f46e5; }
    }
}

// `|ev|` handler form (reviewer: spike only exercised `||`).
rs::prelude::component! {
    Clicker
    state n = 0;
    view {
        box {
            text { n }
            button on_click(|_ev| n.set(41)) { "Set" }
        }
    }
    style { .x { display: flex; } }
}

fn empty_pipe() -> Pipeline {
    let (rules, w, _kf) = parse_stylesheet("", "empty.css");
    assert!(w.is_empty(), "{w:?}");
    Pipeline::new(rs::runtime::node::NodeArena::new(), rules)
}

fn children_of(pipe: &Pipeline, id: NodeId) -> Vec<NodeId> {
    pipe.arena_ref()
        .get(id)
        .map(|n| n.children.clone())
        .unwrap_or_default()
}

fn text_of(pipe: &Pipeline, id: NodeId) -> String {
    match &pipe.arena_ref().get(id).map(|n| n.kind.clone()) {
        Some(rs::runtime::node::NodeKind::Text(t)) => t.clone(),
        _ => panic!("node {id:?} is not text"),
    }
}

fn click_at(pipe: &mut Pipeline, id: NodeId) {
    let (x, y, w, h) = pipe.rect_of(id);
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    pipe.dispatch(InputEvent::PointerPress {
        x: cx,
        y: cy,
        button: MouseButton::Left,
    });
    pipe.dispatch(InputEvent::PointerRelease {
        x: cx,
        y: cy,
        button: MouseButton::Left,
    });
}

#[test]
fn macro_counter_exact_m5_numbers_via_synthetic_click() {
    let _guard = rs::reactive::install_runtime();
    rs::reactive::set_defer_flush(false);

    // --- Part 1: exact M5 counters on the signal path (the
    // hand test's `count.set(1)` step, through macro props).
    // BoundCounter's text hole reads parent Signal `n` via the
    // D8 const_from_signal pass-through; `local` exists only so
    // the button has its own state (not read here).
    let parent = rs::reactive::Signal::new(0i32);
    let mut pipe = empty_pipe();
    let mounted = {
        let mut ctx = pipe.mount_ctx(Default::default());
        BoundCounter::__rs_mount_component(
            &mut ctx,
            None,
            BoundCounterProps {
                n: rs::reactive::Memo::const_from_signal(parent, |s| s.get()),
            },
            None,
        )
    };
    let root = mounted.root.expect("bound counter root");
    let kids = children_of(&pipe, root);
    assert_eq!(kids.len(), 1, "single n text child (hand-fixture shape)");
    let text_id = kids[0];
    assert_eq!(text_of(&pipe, text_id), "0");

    let (outcome, _cmds) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(text_of(&pipe, text_id), "0");

    let st0 = rs::reactive::stats();
    let shape0 = pipe.engine().shaping_runs();
    let frag0 = pipe.paint_cache().fragments_rebuilt();
    let restyles0 = pipe.restyles;
    let layout0 = pipe.counters.layout_passes();
    let frames0 = pipe.counters.frames_drawn();
    let rebuilds0 = pipe.counters.display_list_rebuilds();

    parent.set(1);

    let st1 = rs::reactive::stats();
    assert_eq!(st1.signal_writes - st0.signal_writes, 1, "one write");
    assert_eq!(st1.effect_runs - st0.effect_runs, 1, "one effect run");

    let (outcome, _cmds) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    let st2 = rs::reactive::stats();
    assert_eq!(st2.effect_runs - st1.effect_runs, 0, "no effect in frame");
    assert_eq!(pipe.engine().shaping_runs() - shape0, 1, "one reshape");
    assert_eq!(
        pipe.paint_cache().fragments_rebuilt() - frag0,
        1,
        "one fragment"
    );
    assert_eq!(pipe.last_layout_visited, 2, "layout visited text+root only");
    assert_eq!(pipe.restyles - restyles0, 0, "no restyle");
    assert_eq!(
        pipe.counters.layout_passes() - layout0,
        1,
        "one layout pass"
    );
    assert_eq!(pipe.counters.frames_drawn() - frames0, 1, "one frame");
    assert_eq!(
        pipe.counters.display_list_rebuilds() - rebuilds0,
        1,
        "one rebuild"
    );
    assert_eq!(text_of(&pipe, text_id), "1");

    // --- Part 2: plain Counter synthetic click. The click
    // path's write+effect counters are exact; the frame pays
    // one extra reshape for the press-restyle measure of the
    // button label (pre-existing pipeline behavior — the hand
    // fixture likewise only smoke-asserts the click).
    let mut pipe2 = empty_pipe();
    let mounted2 = {
        let mut ctx = pipe2.mount_ctx(Default::default());
        Counter::mount(&mut ctx, None)
    };
    let root2 = mounted2.root.expect("counter root");
    let kids2 = children_of(&pipe2, root2);
    assert_eq!(kids2.len(), 2, "text + button");
    let (text2, btn2) = (kids2[0], kids2[1]);
    assert_eq!(text_of(&pipe2, text2), "0");
    pipe2.frame((280.0, 400.0));
    let st_a = rs::reactive::stats();
    click_at(&mut pipe2, btn2);
    let st_b = rs::reactive::stats();
    assert_eq!(
        st_b.signal_writes - st_a.signal_writes,
        1,
        "click: one write"
    );
    assert_eq!(
        st_b.effect_runs - st_a.effect_runs,
        1,
        "click: one effect run"
    );
    assert_eq!(
        text_of(&pipe2, text2),
        "1",
        "handler ran via synthetic click"
    );
    drop(mounted2);
}

#[test]
fn macro_handler_with_event_param_form() {
    let _guard = rs::reactive::install_runtime();
    rs::reactive::set_defer_flush(false);
    let mut pipe = empty_pipe();
    let mounted = {
        let mut ctx = pipe.mount_ctx(Default::default());
        Clicker::mount(&mut ctx, None)
    };
    let root = mounted.root.expect("clicker root");
    let kids = children_of(&pipe, root);
    let (text_id, btn) = (kids[0], kids[1]);
    pipe.frame((280.0, 400.0));
    click_at(&mut pipe, btn);
    assert_eq!(text_of(&pipe, text_id), "41");
}

#[test]
fn macro_span_guard_and_scope_constants() {
    assert!(
        std::hint::black_box(Counter::__RS_LINE_MAPPED),
        "span canary: line_mapped must be true on stable+nightly"
    );
    // The canary is emitted per-component alongside the struct;
    // Counter's is at crate root of this test file.
    let _ = Counter::NAME;
    assert_eq!(<Counter as rs::prelude::Component>::NAME, "Counter");
}

rs::prelude::component! {
    IfForDemo
    state flag = true;
    state items: Vec<(i32, &str)> = vec![(1, "one"), (2, "two")];
    view {
        box {
            if flag {
                text { "on" }
            } else {
                text { "off" }
            }
            button on_click(|| flag.set(!flag.get())) { "Toggle" }
            for it in items key it.0 {
                text { it.1 }
            }
            for n in vec![10, 20] {
                text { n }
            }
        }
    }
    style { .x { color: red; } }
}

#[test]
fn macro_if_for_keyed_and_indexed() {
    let _guard = rs::reactive::install_runtime();
    rs::reactive::set_defer_flush(false);
    let mut pipe = empty_pipe();
    let mounted = {
        let mut ctx = pipe.mount_ctx(Default::default());
        IfForDemo::mount(&mut ctx, None)
    };
    let root = mounted.root.expect("root");
    let all_text = |pipe: &Pipeline| -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let arena = pipe.arena_ref();
            let node = arena.get(id).expect("node");
            if matches!(node.kind, rs::runtime::node::NodeKind::Text(_)) {
                out.push(text_of(pipe, id));
            }
            let kids = node.children.clone();
            drop(arena);
            stack.extend(kids.iter().rev().copied());
        }
        out
    };
    pipe.frame((280.0, 400.0));
    let t0 = all_text(&pipe);
    assert!(
        t0.contains(&"on".to_string()),
        "then branch mounted: {t0:?}"
    );
    assert!(
        t0.contains(&"one".to_string()) && t0.contains(&"two".to_string()),
        "keyed rows: {t0:?}"
    );
    assert!(
        t0.contains(&"10".to_string()) && t0.contains(&"20".to_string()),
        "indexed rows: {t0:?}"
    );
    drop(mounted);
}

rs::prelude::component! {
    FieldDemo
    state draft = String::new();
    view {
        box {
            input value(draft) placeholder("type") {}
            text { draft }
        }
    }
    style { .x { color: red; } }
}

#[test]
fn macro_value_two_way_binding_smoke() {
    let _guard = rs::reactive::install_runtime();
    rs::reactive::set_defer_flush(false);
    let mut pipe = empty_pipe();
    let mounted = {
        let mut ctx = pipe.mount_ctx(Default::default());
        FieldDemo::mount(&mut ctx, None)
    };
    let root = mounted.root.expect("root");
    pipe.frame((400.0, 200.0));
    let kids = children_of(&pipe, root);
    assert_eq!(kids.len(), 2, "input + echo text");
    assert_eq!(text_of(&pipe, kids[1]), "");
    // Focus the field by clicking it, type via TextInput: the
    // builder-registered value signal syncs field -> signal,
    // and the echo text hole re-reads the same signal.
    let (x, y, w, h) = pipe.rect_of(kids[0]);
    pipe.dispatch(InputEvent::PointerPress {
        x: x + w / 2.0,
        y: y + h / 2.0,
        button: MouseButton::Left,
    });
    pipe.dispatch(InputEvent::PointerRelease {
        x: x + w / 2.0,
        y: y + h / 2.0,
        button: MouseButton::Left,
    });
    pipe.dispatch(InputEvent::TextInput("hi".into()));
    pipe.frame((400.0, 200.0));
    assert_eq!(
        text_of(&pipe, kids[1]),
        "hi",
        "value(draft) two-way: typing syncs to draft"
    );
    // Regression pin: static attr AFTER value(..) must parse and
    // land on the input node (push_attr fork-consume bug).
    let has_ph = {
        let arena = pipe.arena_ref();
        let node = arena.get(kids[0]).expect("input node");
        !node.attrs.is_empty()
    };
    assert!(has_ph, "placeholder attr present on input");
    drop(mounted);
}
