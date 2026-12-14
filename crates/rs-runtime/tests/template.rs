//! M8.1 template-instantiation acceptance: hand-constructed
//! `Template` + `HoleSet` values driven through the one builder
//! (`MountCtx`), exactly the path macro-generated code (M8.2)
//! and M9 hot swap will run. Covers the exact M5 counters for a
//! hand Counter, `if`/`for` scope + diff semantics with the DOM
//! move counter, memo-backed props counters, dispatch-time
//! deferral (handler mounts / unmounts own element / flips an
//! `if` mid-bubble), scoped-style conflicts (computed + pixel),
//! per-scope keyframes, and the reload seam (scoped sets survive
//! a global reload; hover/focus survive both).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use rs_layout::input::{InputEvent, MouseButton};
use rs_layout::node::NodeId;
use rs_layout::pipeline::{FrameOutcome, Pipeline};
use rs_layout::template::{
    ElementTpl, HoleSet, MountCtx, Mounted, Template, TemplateNode, TextTpl, aggregate,
};
use rs_reactive::{Memo, Signal};
use rs_style::parse::parse_stylesheet;

const AVAIL: (f32, f32) = (800.0, 600.0);

fn leak(tpl: Template) -> &'static Template {
    Box::leak(Box::new(tpl))
}

fn el(
    tag: &'static str,
    classes: &'static [&'static str],
    children: Vec<TemplateNode>,
) -> ElementTpl {
    ElementTpl::new(tag)
        .with_classes(classes)
        .with_children(children)
}

fn text_hole(i: usize) -> TemplateNode {
    TemplateNode::Text(TextTpl {
        hole: Some(i),
        literal: "",
    })
}

fn text_lit(s: &'static str) -> TemplateNode {
    TemplateNode::Text(TextTpl {
        hole: None,
        literal: s,
    })
}

fn empty_pipe() -> Pipeline {
    // Empty arena: templates mount the root themselves.
    let (rules, w, _kf) = parse_stylesheet("", "empty.css");
    assert!(w.is_empty(), "{w:?}");
    Pipeline::new(rs_layout::node::NodeArena::new(), rules)
}

fn children_of(pipe: &Pipeline, id: NodeId) -> Vec<NodeId> {
    pipe.arena_ref()
        .get(id)
        .map(|n| n.children.clone())
        .unwrap_or_default()
}

fn text_of(pipe: &Pipeline, id: NodeId) -> String {
    match &pipe.arena_ref().get(id).map(|n| n.kind.clone()) {
        Some(rs_layout::node::NodeKind::Text(t)) => t.clone(),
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

/// The hand-built Counter (M5 shape: `.counter` column > value
/// text + `.btn` button "Add"). Returns (template, holes, count,
/// value-text accessor ids filled after mount).
struct CounterFixture {
    tpl: &'static Template,
    holes: Rc<HoleSet>,
    count: Signal<i32>,
}

fn counter_fixture() -> CounterFixture {
    let count = Signal::new(0i32);
    let c2 = count;
    let mut holes = HoleSet::default();
    holes.texts.push(Rc::new(move || c2.get().to_string()));
    holes
        .events
        .push(Rc::new(move |_ev: &mut rs_layout::input::Event| {
            count.set(count.get() + 1);
        }));
    let root = TemplateNode::Element(el(
        "div",
        &["counter"],
        vec![text_hole(0), clickable_button(&["btn"], "Add")],
    ));
    let tpl = leak(Template {
        #[cfg(feature = "hot-reload")]
        dev: None,
        root,
        style: ".counter{display:flex;flex-direction:column;gap:8px;padding:16px;width:280px;background:#232946;color:#fffffe}.value{font-size:32px}.btn{width:120px;height:36px;background:#4f46e5}",
        scope_id: "rs-counter-test0001",
    });
    CounterFixture {
        tpl,
        holes: Rc::new(holes),
        count,
    }
}

/// Test-only helper: attach click hole 0 to an element in place.
trait TapEvents {
    fn tap_events(&mut self) -> &mut Self;
}
impl TapEvents for ElementTpl {
    fn tap_events(&mut self) -> &mut Self {
        self.events.push(("click", 0));
        self
    }
}

fn clickable_button(classes: &'static [&'static str], label: &'static str) -> TemplateNode {
    let mut b = ElementTpl::new("button")
        .with_classes(classes)
        .with_children(vec![text_lit(label)]);
    b.tap_events();
    TemplateNode::Element(b)
}

#[test]
fn hand_counter_exact_m5_numbers() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let fx = counter_fixture();
    let mut pipe = empty_pipe();
    let mounted = pipe.mount_component(fx.tpl, fx.holes.clone());
    let root = mounted.root.expect("counter root");
    let kids = children_of(&pipe, root);
    assert_eq!(kids.len(), 2, "text + button");
    let (text_id, btn) = (kids[0], kids[1]);
    assert_eq!(text_of(&pipe, text_id), "0");

    // Baseline frame establishes initial state (M5 sequencing).
    let (outcome, _cmds) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(text_of(&pipe, text_id), "0");

    let st0 = rs_reactive::stats();
    let shape0 = pipe.engine().shaping_runs();
    let frag0 = pipe.paint_cache().fragments_rebuilt();
    let restyles0 = pipe.restyles;
    let layout0 = pipe.counters.layout_passes();
    let frames0 = pipe.counters.frames_drawn();
    let rebuilds0 = pipe.counters.display_list_rebuilds();

    fx.count.set(1);

    let st1 = rs_reactive::stats();
    assert_eq!(st1.signal_writes - st0.signal_writes, 1, "one write");
    assert_eq!(
        st1.effect_runs - st0.effect_runs,
        1,
        "exactly one hole-effect run"
    );

    let (outcome, _cmds) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    let st2 = rs_reactive::stats();
    assert_eq!(
        st2.effect_runs - st1.effect_runs,
        0,
        "frame must not re-run the hole"
    );
    assert_eq!(pipe.engine().shaping_runs() - shape0, 1, "one reshape");
    assert_eq!(
        pipe.paint_cache().fragments_rebuilt() - frag0,
        1,
        "one fragment"
    );
    assert_eq!(pipe.last_layout_visited, 2, "layout visited text+root only");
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
        "one rebuild"
    );
    assert_eq!(text_of(&pipe, text_id), "1");

    // Same-value write: zero of everything.
    let st3 = rs_reactive::stats();
    let shape3 = pipe.engine().shaping_runs();
    fx.count.set(1);
    let (outcome, cmds) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Clean);
    assert!(cmds.is_empty());
    let st4 = rs_reactive::stats();
    assert_eq!(st4.signal_writes, st3.signal_writes);
    assert_eq!(st4.effect_runs, st3.effect_runs);
    assert_eq!(pipe.engine().shaping_runs(), shape3);

    // Real dispatch smoke: press+release the button bumps by one
    // through the template-wired event hole.
    click_at(&mut pipe, btn);
    let (outcome, _) = pipe.frame((280.0, 400.0));
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(
        text_of(&pipe, text_id),
        "2",
        "click handler ran via template wiring"
    );
    drop(mounted);
}

#[test]
fn if_toggle_100x_returns_to_baseline() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let flag = Signal::new(false);
    // Then-branch: a box carrying an infinite animation (so
    // live_animations is nonzero while mounted) with text hole.
    let branch_text = Signal::new("then".to_string());
    let mut holes = HoleSet::default();
    holes.if_conds.push(Rc::new(move || flag.get()));
    let bt = branch_text;
    let branch_text_writer = bt;
    holes.texts.push(Rc::new(move || bt.get()));
    let then_tpl: &'static [TemplateNode] = Box::leak(Box::new(vec![TemplateNode::Element(el(
        "div",
        &["anim"],
        vec![text_hole(0)],
    ))]));
    let else_tpl: &'static [TemplateNode] = Box::leak(Box::new(vec![text_lit("else")]));
    let then_tpl = then_tpl.to_vec();
    let else_tpl = else_tpl.to_vec();
    // Clones for the factory closure.
    let then_nodes: Vec<TemplateNode> = then_tpl.clone();
    let else_nodes: Vec<TemplateNode> = else_tpl.clone();
    holes.ifs.push(Rc::new(move |ctx: &mut MountCtx, _parent| {
        let nodes = if rs_reactive::untracked(|| flag.get()) {
            &then_nodes
        } else {
            &else_nodes
        };
        let parts = ctx.mount_fragment(nodes, ctx.parent);
        aggregate(parts, ctx.cells.clone())
    }));
    let holes = Rc::new(holes);
    let tpl = leak(Template {
        #[cfg(feature = "hot-reload")]
        dev: None,
        root: TemplateNode::Element(el(
            "div",
            &["root"],
            vec![text_lit("A"), TemplateNode::If { id: 0 }, text_lit("B")],
        )),
        style: ".root{display:flex}.anim{animation: pulse 1s ease-in-out infinite alternate;background:#111111}@keyframes pulse{from{opacity:0.2}to{opacity:1}}",
        scope_id: "rs-if-test0002",
    });
    let mut pipe = empty_pipe();
    let mounted = pipe.mount_component(tpl, holes);
    let root = mounted.root.expect("root");
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);

    // Sibling order: A, else-text, B.
    let kids = children_of(&pipe, root);
    assert_eq!(kids.len(), 3, "A, branch, B");
    assert_eq!(text_of(&pipe, kids[1]), "else");
    let len0 = pipe.arena_ref().len();
    let subs0 = rs_reactive::stats().live_subscriptions;
    let anims0 = pipe.live_animations();

    // Toggle on: branch mounts its own scope between A and B.
    flag.set(true);
    // Text hole inside the branch reads branch_text — the driver
    // flipped, the branch text effect subscribes to branch_text.
    pipe.frame(AVAIL);
    let kids = children_of(&pipe, root);
    assert_eq!(kids.len(), 3);
    let branch_el = kids[1];
    let inner_texts = children_of(&pipe, branch_el);
    assert_eq!(text_of(&pipe, inner_texts[0]), "then");
    assert_eq!(text_of(&pipe, kids[2]), "B", "sibling order preserved");
    assert!(pipe.live_animations() > anims0, "branch animation live");

    // Toggle back: baseline returns exactly (subs, nodes, anims).
    flag.set(false);
    pipe.frame(AVAIL);
    assert_eq!(
        rs_reactive::stats().live_subscriptions,
        subs0,
        "no leaked subscriptions"
    );
    assert_eq!(pipe.arena_ref().len(), len0, "no leaked nodes");
    assert_eq!(pipe.live_animations(), anims0, "no leaked animations");
    let kids = children_of(&pipe, root);
    assert_eq!(kids.len(), 3);
    assert_eq!(text_of(&pipe, kids[1]), "else");

    // 100 toggles: still baseline, order intact every time.
    for i in 0..100 {
        flag.set(i % 2 == 0);
        pipe.frame(AVAIL);
        let kids = children_of(&pipe, root);
        assert_eq!(kids.len(), 3, "toggle {i}: exactly 3 children");
        assert_eq!(text_of(&pipe, kids[0]), "A");
        assert_eq!(text_of(&pipe, kids[2]), "B");
        // branch_text write must re-run only while `then` mounted.
        if i % 2 == 0 {
            branch_text_writer.set(format!("then{i}"));
            pipe.frame(AVAIL);
            let b = children_of(&pipe, root)[1];
            assert_eq!(text_of(&pipe, children_of(&pipe, b)[0]), format!("then{i}"));
        }
        flag.set(false);
        pipe.frame(AVAIL);
    }
    assert_eq!(
        rs_reactive::stats().live_subscriptions,
        subs0,
        "100 toggles: subs baseline"
    );
    assert_eq!(pipe.arena_ref().len(), len0, "100 toggles: node baseline");
    assert_eq!(
        pipe.live_animations(),
        anims0,
        "100 toggles: animations baseline"
    );
    drop(mounted);
}

/// A list item: stable key + per-item title signal (row captures
/// the Signal handle at mount; keyed reuse keeps it).
#[derive(Clone)]
struct Item {
    id: u32,
    title: Signal<String>,
}

impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.title == other.title
    }
}

struct ForFixture {
    tpl: &'static Template,
    holes: Rc<HoleSet>,
    items: Signal<Vec<Item>>,
}

fn for_fixture(n: u32) -> ForFixture {
    let items: Vec<Item> = (0..n)
        .map(|i| Item {
            id: i,
            title: Signal::new(format!("item{i}")),
        })
        .collect();
    let list = Signal::new(items);
    let row_roots: Rc<RefCell<Vec<NodeId>>> = Rc::new(RefCell::new(Vec::new()));
    let mut holes = HoleSet::default();
    // Row text hole 0 reads the CURRENT item's title — but the
    // hole is a single closure; the factory makes per-row text
    // holes by mounting Text nodes whose hole closures capture
    // the item signal directly below (template holes are only
    // needed for the element shape; row text uses a dedicated
    // hole registered per mount via a fresh HoleSet? No — the
    // builder reads holes.texts[i] for a Text node. For rows,
    // the factory mounts via ctx but the TextTpl hole must read
    // the item's signal. Approach: register ONE text hole whose
    // value depends on a per-row cell set by the factory before
    // mounting that row... simpler: the factory builds the row
    // with mount_text directly through a private template whose
    // hole is index 0, and hole 0 is a dispatch table on a
    // thread-local-ish stack cell. Cleanest correct approach:
    // hole 0 reads from `current_item` cell the factory sets
    // around each row mount (single-threaded builder).
    let current: Rc<RefCell<Option<Signal<String>>>> = Rc::new(RefCell::new(None));
    let cur2 = current.clone();
    holes.texts.push(Rc::new(move || {
        cur2.borrow().as_ref().map(|s| s.get()).unwrap_or_default()
    }));
    let rr = row_roots.clone();
    let list2 = list;
    holes.fors.push(Rc::new(move |ctx: &mut MountCtx, _parent| {
        let cur3 = current.clone();
        let rr2 = rr.clone();
        let list3 = list2;
        ctx.mount_for_keyed(
            move || list3.get(),
            |it: &Item| it.id,
            move |cctx: &mut MountCtx, item: &Item| {
                *cur3.borrow_mut() = Some(item.title);
                let row_tpl_node = TemplateNode::Element(el("div", &["row"], vec![text_hole(0)]));
                let parts = cctx.mount_fragment(&[row_tpl_node], cctx.parent);
                *cur3.borrow_mut() = None;
                let agg = aggregate(parts, cctx.cells.clone());
                rr2.borrow_mut().push(agg.root.expect("row root"));
                agg
            },
        )
    }));
    let tpl = leak(Template {
        #[cfg(feature = "hot-reload")]
        dev: None,
        root: TemplateNode::Element(el("div", &["list"], vec![TemplateNode::For { id: 0 }])),
        style: ".list{display:flex;flex-direction:column}.row{height:20px}",
        scope_id: "rs-for-test0003",
    });
    ForFixture {
        tpl,
        holes: Rc::new(holes),
        items: list,
    }
}

fn row_texts(pipe: &Pipeline, list_root: NodeId) -> Vec<String> {
    children_of(pipe, list_root)
        .iter()
        .map(|row| {
            let inner = children_of(pipe, *row);
            assert_eq!(inner.len(), 1, "row has one text child");
            text_of(pipe, inner[0])
        })
        .collect()
}

#[test]
fn for_keyed_append_reverse_remove_middle() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let fx = for_fixture(1000);
    let mut pipe = empty_pipe();
    let mounted = pipe.mount_component(fx.tpl, fx.holes.clone());
    let root = mounted.root.expect("list root");
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(children_of(&pipe, root).len(), 1000);
    let before_ids = children_of(&pipe, root);
    let before_set: HashSet<NodeId> = before_ids.iter().copied().collect();
    assert_eq!(before_set.len(), 1000);

    // --- append 1: exactly one new subtree, zero reshapes elsewhere
    let items = fx.items.peek();
    let new_item = Item {
        id: 1000,
        title: Signal::new("item1000".into()),
    };
    let mut with_new = items.clone();
    with_new.push(new_item);
    let shape0 = pipe.engine().shaping_runs();
    let moves0 = pipe.dom_moves();
    let subs0 = rs_reactive::stats().live_subscriptions;
    fx.items.set(with_new);
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    let after_ids = children_of(&pipe, root);
    assert_eq!(after_ids.len(), 1001);
    assert_eq!(
        &after_ids[..1000],
        &before_ids[..],
        "existing rows untouched, same order"
    );
    assert!(!before_set.contains(&after_ids[1000]), "one fresh subtree");
    // The new row's text shapes once; nothing else reshapes.
    assert_eq!(
        pipe.engine().shaping_runs() - shape0,
        1,
        "exactly the new row reshapes"
    );
    assert_eq!(pipe.dom_moves() - moves0, 0, "append needs no moves");
    assert!(
        rs_reactive::stats().live_subscriptions > subs0,
        "new row subscribed"
    );

    // --- reverse 1000 (of the 1001): LIS minimal moves, 0 reshapes
    let cur = fx.items.peek();
    let mut rev: Vec<Item> = cur[..1000].to_vec();
    rev.reverse();
    rev.push(cur[1000].clone());
    let shape1 = pipe.engine().shaping_runs();
    let moves1 = pipe.dom_moves();
    fx.items.set(rev);
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    let ids = children_of(&pipe, root);
    assert_eq!(ids.len(), 1001);
    assert_eq!(ids[1000], after_ids[1000], "last row untouched");
    assert_eq!(
        ids[..1000],
        after_ids[..1000].iter().rev().copied().collect::<Vec<_>>()[..],
        "reversed order"
    );
    assert_eq!(
        pipe.engine().shaping_runs() - shape1,
        0,
        "reorder reshapes nothing"
    );
    // Reversing n distinct keys minimally moves n-1 (LIS length 1).
    assert_eq!(
        pipe.dom_moves() - moves1,
        999,
        "reverse of 1000 = 999 DOM moves"
    );
    let texts = row_texts(&pipe, root);
    assert_eq!(texts[0], "item999");
    assert_eq!(texts[999], "item0");
    assert_eq!(texts[1000], "item1000");

    // --- remove middle (id 500): only that row's scope disposed
    let cur = fx.items.peek();
    let pos500 = cur
        .iter()
        .position(|it| it.id == 500)
        .expect("id 500 present");
    let mut smaller = cur.clone();
    smaller.remove(pos500);
    let subs_before = rs_reactive::stats().live_subscriptions;
    let moves2 = pipe.dom_moves();
    fx.items.set(smaller);
    pipe.frame(AVAIL);
    let subs_after = rs_reactive::stats().live_subscriptions;
    // One row = one text-hole effect subscription (+ maybe the
    // row's memo-less reads). Drop must be small and positive:
    // exactly the disposed row's subscriptions, other 1000 rows
    // keep theirs.
    assert!(subs_after < subs_before, "removed row unsubscribed");
    assert!(
        subs_before - subs_after <= 2,
        "only the removed row disposed (dropped {} subs)",
        subs_before - subs_after
    );
    assert_eq!(
        pipe.dom_moves() - moves2,
        0,
        "middle removal needs no moves"
    );
    assert_eq!(children_of(&pipe, root).len(), 1000);
    assert!(!row_texts(&pipe, root).iter().any(|t| t == "item500"));

    // --- duplicate keys: debug warning, no panic mid-flush
    let cur = fx.items.peek();
    let mut dup = cur.clone();
    dup.push(cur[0].clone()); // duplicate id of row 0 at the end
    fx.items.set(dup);
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(
        outcome,
        FrameOutcome::Drew,
        "duplicate keys must not panic the flush"
    );
    assert_eq!(
        children_of(&pipe, root).len(),
        1001,
        "duplicate mounts a fresh row"
    );
    drop(mounted);
}

#[test]
fn props_memo_backed_exact_counters_and_passthrough_cost() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    // Parent signal -> prop Memo -> child text hole (the D8 path:
    // child reads title.get()).
    let name = Signal::new("alpha".to_string());
    let name_writer = name;
    let title: Memo<String> = Memo::new(move || name.get());
    let mut holes = HoleSet::default();
    holes.texts.push(Rc::new(move || title.get()));
    holes.texts.push(Rc::new(|| "literal".to_string()));
    let tpl = leak(Template {
        #[cfg(feature = "hot-reload")]
        dev: None,
        root: TemplateNode::Element(el("div", &["child"], vec![text_hole(0), text_hole(1)])),
        style: ".child{display:flex}",
        scope_id: "rs-props-test004",
    });
    let mut pipe = empty_pipe();
    // Mount the child directly (its "props" close over the memo).
    let mut ctx = pipe.mount_ctx(Rc::new(holes));
    let mounted = ctx.mount(tpl, None);
    let root = mounted.root.expect("child root");
    let kids = children_of(&pipe, root);
    let (dyn_text, lit_text) = (kids[0], kids[1]);
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(text_of(&pipe, dyn_text), "alpha");
    assert_eq!(text_of(&pipe, lit_text), "literal");

    // Parent write: 1 write, 1 memo eval, 1 effect, then frame:
    // 1 reshape, 1 layout pass, 1 frame — nothing else.
    let st0 = rs_reactive::stats();
    let shape0 = pipe.engine().shaping_runs();
    let layout0 = pipe.counters.layout_passes();
    let frames0 = pipe.counters.frames_drawn();
    let restyles0 = pipe.restyles;
    name_writer.set("beta".to_string());
    let st1 = rs_reactive::stats();
    assert_eq!(st1.signal_writes - st0.signal_writes, 1, "one parent write");
    assert_eq!(st1.memo_runs - st0.memo_runs, 1, "exactly one memo eval");
    assert_eq!(
        st1.effect_runs - st0.effect_runs,
        1,
        "exactly one hole effect"
    );
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    assert_eq!(pipe.engine().shaping_runs() - shape0, 1, "one reshape");
    assert_eq!(
        pipe.counters.layout_passes() - layout0,
        1,
        "one layout pass"
    );
    assert_eq!(pipe.counters.frames_drawn() - frames0, 1, "one frame");
    assert_eq!(pipe.restyles - restyles0, 0, "no restyle");
    assert_eq!(text_of(&pipe, dyn_text), "beta");

    // Literal passthrough cost: a fresh mount whose holes are
    // literals/bare reads creates NO memo and its text effect is
    // the only effect — memo_runs delta across mount+frame is 0.
    let mut holes2 = HoleSet::default();
    holes2.texts.push(Rc::new(|| "just a literal".to_string()));
    let tpl2 = leak(Template {
        #[cfg(feature = "hot-reload")]
        dev: None,
        root: TemplateNode::Element(el("div", &["child"], vec![text_hole(0)])),
        style: "",
        scope_id: "rs-props-test005",
    });
    let memo0 = rs_reactive::stats().memo_runs;
    let mut ctx2 = pipe.mount_ctx(Rc::new(holes2));
    // NOTE: second arena root would clobber `root` (create with
    // parent None overwrites), so mount under the first root.
    let mounted2 = ctx2.mount(tpl2, Some(root));
    pipe.frame(AVAIL);
    assert_eq!(
        rs_reactive::stats().memo_runs - memo0,
        0,
        "literal passthrough: no memo created or evaluated"
    );
    drop(mounted2);
    drop(mounted);
}

#[test]
fn dispatch_defers_mount_unmount_and_if_flip() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    // --- (1) handler mounts new nodes mid-dispatch (no panic,
    // nodes exist after dispatch returns).
    let extra_ids: Rc<RefCell<Vec<NodeId>>> = Rc::new(RefCell::new(Vec::new()));
    // Mounted fragments created by handlers are retained here —
    // dropping a Mounted disposes its subtree (by design).
    let retained: Rc<RefCell<Vec<Mounted>>> = Rc::new(RefCell::new(Vec::new()));
    let ctx_handle: Rc<RefCell<Option<MountCtx>>> = Rc::new(RefCell::new(None));
    let parent_handle: Rc<RefCell<Option<NodeId>>> = Rc::new(RefCell::new(None));
    let mut holes = HoleSet::default();
    {
        let ch = ctx_handle.clone();
        let ph = parent_handle.clone();
        let ei = extra_ids.clone();
        let retained = retained.clone();
        holes
            .events
            .push(Rc::new(move |_ev: &mut rs_layout::input::Event| {
                // Borrow discipline: the handler never touches the
                // arena/input cells (dispatch holds them); it queues
                // the mount on the ctx, applied post-dispatch.
                let ctx = ch.borrow().clone().expect("ctx installed");
                let parent = ph.borrow().expect("parent installed");
                let ei2 = ei.clone();
                let retained2 = retained.clone();
                ctx.queue_mount(move |c: &mut MountCtx| {
                    let node = TemplateNode::Element(el("div", &["extra"], vec![text_lit("new")]));
                    let mut sub = c.positioned(Some(parent), usize::MAX);
                    let parts = sub.mount_fragment(&[node], Some(parent));
                    ei2.borrow_mut().extend(parts[0].roots.iter().copied());
                    retained2.borrow_mut().extend(parts);
                });
            }));
    }
    let tpl = leak(Template {
        #[cfg(feature = "hot-reload")]
        dev: None,
        root: clickable_button(&["btn"], "go"),
        style: ".btn{width:100px;height:40px}",
        scope_id: "rs-disp-test0006",
    });
    let mut pipe = empty_pipe();
    let mut ctx = pipe.mount_ctx(Rc::new(holes));
    let mounted = ctx.mount(tpl, None);
    let btn = mounted.root.expect("btn");
    *ctx_handle.borrow_mut() = Some(ctx.clone());
    *parent_handle.borrow_mut() = Some(btn);
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    let len_before = pipe.arena_ref().len();
    click_at(&mut pipe, btn);
    assert!(
        !extra_ids.borrow().is_empty(),
        "handler mount applied after dispatch completed"
    );
    let new_id = extra_ids.borrow()[0];
    assert!(
        pipe.arena_ref().get(new_id).is_some(),
        "mounted node lives in arena"
    );
    assert!(pipe.arena_ref().len() > len_before);
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(
        outcome,
        FrameOutcome::Drew,
        "frame after deferred mount draws"
    );
    drop(mounted);

    // --- (2) handler unmounts its own element: removal deferred
    // until dispatch completes; ancestor (bubble) still runs;
    // arena still holds the node DURING the dispatch.
    let mut pipe2 = empty_pipe();
    let self_slot: Rc<RefCell<Option<Mounted>>> = Rc::new(RefCell::new(None));
    let seen_alive: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let ancestor_ran: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let mut h = HoleSet::default();
    let ss = self_slot.clone();
    let sa = seen_alive.clone();
    h.events
        .push(Rc::new(move |_ev: &mut rs_layout::input::Event| {
            // Bubbling continues after this handler: the ancestor
            // handler below records arena state — but it cannot
            // borrow the arena cell (dispatch holds it). Instead we
            // record via the deferred-removal invariant: disposal
            // here only QUEUES removal; the node is still in
            // pending_removals, unobservable mid-dispatch except by
            // the ancestor seeing the pre-disposal tree. Mark that we
            // disposed before the ancestor ran, then assert after
            // dispatch that the node is gone (deferred apply).
            let m = ss.borrow_mut().take().expect("mounted stored");
            m.dispose();
            sa.set(true); // disposal happened mid-dispatch without panic
        }));
    let ar = ancestor_ran.clone();
    let ar2 = ancestor_ran.clone();
    h.events
        .push(Rc::new(move |_ev: &mut rs_layout::input::Event| {
            ar.set(true);
        }));
    let tpl_self = leak(Template {
        #[cfg(feature = "hot-reload")]
        dev: None,
        root: TemplateNode::Element(
            ElementTpl::new("div")
                .with_classes(&["wrap"])
                .with_children(vec![clickable_button(&["btn"], "self")]),
        ),
        style: ".wrap{display:flex}.btn{width:100px;height:40px}",
        scope_id: "rs-disp-test0008",
    });
    let m = pipe2.mount_component(tpl_self, Rc::new(h));
    let wrap = m.root.expect("wrap");
    let btn2 = children_of(&pipe2, wrap)[0];
    *self_slot.borrow_mut() = Some(m);
    // Ancestor handler on wrap: register directly.
    pipe2
        .input
        .borrow_mut()
        .on_click(wrap, move |_ev| ar2.set(true));
    pipe2.frame(AVAIL);
    let len_pre = pipe2.arena_ref().len();
    click_at(&mut pipe2, btn2);
    assert!(seen_alive.get(), "self-unmount handler ran mid-dispatch");
    assert!(
        ancestor_ran.get(),
        "bubble reached ancestor after self-unmount"
    );
    assert!(
        pipe2.arena_ref().len() < len_pre,
        "deferred removal applied after dispatch completed"
    );
    assert!(
        pipe2.arena_ref().get(btn2).is_none(),
        "own element gone post-dispatch"
    );
    let (outcome, _) = pipe2.frame(AVAIL);
    assert_eq!(
        outcome,
        FrameOutcome::Drew,
        "frame after deferred removal draws cleanly"
    );

    // --- (3) handler writes the cond signal: `if` flip is
    // deferred until the bubble completes; the text hole inside
    // the branch (reading the SAME signal) must not panic.
    let mut pipe3 = empty_pipe();
    let flag = Signal::new(false);
    let mut h = HoleSet::default();
    h.if_conds.push(Rc::new(move || flag.get()));
    let fl = flag;
    h.texts.push(Rc::new(
        move || if fl.get() { "ON".into() } else { "OFF".into() },
    ));
    h.events
        .push(Rc::new(move |_ev: &mut rs_layout::input::Event| {
            flag.set(true);
        }));
    let then_nodes = vec![TemplateNode::Element(el(
        "div",
        &["on"],
        vec![text_hole(0)],
    ))];
    let else_nodes = vec![text_lit("off")];
    h.ifs.push(Rc::new(move |ctx: &mut MountCtx, _p| {
        let nodes = if rs_reactive::untracked(|| flag.get()) {
            &then_nodes
        } else {
            &else_nodes
        };
        aggregate(ctx.mount_fragment(nodes, ctx.parent), ctx.cells.clone())
    }));
    let tpl_flip = leak(Template {
        #[cfg(feature = "hot-reload")]
        dev: None,
        root: TemplateNode::Element(el(
            "div",
            &["wrap"],
            vec![
                TemplateNode::If { id: 0 },
                clickable_button(&["btn"], "flip"),
            ],
        )),
        style: ".wrap{display:flex}.btn{width:80px;height:40px}.on{color:#ffffff}",
        scope_id: "rs-disp-test0009",
    });
    let m3 = pipe3.mount_component(tpl_flip, Rc::new(h));
    let wroot = m3.root.expect("wrap root");
    pipe3.frame(AVAIL);
    let kids = children_of(&pipe3, wroot);
    assert_eq!(text_of(&pipe3, kids[0]), "off");
    let btn3 = kids[1];
    // Click flips the flag mid-bubble: the if driver defers, the
    // (already mounted) text hole effect defers — no panic, and
    // after dispatch+frame the ON branch shows.
    click_at(&mut pipe3, btn3);
    let (outcome, _) = pipe3.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    let kids = children_of(&pipe3, wroot);
    let inner = children_of(&pipe3, kids[0]);
    assert_eq!(
        text_of(&pipe3, inner[0]),
        "ON",
        "if flipped + text deferred-applied"
    );
    drop(m3);
}

// ── Part 2: scoped styles, per-scope keyframes, reload seam ──

/// Two `Template`s with conflicting `.card` rules and DIFFERENT
/// scope ids: computed styles must differ per component (the
/// scoped class disambiguates), and a pixel probe must show red
/// under A and blue under B.
#[test]
fn scoped_card_conflict_computed_and_pixel() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let card_tpl = |scope_id: &'static str, color: &str| {
        leak(Template {
            #[cfg(feature = "hot-reload")]
            dev: None,
            root: TemplateNode::Element(el("div", &["card"], vec![text_lit("x")])),
            style: Box::leak(
                format!(".card{{width:120px;height:80px;background:{color}}}").into_boxed_str(),
            ),
            scope_id,
        })
    };
    let tpl_a = card_tpl("rs-card-a-test0010", "#ff0000");
    let tpl_b = card_tpl("rs-card-b-test0011", "#0000ff");

    let mut pipe = empty_pipe();
    // Plain wrapper root; A and B mount as stacked siblings
    // (mounting B *under* A would paint B over A's center).
    let wrap_nodes = vec![TemplateNode::Element(el("div", &[], vec![]))];
    let mw;
    let wrap_root;
    {
        let mut ctx = pipe.mount_ctx(Rc::new(HoleSet::default()));
        let parts = ctx.mount_fragment(&wrap_nodes, None);
        mw = aggregate(parts, ctx.cells.clone());
        wrap_root = mw.root.expect("wrap root");
    }
    let ma = pipe.mount_component_at(tpl_a, Rc::new(HoleSet::default()), wrap_root);
    let card_a = ma.root.expect("A root");
    let mb = pipe.mount_component_at(tpl_b, Rc::new(HoleSet::default()), wrap_root);
    let card_b = mb.root.expect("B root");
    let (outcome, scene) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);

    let styles = pipe.styles();
    let bg_a = styles.get(&card_a).expect("A styled").background;
    let bg_b = styles.get(&card_b).expect("B styled").background;
    assert!(
        (bg_a[0] - 1.0).abs() < 0.01 && bg_a[1].abs() < 0.01 && bg_a[2].abs() < 0.01,
        "A .card is red: {bg_a:?}"
    );
    assert!(
        (bg_b[2] - 1.0).abs() < 0.01 && bg_b[0].abs() < 0.01 && bg_b[1].abs() < 0.01,
        "B .card is blue: {bg_b:?}"
    );

    // Pixel probe (acceptance pattern from animation.rs): center
    // of each card must render its own scope's color.
    let Some(mut gpu) = rs_render::headless::HeadlessRenderer::new(
        rs_render::headless::AdapterPreference::Software,
    ) else {
        eprintln!("scoped pixel probe: no headless adapter — computed asserts already passed");
        return;
    };
    let img = gpu
        .render(&scene, 800, 600, 1.0, wgpu::Color::TRANSPARENT)
        .expect("headless render produced a frame");
    let (ax, ay, aw, ah) = pipe.rect_of(card_a);
    let (bx, by, bw, bh) = pipe.rect_of(card_b);
    assert!(aw > 4.0 && ah > 4.0, "A rect sane: {ax},{ay},{aw}x{ah}");
    rs_render::headless::assert_pixel_near(
        &img,
        (ax + aw / 2.0) as u32,
        (ay + ah / 2.0) as u32,
        [255, 0, 0, 255],
        16,
    );
    if bh > 4.0 && by + bh / 2.0 < 600.0 {
        rs_render::headless::assert_pixel_near(
            &img,
            (bx + bw / 2.0) as u32,
            (by + bh / 2.0) as u32,
            [0, 0, 255, 255],
            16,
        );
    }
    drop(ma);
    drop(mb);
    drop(mw);
}

/// Two scopes BOTH define `@keyframes pulse` with different end
/// scales and reference `animation: pulse ...`. The rename
/// (`pulse@<scope>`) must keep them independent: stepping the
/// clock shows each element following its OWN keyframes.
#[test]
fn keyframes_renamed_per_scope() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let pulse_tpl = |scope_id: &'static str, end: &str| {
        leak(Template {
            #[cfg(feature = "hot-reload")]
            dev: None,
            root: TemplateNode::Element(el("div", &["p"], vec![])),
            style: Box::leak(
                format!(
                    ".p{{width:40px;height:40px;animation:pulse 1000ms linear infinite alternate}} \
                     @keyframes pulse{{from{{scale:1}}to{{scale:{end}}}}}"
                )
                .into_boxed_str(),
            ),
            scope_id,
        })
    };
    let tpl_a = pulse_tpl("rs-pulse-a-test0012", "2");
    let tpl_b = pulse_tpl("rs-pulse-b-test0013", "3");

    let mut pipe = empty_pipe();
    let ma = pipe.mount_component(tpl_a, Rc::new(HoleSet::default()));
    let node_a = ma.root.expect("A root");
    let mb = pipe.mount_component_at(tpl_b, Rc::new(HoleSet::default()), node_a);
    let node_b = mb.root.expect("B root");
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);
    // Mount frame syncs both animations (renamed rules found).
    assert_eq!(pipe.live_animations(), 2, "both scoped pulses live");

    pipe.set_clock_ms(1000);
    pipe.frame(AVAIL);
    let sa = scale_opt(pipe.animated_value(node_a, "scale"));
    let sb = scale_opt(pipe.animated_value(node_b, "scale"));
    assert!(
        (sa - 2.0).abs() < 0.01,
        "A follows ITS pulse (to scale 2): {sa}"
    );
    assert!(
        (sb - 3.0).abs() < 0.01,
        "B follows ITS pulse (to scale 3): {sb}"
    );
    drop(ma);
    drop(mb);
}

fn scale_opt(v: Option<rs_layout::anim::AnimValue>) -> f32 {
    match v {
        Some(rs_layout::anim::AnimValue::TransformList(fns)) => fns
            .iter()
            .find_map(|f| match f {
                rs_layout::anim::TransformFn::Scale(x, _) => Some(*x),
                _ => None,
            })
            .unwrap_or(f32::NAN),
        Some(rs_layout::anim::AnimValue::Matrix(m)) => m.a,
        _ => f32::NAN,
    }
}

/// Reload seam: a global `reload_styles` must NOT drop scoped
/// sets; `reload_scoped` replaces one scope only; hover and
/// focus survive both (the M9 hot-swap hook contract).
#[test]
fn reload_keeps_scoped_and_interaction() {
    let _guard = rs_reactive::install_runtime();
    rs_reactive::set_defer_flush(false);
    let card_tpl = |scope_id: &'static str, color: &str| {
        leak(Template {
            #[cfg(feature = "hot-reload")]
            dev: None,
            root: TemplateNode::Element(el(
                "div",
                &["card"],
                vec![clickable_button(&["btn"], "go")],
            )),
            style: Box::leak(
                format!(
                    ".card{{width:200px;height:120px;background:{color}}} \
                     .btn{{width:80px;height:32px}}"
                )
                .into_boxed_str(),
            ),
            scope_id,
        })
    };
    let tpl_a = card_tpl("rs-rel-a-test0014", "#ff0000");
    let tpl_b = card_tpl("rs-rel-b-test0015", "#00ff00");

    let mut holes_a = HoleSet::default();
    holes_a
        .events
        .push(Rc::new(|_ev: &mut rs_layout::input::Event| {}));
    holes_a
        .events
        .push(Rc::new(|_ev: &mut rs_layout::input::Event| {}));
    let mut pipe = empty_pipe();
    let ma = pipe.mount_component(tpl_a, Rc::new(holes_a));
    let card_a = ma.root.expect("A root");
    let mut holes_b = HoleSet::default();
    holes_b
        .events
        .push(Rc::new(|_ev: &mut rs_layout::input::Event| {}));
    let mb = pipe.mount_component_at(tpl_b, Rc::new(holes_b), card_a);
    let card_b = mb.root.expect("B root");
    let btn_a = children_of(&pipe, card_a)[0];
    let (outcome, _) = pipe.frame(AVAIL);
    assert_eq!(outcome, FrameOutcome::Drew);

    // Focus A's button (Tab order: first focusable) and hover it.
    pipe.dispatch(InputEvent::KeyDown {
        key: rs_layout::input::Key::Tab,
        shift: false,
    });
    let (bx, by, bw, bh) = pipe.rect_of(btn_a);
    pipe.dispatch(InputEvent::PointerMove {
        x: bx + bw / 2.0,
        y: by + bh / 2.0,
    });
    pipe.frame(AVAIL);
    assert_eq!(pipe.input.borrow().focused(), Some(btn_a), "focused");
    assert_eq!(pipe.input.borrow().hover_target(), Some(btn_a), "hovered");

    // Global reload (empty sheet): scoped A red / B green survive.
    let (rules, w, kf) = parse_stylesheet("", "global.css");
    assert!(w.is_empty(), "{w:?}");
    pipe.reload_styles_with_keyframes(rules, kf);
    pipe.frame(AVAIL);
    let bg_a = pipe.styles().get(&card_a).expect("A styled").background;
    let bg_b = pipe.styles().get(&card_b).expect("B styled").background;
    assert!(
        (bg_a[0] - 1.0).abs() < 0.01,
        "scoped A survives global reload: {bg_a:?}"
    );
    assert!(
        (bg_b[1] - 1.0).abs() < 0.01,
        "scoped B survives global reload: {bg_b:?}"
    );
    assert_eq!(
        pipe.input.borrow().focused(),
        Some(btn_a),
        "focus survives global reload"
    );
    assert_eq!(
        pipe.input.borrow().hover_target(),
        Some(btn_a),
        "hover survives global reload"
    );

    // Scoped reload of A only: A becomes blue, B unchanged,
    // focus/hover still on A's button.
    let w = pipe.reload_scoped(
        "rs-rel-a-test0014",
        ".card{width:200px;height:120px;background:#0000ff}.btn{width:80px;height:32px}",
        "A.css",
    );
    assert!(w.is_empty(), "{w:?}");
    pipe.frame(AVAIL);
    let bg_a = pipe.styles().get(&card_a).expect("A styled").background;
    let bg_b = pipe.styles().get(&card_b).expect("B styled").background;
    assert!((bg_a[2] - 1.0).abs() < 0.01, "A reloaded to blue: {bg_a:?}");
    assert!(
        (bg_b[1] - 1.0).abs() < 0.01,
        "B untouched by A's scoped reload: {bg_b:?}"
    );
    assert_eq!(
        pipe.input.borrow().focused(),
        Some(btn_a),
        "focus survives scoped reload"
    );
    assert_eq!(
        pipe.input.borrow().hover_target(),
        Some(btn_a),
        "hover survives scoped reload"
    );
    drop(ma);
    drop(mb);
}
