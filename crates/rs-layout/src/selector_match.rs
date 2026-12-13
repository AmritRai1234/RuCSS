//! `parcel_selectors::Element` adapter over the [`NodeArena`].
//!
//! Why this lives in `rs-layout`: selector matching needs the node
//! tree, and `rs-layout` already depends on `rs-style` (not the
//! reverse) — putting `Element` here avoids a dependency cycle.
//! `rs-style` owns parsing + cascade *data*; the matcher that needs
//! arena access lives with the arena. Specificity, combinators and
//! pseudo-class handling all come from `parcel_selectors` (the crate
//! lightningcss parses selectors with — Servo `selectors` lineage);
//! this file only answers "what is this node's tag/id/classes/
//! parent/sibling/interaction state".
//!
//! `OpaqueElement::new` has a *safe signature* upstream (the unsafe
//! transmute is inside `parcel_selectors`); it is only ever compared
//! by equality during a match pass and never dereferenced, so a
//! borrowed stack copy is a sound token here. No `unsafe` in RuSS
//! code — workspace `unsafe_code = "forbid"` holds (verified M2,
//! 2026-12-13; the earlier module-doc warning was wrong about the
//! signature and has been corrected).

// lightningcss's `Selectors` impl type is private upstream
// (`mod private`), so it cannot be named. Standard workaround: write
// the `Element` impl and matcher generically over `Impl`, bounded by
// the equalities lightningcss's public `SelectorList<'i>` alias
// provides. Matching then happens at the concrete (private) type via
// inference at the call site in `matches_selector_list` below.

use lightningcss::selector::PseudoClass;
use parcel_selectors::context::MatchingContext;

use crate::node::{NodeArena, NodeId};

/// Borrowed view of one node during a matching pass. `Clone` is cheap
/// (a reborrow) and `opaque()` needs a stable address — `&NodeId`
/// inside the arena vec gives one for the pass's duration.
#[derive(Clone, Copy, Debug)]
pub struct ElemRef<'a, Impl> {
    pub arena: &'a NodeArena,
    pub id: NodeId,
    _impl: std::marker::PhantomData<fn(Impl)>,
}

impl<'a, Impl> ElemRef<'a, Impl> {
    pub fn new(arena: &'a NodeArena, id: NodeId) -> Self {
        Self {
            arena,
            id,
            _impl: std::marker::PhantomData,
        }
    }
    fn node(&self) -> Option<&crate::node::Node> {
        self.arena.get(self.id)
    }
    fn sibling(&self, next: bool) -> Option<Self> {
        let parent = self.node()?.parent?;
        let pnode = self.arena.get(parent)?;
        let pos = pnode.children.iter().position(|c| *c == self.id)?;
        let sibs = &pnode.children;
        let mut i = if next { pos + 1 } else { pos.checked_sub(1)? };
        while i < sibs.len() && i <= sibs.len() {
            let cand = sibs[i];
            if self.arena.get(cand).is_some_and(|n| n.kind.is_element()) {
                return Some(ElemRef::new(self.arena, cand));
            }
            if next {
                i += 1;
            } else {
                if i == 0 {
                    break;
                }
                i -= 1;
            }
            if i >= sibs.len() {
                break;
            }
        }
        None
    }
}

impl<'i, Impl> parcel_selectors::Element<'i> for ElemRef<'_, Impl>
where
    Impl: parcel_selectors::parser::SelectorImpl<
            'i,
            NonTSPseudoClass = lightningcss::selector::PseudoClass<'i>,
            PseudoElement = lightningcss::selector::PseudoElement<'i>,
            Identifier = lightningcss::values::ident::Ident<'i>,
            LocalName = lightningcss::values::ident::Ident<'i>,
            AttrValue = lightningcss::values::string::CSSString<'i>,
            NamespaceUrl = lightningcss::values::string::CowArcStr<'i>,
            BorrowedLocalName = lightningcss::values::ident::Ident<'i>,
            BorrowedNamespaceUrl = lightningcss::values::string::CowArcStr<'i>,
        >,
{
    type Impl = Impl;

    fn opaque(&self) -> parcel_selectors::OpaqueElement {
        // `OpaqueElement::new` is a safe-signature fn upstream (the
        // unsafe transmute is inside parcel_selectors). It only
        // compares tokens by equality during a match pass and never
        // dereferences them — a borrowed stack copy is a sound token.
        parcel_selectors::OpaqueElement::new(self)
    }

    fn parent_element(&self) -> Option<Self> {
        let p = self.node()?.parent?;
        self.arena
            .get(p)
            .filter(|n| n.kind.is_element())
            .map(|_| ElemRef::new(self.arena, p))
    }

    fn parent_node_is_shadow_root(&self) -> bool {
        false
    }
    fn containing_shadow_host(&self) -> Option<Self> {
        None
    }
    fn is_pseudo_element(&self) -> bool {
        false
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.sibling(false)
    }
    fn next_sibling_element(&self) -> Option<Self> {
        self.sibling(true)
    }

    fn is_html_element_in_html_document(&self) -> bool {
        true
    }

    fn has_local_name(
        &self,
        local_name: &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::BorrowedLocalName,
    ) -> bool {
        self.node()
            .and_then(|n| n.kind.tag())
            .is_some_and(|t| t.eq_ignore_ascii_case(local_name.as_ref()))
    }

    fn has_namespace(
        &self,
        _ns: &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::BorrowedNamespaceUrl,
    ) -> bool {
        true // RuSS has one (empty/HTML) namespace.
    }

    fn is_same_type(&self, other: &Self) -> bool {
        match (
            self.node().and_then(|n| n.kind.tag()),
            other.node().and_then(|n| n.kind.tag()),
        ) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => false,
        }
    }

    fn attr_matches(
        &self,
        _ns: &parcel_selectors::attr::NamespaceConstraint<
            &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::NamespaceUrl,
        >,
        local_name: &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::LocalName,
        operation: &parcel_selectors::attr::AttrSelectorOperation<
            &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::AttrValue,
        >,
    ) -> bool {
        let node = match self.node() {
            Some(n) => n,
            None => return false,
        };
        let value: Option<String> = match local_name.as_ref() {
            "id" => node.kind.id().map(str::to_string),
            "class" => {
                let cs = node.kind.classes();
                if cs.is_empty() {
                    None
                } else {
                    Some(cs.join(" "))
                }
            }
            other => node.attr(other).map(str::to_string),
        };
        match (value, operation) {
            (Some(v), op) => op.eval_str(&v),
            _ => false,
        }
    }

    fn match_non_ts_pseudo_class<F>(
        &self,
        pc: &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::NonTSPseudoClass,
        _context: &mut parcel_selectors::context::MatchingContext<'_, 'i, Impl>,
        _flags_setter: &mut F,
    ) -> bool
    where
        F: FnMut(&Self, parcel_selectors::matching::ElementSelectorFlags),
    {
        let node = match self.node() {
            Some(n) => n,
            None => return false,
        };
        match pc {
            PseudoClass::Hover => node.interaction.hovered,
            PseudoClass::Active => node.interaction.active,
            PseudoClass::Focus => node.interaction.focused,
            PseudoClass::FocusVisible => node.interaction.focused && node.interaction.focus_visible,
            PseudoClass::FocusWithin => {
                node.interaction.focused
                    || self.arena.preorder().iter().any(|id| {
                        *id != self.id
                            && ancestor_of(self.arena, *id, self.id)
                            && self.arena.get(*id).is_some_and(|n| n.interaction.focused)
                    })
            }
            PseudoClass::Disabled => node.interaction.disabled,
            PseudoClass::Enabled => !node.interaction.disabled,
            // :root/:empty/:first-child/:last-child/:nth-child/:not()
            // are Component-level in parcel_selectors and handled by
            // the matcher itself via parent/sibling traversal above.
            _ => false,
        }
    }

    fn match_pseudo_element(
        &self,
        _pe: &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::PseudoElement,
        _context: &mut parcel_selectors::context::MatchingContext<'_, 'i, Impl>,
    ) -> bool {
        false // ::before/::after are not generated at M2.
    }

    fn is_link(&self) -> bool {
        false
    }
    fn is_html_slot_element(&self) -> bool {
        false
    }

    fn has_id(
        &self,
        id: &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::Identifier,
        _case_sensitivity: parcel_selectors::attr::CaseSensitivity,
    ) -> bool {
        self.node()
            .and_then(|n| n.kind.id())
            .is_some_and(|own| own == id.as_ref())
    }

    fn has_class(
        &self,
        name: &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::Identifier,
        _case_sensitivity: parcel_selectors::attr::CaseSensitivity,
    ) -> bool {
        self.node()
            .is_some_and(|n| n.kind.classes().iter().any(|c| c == name.as_ref()))
    }

    fn imported_part(
        &self,
        _name: &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::Identifier,
    ) -> Option<<Impl as parcel_selectors::parser::SelectorImpl<'i>>::Identifier> {
        None
    }

    fn is_part(
        &self,
        _name: &<Impl as parcel_selectors::parser::SelectorImpl<'i>>::Identifier,
    ) -> bool {
        false
    }
    fn is_empty(&self) -> bool {
        self.node().is_some_and(|n| n.children.is_empty())
    }
    fn is_root(&self) -> bool {
        self.node().and_then(|n| n.parent).is_none()
    }
    fn ignores_nth_child_selectors(&self) -> bool {
        false
    }
}

fn ancestor_of(arena: &NodeArena, mut cur: NodeId, target: NodeId) -> bool {
    loop {
        if cur == target {
            return true;
        }
        match arena.get(cur).and_then(|n| n.parent) {
            Some(p) => cur = p,
            None => return false,
        }
    }
}

/// Does `selector_list` match node `id`? Text nodes never match.
pub fn matches_selector_list(
    arena: &NodeArena,
    id: NodeId,
    selectors: &lightningcss::selector::SelectorList<'static>,
) -> bool {
    if !arena.get(id).is_some_and(|n| n.kind.is_element()) {
        return false;
    }
    let elem: ElemRef<'_, _> = ElemRef::new(arena, id);
    let mut ctx = MatchingContext::new(
        parcel_selectors::context::MatchingMode::Normal,
        None,
        None,
        parcel_selectors::context::QuirksMode::NoQuirks,
    );
    parcel_selectors::matching::matches_selector_list(selectors, &elem, &mut ctx)
}

/// Borrow the arena-node view used by [`matches_selector_list`]
/// (keeps the type name reachable for callers/tests).
pub type ArenaElement<'a, Impl> = ElemRef<'a, Impl>;
