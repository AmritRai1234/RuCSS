//! M5 differential test for the persistent Taffy tree (reviewer
//! requirement): a few hundred seeded random mutations (insert,
//! remove, reparent, restyle, text change) applied to a persistent
//! [`LayoutTree`], comparing rects against a fresh `compute_layout`
//! rebuild after *each* step. Any divergence is a bug in the
//! structural patching — a hand-written case would never find these.

use std::collections::HashMap;

use rs_layout::cascade::compute_styles;
use rs_layout::layout::compute_layout;
use rs_layout::node::{NodeArena, NodeId, NodeKind};
use rs_layout::tree::LayoutTree;
use rs_render::text::TextEngine;
use rs_style::parse::parse_stylesheet;

const CSS: &str = "\
.root{display:flex;flex-direction:column;gap:6px;padding:10px;width:300px}\
.row{display:flex;gap:8px}\
.box{width:60px;height:30px;background:#333333}\
.wide{width:120px}\
.hidden{display:none}\
.pad{padding:12px}\
.big{font-size:24px;line-height:1.3}\
";

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

fn initial_arena() -> (NodeArena, NodeId) {
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
    let row1 = a.create(NodeKind::element("div").with_classes(&["row"]), Some(root));
    let _b1 = a.create(NodeKind::element("div").with_classes(&["box"]), Some(row1));
    let _t1 = a.create(NodeKind::Text("hello".to_string()), Some(row1));
    let _b2 = a.create(
        NodeKind::element("div").with_classes(&["box", "wide"]),
        Some(row1),
    );
    let row2 = a.create(
        NodeKind::element("div").with_classes(&["row", "pad"]),
        Some(root),
    );
    let _t2 = a.create(NodeKind::Text("world world world".to_string()), Some(row2));
    let _b3 = a.create(NodeKind::element("div").with_classes(&["box"]), Some(row2));
    let _t3 = a.create(NodeKind::Text("tail".to_string()), Some(root));
    (a, root)
}

fn element_ids(arena: &NodeArena, _root: NodeId) -> Vec<NodeId> {
    arena
        .preorder()
        .into_iter()
        .filter(|id| arena.get(*id).is_some_and(|n| n.kind.is_element()))
        .collect()
}

fn text_ids(arena: &NodeArena) -> Vec<NodeId> {
    arena
        .preorder()
        .into_iter()
        .filter(|id| {
            arena
                .get(*id)
                .is_some_and(|n| matches!(n.kind, NodeKind::Text(_)))
        })
        .collect()
}

fn assert_same(
    live: &HashMap<NodeId, rs_layout::Rect>,
    want: &HashMap<NodeId, rs_layout::Rect>,
    ctx: &str,
) {
    assert_eq!(
        live.len(),
        want.len(),
        "{ctx}: rect count diverged ({} vs {})",
        live.len(),
        want.len()
    );
    for (id, w) in want {
        let g = live
            .get(id)
            .unwrap_or_else(|| panic!("{ctx}: node {id:?} missing"));
        let close = (g.x - w.x).abs() < 0.02
            && (g.y - w.y).abs() < 0.02
            && (g.width - w.width).abs() < 0.02
            && (g.height - w.height).abs() < 0.02;
        assert!(close, "{ctx}: node {id:?} live {g:?} != rebuild {w:?}");
    }
}

#[test]
fn persistent_tree_matches_rebuild_on_initial_tree() {
    let (arena, _root) = initial_arena();
    let (rules, w, _kf) = parse_stylesheet(CSS, "t.css");
    assert!(w.is_empty(), "{w:?}");
    let styles = compute_styles(&arena, &rules);
    let mut tree = LayoutTree::new(&arena, &styles);
    let got = tree.compute(&arena, &styles, &mut TextEngine::new(), (300.0, 600.0));
    let want = compute_layout(&arena, &styles, &mut TextEngine::new(), (300.0, 600.0));
    assert_same(&got.rects, &want.rects, "initial");
}

/// One fuzz run: `seed` drives the mutation sequence; `swap` picks
/// the tree mode. Both modes must match the rebuild reference at
/// every step — and therefore each other (follow-up 2: the swap is
/// the riskiest code in the repo, so it gets run against the full
/// pass in both directions, 20 seeds x 300 steps, here in the
/// default suite).
fn fuzz_run(seed: u64, swap: bool) {
    let (mut arena, root) = initial_arena();
    let (rules, w, _kf) = parse_stylesheet(CSS, "t.css");
    assert!(w.is_empty(), "{w:?}");
    let mut styles = compute_styles(&arena, &rules);
    let mut tree = LayoutTree::new(&arena, &styles);
    tree.set_swap_enabled(swap);
    assert_eq!(tree.swap_enabled(), swap);
    let mut engine_p = TextEngine::new();
    let mut engine_r = TextEngine::new();
    let mut rng = Rng(seed);

    let texts = [
        "alpha",
        "beta gamma delta",
        "x",
        "a longer piece of text that wraps around",
        "RuSS",
        "one two three four five six",
        "",
    ];
    let class_options: &[&[&str]] = &[
        &["box"],
        &["box", "wide"],
        &["wide"],
        &["pad"],
        &["hidden"],
        &["big"],
        &[],
    ];

    for step in 0..300 {
        let elems = element_ids(&arena, root);
        let texts_live = text_ids(&arena);
        let op = rng.below(5);
        let op_desc: String;
        let mut structural = false;
        let mut text_changed: Option<NodeId> = None;

        match op {
            0 => {
                // insert
                let parent = *rng.pick(&elems);
                let kind = if rng.below(2) == 0 {
                    NodeKind::Text(rng.pick(&texts).to_string())
                } else {
                    NodeKind::element("div").with_classes(rng.pick(class_options))
                };
                let id = arena.insert_child(kind, Some(parent), rng.below(4));
                op_desc = format!("insert {id:?} under {parent:?}");
                structural = true;
            }
            1 => {
                // remove (never the root)
                let candidates: Vec<NodeId> = elems.into_iter().filter(|id| *id != root).collect();
                if candidates.is_empty() {
                    continue;
                }
                let victim = *rng.pick(&candidates);
                arena.remove(victim);
                op_desc = format!("remove {victim:?}");
                structural = true;
            }
            2 => {
                // reparent
                let candidates: Vec<NodeId> = arena
                    .preorder()
                    .into_iter()
                    .filter(|id| *id != root)
                    .collect();
                if candidates.is_empty() {
                    continue;
                }
                let node = *rng.pick(&candidates);
                let parents: Vec<NodeId> = element_ids(&arena, root)
                    .into_iter()
                    .filter(|p| !arena.is_ancestor_of(node, *p))
                    .collect();
                if parents.is_empty() {
                    continue;
                }
                let parent = *rng.pick(&parents);
                if arena.reparent(node, parent, rng.below(3)) {
                    op_desc = format!("reparent {node:?} -> {parent:?}");
                    structural = true;
                } else {
                    continue;
                }
            }
            3 => {
                // restyle: change one element's classes
                let el = *rng.pick(&elems);
                let classes = rng.pick(class_options);
                arena.set_classes(el, classes);
                op_desc = format!("restyle {el:?} -> {classes:?}");
            }
            _ => {
                // text change
                if texts_live.is_empty() {
                    continue;
                }
                let t = *rng.pick(&texts_live);
                let new_text = rng.pick(&texts).to_string();
                if arena.set_text(t, new_text.clone()) {
                    op_desc = format!("text {t:?} = {new_text:?}");
                    text_changed = Some(t);
                } else {
                    continue;
                }
            }
        }

        // Recompute reference styles; patch the persistent tree:
        // structural sync (if DOM changed), style diffs, dirty mark.
        let new_styles = compute_styles(&arena, &rules);
        if structural {
            tree.sync_structure(&arena, &new_styles);
        }
        // Style diffs (covers inheritance cascades from restyles).
        for (id, ns) in &new_styles {
            let changed = styles.get(id).is_none_or(|os| os != ns);
            if changed {
                tree.set_style(*id, ns);
            }
        }
        // display flips are structural too.
        let display_flipped = new_styles
            .iter()
            .any(|(id, ns)| styles.get(id).is_some_and(|os| os.display != ns.display));
        if display_flipped {
            tree.sync_structure(&arena, &new_styles);
        }
        if let Some(t) = text_changed {
            tree.mark_dirty(t);
        }
        styles = new_styles;

        let live = tree.compute(&arena, &styles, &mut engine_p, (300.0, 600.0));
        let want = compute_layout(&arena, &styles, &mut engine_r, (300.0, 600.0));
        // Replay context on failure: seed + mode + step + op fully
        // determines the mutation sequence (xorshift Rng).
        let ctx = format!("seed={seed:#x} swap={swap} step={step} ({op_desc})");
        assert_same(&live.rects, &want.rects, &ctx);
        assert!(
            (live.root_size.0 - want.root_size.0).abs() < 0.02
                && (live.root_size.1 - want.root_size.1).abs() < 0.02,
            "{ctx}: root_size live {:?} != rebuild {:?}",
            live.root_size,
            want.root_size
        );
    }
}

#[test]
fn differential_fuzz_persistent_vs_rebuild() {
    // Default seed, both modes — swap divergences (swap=true) and
    // persistent-tree divergences (swap=false) fail independently.
    fuzz_run(0x5eed_1234_9876_5432, true);
    fuzz_run(0x5eed_1234_9876_5432, false);
}

#[test]
fn differential_fuzz_many_seeds_both_modes() {
    // 20 seeds x 300 steps x 2 modes (follow-up 2). Deterministic
    // seeds derived from the base seed so a failure prints the exact
    // replayable (seed, swap) pair in its context string.
    for i in 0..20_u64 {
        let seed = 0x5eed_1234_9876_5432 ^ (i.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        fuzz_run(seed, true);
        fuzz_run(seed, false);
    }
}

#[test]
fn one_text_change_in_big_tree_visits_only_changed_path() {
    // 1 root + 100 rows x (row + text) = 201 nodes. Changing one deep
    // text must visit only its ancestor path, never the other rows.
    let mut arena = NodeArena::new();
    let root = arena.create(NodeKind::element("div").with_classes(&["root"]), None);
    let mut target_text = None;
    for i in 0..100 {
        let row = arena.create(NodeKind::element("div").with_classes(&["row"]), Some(root));
        let t = arena.create(NodeKind::Text(format!("row {i}")), Some(row));
        if i == 57 {
            target_text = Some(t);
        }
    }
    let (rules, w, _kf) = parse_stylesheet(CSS, "t.css");
    assert!(w.is_empty(), "{w:?}");
    let styles = compute_styles(&arena, &rules);
    let mut tree = LayoutTree::new(&arena, &styles);
    let mut engine = TextEngine::new();
    let first = tree.compute(&arena, &styles, &mut engine, (300.0, 600.0));
    assert_eq!(first.rects.len(), 201);
    assert_eq!(first.nodes_visited, 0, "clean tree visits nothing");

    let t = target_text.unwrap();
    assert!(arena.set_text(t, "a completely different label"));
    tree.mark_dirty(t);
    let second = tree.compute(&arena, &styles, &mut engine, (300.0, 600.0));
    // Path: text -> row -> root = 3 nodes. The other 198 are untouched.
    assert_eq!(
        second.nodes_visited, 3,
        "expected root+row+text, got {}",
        second.nodes_visited
    );
    // And the result still matches a rebuild.
    let want = compute_layout(&arena, &styles, &mut TextEngine::new(), (300.0, 600.0));
    assert_same(&second.rects, &want.rects, "after deep text change");
}

#[test]
fn style_change_on_one_node_marks_only_that_path() {
    let (mut arena, root) = initial_arena();
    let (rules, w, _kf) = parse_stylesheet(CSS, "t.css");
    assert!(w.is_empty(), "{w:?}");
    let mut styles = compute_styles(&arena, &rules);
    let mut tree = LayoutTree::new(&arena, &styles);
    let mut engine = TextEngine::new();
    let _ = tree.compute(&arena, &styles, &mut engine, (300.0, 600.0));

    // Widen the first .box: only that node (its parent row and root
    // are ancestors on the dirty path).
    let elems = element_ids(&arena, root);
    let target = elems[2]; // root, row1, box1
    arena.set_classes(target, &["box", "wide"]);
    let new_styles = compute_styles(&arena, &rules);
    for (id, ns) in &new_styles {
        if styles.get(id).is_none_or(|os| os != ns) {
            tree.set_style(*id, ns);
        }
    }
    styles = new_styles;
    let got = tree.compute(&arena, &styles, &mut engine, (300.0, 600.0));
    assert!(
        got.nodes_visited <= 3,
        "style change visited {} nodes (want <= 3: node+ancestors)",
        got.nodes_visited
    );
    let want = compute_layout(&arena, &styles, &mut TextEngine::new(), (300.0, 600.0));
    assert_same(&got.rects, &want.rects, "after style change");
}
