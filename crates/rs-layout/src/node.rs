//! RuSS node tree (built by hand at M2; `component!` builds it at M8).
//!
//! Design contract for M8 (recorded here so M2 does not paint M8 into a
//! corner — spec §12 M2 instruction):
//!
//! - **Stable ids.** `NodeId` is an arena index + generation, never reused
//!   within a tree's lifetime (a bumped generation after invalidation
//!   makes stale ids fail loudly instead of aliasing a new node).
//! - **Static vs dynamic split.** `NodeKind::Element { tag, classes, id }`
//!   and `NodeKind::Text(String)` are the *template* — what the macro
//!   emits once. Dynamic content (text holes, `if`/`for` bodies) arrives
//!   at M5/M8 as mutations of `text`/children, and interaction state
//!   already lives in `Node::interaction` from day one, separate from
//!   identity, so M6 does not restructure this type.
//! - **Per-node dirty flags.** [`DirtyFlags`] lives on each node; layout
//!   reads `layout` to decide Taffy `mark_dirty`, paint reads `paint`,
//!   composite reads `composite` (spec §6 pipeline table).

use rs_style::DirtyFlags;

/// Stable node identifier: arena index + generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId {
    pub index: u32,
    pub generation: u32,
}

impl NodeId {
    pub const fn new(index: u32, generation: u32) -> Self {
        Self { index, generation }
    }
}

/// What a node *is* (its static template identity).
#[derive(Clone, Debug, PartialEq)]
pub enum NodeKind {
    /// An element: tag name (`div`, `button`, …), optional HTML-style id,
    /// and class list. Tags match CSS type selectors.
    Element {
        tag: String,
        id: Option<String>,
        classes: Vec<String>,
    },
    /// A text leaf. `String` is the current literal content; reactive
    /// holes rewrite it at M5/M8.
    Text(String),
}

impl NodeKind {
    pub fn element(tag: impl Into<String>) -> Self {
        NodeKind::Element {
            tag: tag.into(),
            id: None,
            classes: Vec::new(),
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        if let NodeKind::Element { id: slot, .. } = &mut self {
            *slot = Some(id.into());
        }
        self
    }

    pub fn with_classes(mut self, classes: &[&str]) -> Self {
        if let NodeKind::Element { classes: slot, .. } = &mut self {
            slot.clear();
            slot.extend(classes.iter().map(|c| c.to_string()));
        }
        self
    }

    pub fn with_class(mut self, class: impl Into<String>) -> Self {
        if let NodeKind::Element { classes, .. } = &mut self {
            classes.push(class.into());
        }
        self
    }

    /// Tag name for type selectors (`None` for text — type selectors
    /// never match text nodes, per CSS).
    pub fn tag(&self) -> Option<&str> {
        match self {
            NodeKind::Element { tag, .. } => Some(tag.as_str()),
            NodeKind::Text(_) => None,
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            NodeKind::Element { id, .. } => id.as_deref(),
            NodeKind::Text(_) => None,
        }
    }

    pub fn classes(&self) -> &[String] {
        match self {
            NodeKind::Element { classes, .. } => classes.as_slice(),
            NodeKind::Text(_) => &[],
        }
    }

    pub fn is_element(&self) -> bool {
        matches!(self, NodeKind::Element { .. })
    }
}

/// Interaction state (spec §10): per-node signals from M6; plain fields
/// until then, already separated from identity so M6 is additive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InteractionState {
    pub hovered: bool,
    pub active: bool,
    pub focused: bool,
    pub disabled: bool,
}

/// One node in the arena.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub kind: NodeKind,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub interaction: InteractionState,
    /// Presentation-affecting attribute named `disabled` for `:disabled`
    /// matching lives in `interaction.disabled`; `attrs` holds generic
    /// HTML-style attributes consulted by attribute selectors.
    pub attrs: Vec<(String, String)>,
    /// Per-node dirty flags (spec §6). Cleared by the pipeline stage
    /// that consumes them; `layout` flags also drive Taffy dirty marks.
    pub dirty: DirtyFlags,
    generation: u32,
}

impl Node {
    pub fn new(kind: NodeKind) -> Self {
        Self {
            kind,
            parent: None,
            children: Vec::new(),
            interaction: InteractionState::default(),
            attrs: Vec::new(),
            dirty: DirtyFlags::clean(),
            generation: 0,
        }
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// Mark this subtree's node layout-dirty (and paint-dirty, since a
    /// moved box repaints). Propagation to ancestors is the caller's or
    /// pipeline's job by walking `parent` — kept explicit, not hidden.
    pub fn mark_layout_dirty(&mut self) {
        self.dirty.layout = true;
        self.dirty.paint = true;
    }

    pub fn mark_paint_dirty(&mut self) {
        self.dirty.paint = true;
    }

    pub fn mark_composite_dirty(&mut self) {
        self.dirty.composite = true;
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = DirtyFlags::clean();
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn set_attr(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        if let Some((_, v)) = self.attrs.iter_mut().find(|(n, _)| *n == name) {
            *v = value.into();
        } else {
            self.attrs.push((name, value.into()));
        }
    }
}

/// Arena of nodes. Owns every [`Node`]; all access is by [`NodeId`].
#[derive(Debug)]
pub struct NodeArena {
    nodes: Vec<Option<Node>>,
    generations: Vec<u32>,
    root: Option<NodeId>,
}

impl NodeArena {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            generations: Vec::new(),
            root: None,
        }
    }

    /// Allocate a node under `parent` (or as root when `None` and no
    /// root exists yet). Returns its stable id.
    pub fn create(&mut self, kind: NodeKind, parent: Option<NodeId>) -> NodeId {
        let index = self.nodes.len() as u32;
        let generation = 0u32;
        self.nodes.push(Some(Node::new(kind)));
        self.generations.push(generation);
        let id = NodeId::new(index, generation);
        if let Some(p) = parent {
            if let Some(Some(parent_node)) = self.nodes.get_mut(p.index as usize) {
                parent_node.children.push(id);
            }
        } else if self.root.is_none() {
            self.root = Some(id);
        }
        if let Some(Some(node)) = self.nodes.get_mut(index as usize) {
            node.parent = parent;
        }
        id
    }

    /// Resolve a (possibly stale) id. `None` if the slot is empty or the
    /// generation mismatches.
    pub fn get(&self, id: NodeId) -> Option<&Node> {
        let slot = self.nodes.get(id.index as usize)?;
        let current_gen = self.generations.get(id.index as usize)?;
        if *current_gen != id.generation {
            return None;
        }
        slot.as_ref()
    }

    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        let slot = self.nodes.get_mut(id.index as usize)?;
        let current_gen = *self.generations.get(id.index as usize)?;
        if current_gen != id.generation {
            return None;
        }
        slot.as_mut()
    }

    pub fn root(&self) -> Option<NodeId> {
        self.root
    }

    pub fn len(&self) -> usize {
        self.nodes.iter().filter(|n| n.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Depth-first pre-order walk (parent before children) — the order
    /// style resolution and layout consume.
    pub fn preorder(&self) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.root.into_iter().collect();
        while let Some(id) = stack.pop() {
            out.push(id);
            if let Some(node) = self.get(id) {
                for &child in node.children.iter().rev() {
                    stack.push(child);
                }
            }
        }
        out
    }

    /// Element-only children of `id` (text nodes are not elements).
    pub fn element_children(&self, id: NodeId) -> Vec<NodeId> {
        match self.get(id) {
            Some(node) => node
                .children
                .iter()
                .copied()
                .filter(|c| self.get(*c).is_some_and(|n| n.kind.is_element()))
                .collect(),
            None => Vec::new(),
        }
    }

    /// Detach `id` from its parent and invalidate its id by bumping the
    /// generation. Children are detached with it (orphaned ids resolve
    /// to `None` through their own generation bump when removed).
    pub fn remove(&mut self, id: NodeId) {
        if let Some(parent) = self.get(id).and_then(|n| n.parent)
            && let Some(pnode) = self.get_mut(parent)
        {
            pnode.children.retain(|c| *c != id);
        }
        if self.root == Some(id) {
            self.root = None;
        }
        // Detach descendants first so no dangling parent links remain.
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            if let Some(node) = self.get(cur) {
                let kids = node.children.clone();
                stack.extend(kids);
            }
            if let Some(slot) = self.nodes.get_mut(cur.index as usize) {
                *slot = None;
            }
            if let Some(slot_gen) = self.generations.get_mut(cur.index as usize) {
                *slot_gen = slot_gen.wrapping_add(1);
            }
        }
    }
}

impl Default for NodeArena {
    fn default() -> Self {
        Self::new()
    }
}
