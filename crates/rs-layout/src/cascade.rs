//! Cascade (spec §8): per node, collect declarations from every
//! matching rule, order by (important, specificity, source order),
//! then apply inheritance and `var()` resolution.
//!
//! Matching/specificity come from `parcel_selectors` (see
//! `selector_match.rs`); this module owns the *ordering* rules and
//! the inherited-property set, which are RuSS policy, not parser
//! policy:
//!
//! - **Inherited:** `color`, all `font-*`, `line-height`,
//!   `letter-spacing`, `text-align`, and every custom property
//!   (`--*`). Everything else resets to its initial value per node.
//! - **`!important`** beats normal declarations regardless of
//!   specificity (spec §8 says "no !important v1" for *authoring*;
//!   the parser still records it, and the cascade honors it rather
//!   than crashing — cheapest correct-ish behavior, revisit if the
//!   authoring rule ever relaxes).
//! - **`var()`** is resolved after the cascade, against the node's
//!   own (inherited + cascaded) custom properties. An unresolvable
//!   `var()` makes that declaration `unset`-like: the inherited or
//!   initial value stands.

use std::collections::HashMap;

use rs_style::computed::ComputedStyle;
use rs_style::parse::{StyleRuleOwned, resolve_vars};

use crate::node::{NodeArena, NodeId};
use crate::selector_match::matches_selector_list;

/// Properties that inherit (plus every `--custom` property).
fn is_inherited(name: &str) -> bool {
    name.starts_with("--")
        || matches!(
            name,
            "color"
                | "font-family"
                | "font-size"
                | "font-style"
                | "font-weight"
                | "line-height"
                | "letter-spacing"
                | "text-align"
        )
}

/// Compute the style of exactly one node (M6 interaction restyle).
///
/// This is NOT a cheap subset of [`compute_styles`]: it runs the
/// same per-node cascade — matching, inheritance from the parent's
/// *current* style in `inherited_from`, `var()` resolution — for the
/// one node, which also reads the arena for selector matching
/// (descendant/sibling combinators look at ancestors/siblings; the
/// arena is borrowed read-only and the caller reloads styles after
/// mutating interaction flags). The per-node body is shared with
/// `compute_styles` so the two paths cannot drift.
pub fn compute_style_one(
    arena: &NodeArena,
    rules: &[StyleRuleOwned],
    id: NodeId,
    inherited_from: Option<&ComputedStyle>,
) -> ComputedStyle {
    compute_node_style(arena, rules, id, inherited_from)
}

/// Compute styles for every element in the arena (preorder, so a
/// parent's computed style is ready when a child inherits from it).
/// Text nodes get their parent's inherited subset (they carry no
/// selectors of their own) — paint/text at M3 reads style from here.
pub fn compute_styles(
    arena: &NodeArena,
    rules: &[StyleRuleOwned],
) -> HashMap<NodeId, ComputedStyle> {
    let mut out: HashMap<NodeId, ComputedStyle> = HashMap::new();
    for id in arena.preorder() {
        let parent_style = arena
            .get(id)
            .and_then(|n| n.parent)
            .and_then(|p| out.get(&p))
            .cloned();
        let style = compute_node_style(arena, rules, id, parent_style.as_ref());
        out.insert(id, style);
    }
    out
}

/// Per-node cascade body shared by `compute_styles` (whole tree) and
/// `compute_style_one` (one node, M6 interaction restyle): inherit
/// from `parent_style`, gather matching declarations ordered by
/// (important, specificity, rule order, declaration index), apply
/// custom properties first, then regular declarations with `var()`.
fn compute_node_style(
    arena: &NodeArena,
    rules: &[StyleRuleOwned],
    id: NodeId,
    parent_style: Option<&ComputedStyle>,
) -> ComputedStyle {
    let node = match arena.get(id) {
        Some(n) => n,
        None => return ComputedStyle::default(),
    };
    let base = match parent_style {
        Some(p) => inherit(p),
        None => ComputedStyle::default(),
    };
    // 1. Gather matching declarations with cascade keys.
    //    key = (important, specificity, rule_order, decl_index)
    type CascadeKey = (bool, u32, u32, u32);
    let mut matched: Vec<(CascadeKey, String, String)> = Vec::new();
    if node.kind.is_element() {
        for rule in rules {
            if !matches_selector_list(arena, id, &rule.selectors) {
                continue;
            }
            let specificity = selector_list_specificity(&rule.selectors);
            for (i, d) in rule.declarations.iter().enumerate() {
                matched.push((
                    (d.important, specificity, rule.order, i as u32),
                    d.name.clone(),
                    d.value.clone(),
                ));
            }
        }
    }
    matched.sort_by_key(|a| a.0);
    // 2. Custom properties first (they feed var()): apply cascaded
    //    `--*` onto the inherited set.
    let mut style = base;
    for (_, name, value) in matched.iter().filter(|(_, n, _)| n.starts_with("--")) {
        style.custom_properties.insert(name.clone(), value.clone());
    }
    // 3. Regular declarations in cascade order. var() resolves
    //    against the step-2 custom map; failures skip the
    //    declaration (unset semantics).
    let custom_snapshot = style.custom_properties.clone();
    for (_, name, value) in matched.iter().filter(|(_, n, _)| !n.starts_with("--")) {
        if let Some(resolved) = resolve_vars(value, &custom_snapshot) {
            style.apply_declaration(name, &resolved);
        }
    }
    style
}

/// The inherited subset of `parent`, as a fresh starting style:
/// start from initial values, then copy inherited properties over.
fn inherit(parent: &ComputedStyle) -> ComputedStyle {
    let s = ComputedStyle {
        color: parent.color,
        font_family: parent.font_family.clone(),
        font_size: parent.font_size,
        font_weight: parent.font_weight,
        line_height: parent.line_height,
        letter_spacing: parent.letter_spacing,
        text_align: parent.text_align,
        // M6: cursor and pointer-events inherit in CSS.
        cursor: parent.cursor,
        pointer_events: parent.pointer_events,
        custom_properties: parent.custom_properties.clone(),
        ..ComputedStyle::default()
    };
    let _ = is_inherited; // documentation hook; fields above are the set.
    s
}

/// Specificity of a (split) rule's selector. Since m2.1 every rule
/// carries exactly one selector, so this is the specificity of the
/// selector that actually matched — the pre-m2.1 list-max
/// approximation (`.a, #b` lending `.a` id specificity) is gone.
pub fn selector_list_specificity(list: &lightningcss::selector::SelectorList<'static>) -> u32 {
    debug_assert!(
        list.0.len() <= 1,
        "selector lists must be split at parse time (m2.1)"
    );
    list.0.iter().map(|s| s.specificity()).max().unwrap_or(0)
}

/// Names of properties that are layout-affecting (dirty propagation,
/// spec §6): used by callers deciding `mark_layout_dirty`.
pub fn is_layout_property(name: &str) -> bool {
    !matches!(
        name,
        "background"
            | "background-color"
            | "color"
            | "border-color"
            | "box-shadow"
            | "opacity"
            | "transform"
            | "scale"
            | "translate"
            | "rotate"
            | "transition"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "line-height"
            | "letter-spacing"
            | "text-align"
            // M6: hit-test / stacking inputs — not layout properties.
            | "cursor"
            | "pointer-events"
            | "z-index"
    ) && !name.starts_with("--")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::NodeKind;
    use rs_style::parse::parse_stylesheet;

    fn arena_with(css_classes: &[&str]) -> (NodeArena, NodeId) {
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
        let mut last = root;
        for c in css_classes {
            last = a.create(NodeKind::element("div").with_classes(&[c]), Some(root));
        }
        (a, last)
    }

    fn style_of(arena: &NodeArena, css: &str, target: NodeId) -> ComputedStyle {
        let (rules, warnings, _kf) = parse_stylesheet(css, "test.css");
        assert!(warnings.is_empty(), "warnings: {warnings:?}");
        compute_styles(arena, &rules)
            .remove(&target)
            .expect("style computed")
    }

    #[test]
    fn specificity_id_beats_class_beats_type() {
        let mut a = NodeArena::new();
        let el = a.create(
            NodeKind::element("div").with_id("x").with_classes(&["c"]),
            None,
        );
        let s = style_of(
            &a,
            "div { width: 10px; } .c { width: 20px; } #x { width: 30px; }",
            el,
        );
        assert_eq!(s.width, rs_style::values::Length::Px(30.0));
        // Class beats type even when type comes later.
        let s = style_of(&a, ".c { width: 20px; } div { width: 10px; }", el);
        assert_eq!(s.width, rs_style::values::Length::Px(20.0));
    }

    #[test]
    fn source_order_breaks_specificity_ties() {
        let (a, el) = arena_with(&["c"]);
        let s = style_of(&a, ".c { width: 11px; } .c { width: 22px; }", el);
        assert_eq!(s.width, rs_style::values::Length::Px(22.0));
    }

    #[test]
    fn inheritance_color_and_font_but_not_width() {
        let (a, el) = arena_with(&["kid"]);
        let s = style_of(
            &a,
            ".root { color: rgb(10, 20, 30); font-size: 22px; width: 300px; }",
            el,
        );
        assert_eq!(s.font_size, 22.0);
        // Exact: the child must carry the parent's computed (linear) color.
        let parent = style_of(
            &a,
            ".root { color: rgb(10, 20, 30); font-size: 22px; width: 300px; }",
            a.root().unwrap(),
        );
        assert_eq!(s.color, parent.color, "color inherited exactly");
        assert_eq!(s.font_weight, parent.font_weight);
        // width does not inherit.
        assert_eq!(s.width, rs_style::values::Length::Auto);
    }

    #[test]
    fn var_resolution_and_fallback() {
        let (a, el) = arena_with(&["kid"]);
        let s = style_of(
            &a,
            ".root { --brand: rgb(1, 2, 3); } .kid { color: var(--brand); width: var(--missing, 42px); }",
            el,
        );
        assert!(
            s.color[2] > 0.0 && s.color[0] < 0.01,
            "var color resolved: {:?}",
            s.color
        );
        assert_eq!(s.width, rs_style::values::Length::Px(42.0));
    }

    #[test]
    fn unresolved_var_is_unset_not_crash() {
        let (a, el) = arena_with(&["kid"]);
        let s = style_of(&a, ".kid { width: var(--nope); }", el);
        assert_eq!(s.width, rs_style::values::Length::Auto);
    }

    #[test]
    fn descendant_and_child_combinators() {
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
        let mid = a.create(NodeKind::element("div"), Some(root));
        let leaf = a.create(NodeKind::element("span").with_classes(&["leaf"]), Some(mid));
        let s = style_of(&a, ".root .leaf { width: 5px; }", leaf);
        assert_eq!(s.width, rs_style::values::Length::Px(5.0));
        // Child combinator must NOT skip a generation.
        let s = style_of(&a, ".root > .leaf { width: 9px; }", leaf);
        assert_eq!(s.width, rs_style::values::Length::Auto);
        let s = style_of(&a, ".root > div { width: 7px; }", mid);
        assert_eq!(s.width, rs_style::values::Length::Px(7.0));
    }

    #[test]
    fn hover_pseudo_uses_interaction_state() {
        let mut a = NodeArena::new();
        let el = a.create(NodeKind::element("button").with_classes(&["b"]), None);
        let css = ".b:hover { width: 33px; }";
        let s = style_of(&a, css, el);
        assert_eq!(s.width, rs_style::values::Length::Auto);
        a.get_mut(el).unwrap().interaction.hovered = true;
        let s = style_of(&a, css, el);
        assert_eq!(s.width, rs_style::values::Length::Px(33.0));
    }

    #[test]
    fn not_selector_specificity_and_match() {
        let (a, el) = arena_with(&["kid"]);
        let s = style_of(&a, "div:not(.other) { width: 17px; }", el);
        assert_eq!(s.width, rs_style::values::Length::Px(17.0));
        let s = style_of(&a, "div:not(.kid) { width: 17px; }", el);
        assert_eq!(s.width, rs_style::values::Length::Auto);
    }

    #[test]
    fn first_and_last_child() {
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div"), None);
        let first = a.create(NodeKind::element("span"), Some(root));
        let _mid = a.create(NodeKind::element("span"), Some(root));
        let last = a.create(NodeKind::element("span"), Some(root));
        let css = "span:first-child { width: 1px; } span:last-child { width: 3px; }";
        assert_eq!(
            style_of(&a, css, first).width,
            rs_style::values::Length::Px(1.0)
        );
        assert_eq!(
            style_of(&a, css, last).width,
            rs_style::values::Length::Px(3.0)
        );
    }

    #[test]
    fn custom_properties_inherit_to_grandchildren() {
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["r"]), None);
        let mid = a.create(NodeKind::element("div"), Some(root));
        let leaf = a.create(NodeKind::element("div").with_classes(&["l"]), Some(mid));
        let s = style_of(&a, ".r { --gap: 8px; } .l { width: var(--gap); }", leaf);
        assert_eq!(s.width, rs_style::values::Length::Px(8.0));
        assert!(s.custom_properties.contains_key("--gap"));
    }

    #[test]
    fn grouped_selector_uses_matching_selector_specificity() {
        // m2.1 regression test (reviewer): `.a, #b` matched via `.a`
        // carries CLASS specificity, so a later single-class rule
        // wins on source order. The old list-max approximation gave
        // the group id specificity and wrongly kept red.
        let mut a = NodeArena::new();
        let el = a.create(NodeKind::element("div").with_classes(&["a"]), None);
        let s = style_of(&a, ".a, #b { width: 10px; } .a { width: 99px; }", el);
        assert_eq!(s.width, rs_style::values::Length::Px(99.0));
        // Reversed order: the later group rule (still class
        // specificity via `.a`) wins the tie.
        let s = style_of(&a, ".a { width: 99px; } .a, #b { width: 10px; }", el);
        assert_eq!(s.width, rs_style::values::Length::Px(10.0));
        // Matched via the id selector, id specificity applies and
        // beats a later class rule.
        let el2 = a.create(
            NodeKind::element("div").with_id("b").with_classes(&["a"]),
            Some(el),
        );
        let s = style_of(&a, ".a, #b { width: 10px; } .a { width: 99px; }", el2);
        assert_eq!(s.width, rs_style::values::Length::Px(10.0));
    }
}
