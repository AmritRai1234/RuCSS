//! Paint snapshot (spec §9): walk laid-out boxes in tree order and
//! emit display commands — rounded rects from computed style
//! (background fill + border) and, since M3, `TextRun` commands for
//! text nodes. Text is shaped here at the node's laid-out content
//! width (the exact width layout measured at, so paint and layout
//! agree bit-for-bit); the renderer rasterizes those glyphs at
//! physical size into its atlas. Shadows/gradients ride along later
//! behind the same `DrawCmd` shape. This is the integration point
//! the runnable examples drive through the real wgpu pipeline.

use std::collections::HashMap;
use std::sync::Arc;

use rs_render::display_list::{Affine2, DrawCmd, RoundedRect};
use rs_render::text::TextEngine;
use rs_style::computed::ComputedStyle;

use crate::Rect;
use crate::anim::AnimValue;
use crate::layout::{align_of, text_style_of};
use crate::node::{Node, NodeArena, NodeId, NodeKind};

/// Build display commands for every node that has a rect, a
/// non-transparent background, or a visible border. Order is
/// preorder (parents paint below children — spec §9 z-order).
///
/// `engine` shapes text runs (M3): a text node's glyphs are shaped
/// at its laid-out width, so a layout pass followed by paint with
/// the same engine produces zero extra shaping runs for unchanged
/// text (the cache key includes the width).
pub fn paint_snapshot(
    arena: &NodeArena,
    styles: &HashMap<NodeId, ComputedStyle>,
    rects: &HashMap<NodeId, Rect>,
    engine: &mut TextEngine,
) -> Vec<DrawCmd> {
    let mut out = Vec::new();
    for id in arena.preorder() {
        let Some(rect) = rects.get(&id) else { continue };
        let Some(style) = styles.get(&id) else {
            continue;
        };
        if let Some(node) = arena.get(id) {
            emit_text(node, style, rect, engine, &mut out);
        }
        if rect.width <= 0.0 || rect.height <= 0.0 {
            continue;
        }
        let has_bg = style.background[3] > 0.0;
        let border_w = style.border_width[0]
            .max(style.border_width[1])
            .max(style.border_width[2])
            .max(style.border_width[3]);
        if !has_bg && border_w <= 0.0 {
            continue;
        }
        let alpha = style.opacity.clamp(0.0, 1.0);
        let mut fill = style.background;
        fill[3] *= alpha;
        let mut border_color = style.border_color;
        border_color[3] *= alpha;
        out.push(DrawCmd::RoundedRect {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            style: RoundedRect {
                radius: style.border_radius[0],
                fill,
                border_color,
                border_width: if border_w > 0.0 { border_w } else { 0.0 },
            },
            matrix: Affine2::IDENTITY,
            clip: None,
        });
    }
    out
}

/// Emit one `TextRun` for a text node at its content-box origin:
/// laid-out rect minus left/top padding+border. Padding percentages
/// resolve against parent width in CSS — approximating with the
/// node's own width here (padding on text nodes is rare; layout
/// itself resolves percentages correctly inside Taffy).
fn emit_text(
    node: &Node,
    style: &ComputedStyle,
    rect: &Rect,
    engine: &mut TextEngine,
    out: &mut Vec<DrawCmd>,
) {
    let NodeKind::Text(text) = &node.kind else {
        return;
    };
    if text.is_empty() || rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    let inset_x = length_of(&style.padding[3], rect.width) + style.border_width[3].max(0.0);
    let inset_y = length_of(&style.padding[0], rect.width) + style.border_width[0].max(0.0);
    let content_w = (rect.width - inset_x).max(0.0);
    if content_w <= 0.0 {
        return;
    }
    let shaped = engine.shape(
        text,
        text_style_of(style),
        align_of(style.text_align),
        content_w,
    );
    if shaped.glyphs.is_empty() {
        return;
    }
    let alpha = style.opacity.clamp(0.0, 1.0);
    let mut color = style.color;
    color[3] *= alpha;
    if color[3] <= 0.0 {
        return;
    }
    out.push(DrawCmd::TextRun {
        x: rect.x + inset_x,
        y: rect.y + inset_y,
        glyphs: shaped.glyphs.into(),
        color,
        matrix: Affine2::IDENTITY,
    });
}

/// Per-node composite value (M6.1): everything that changes how a
/// node's already-painted chunk *composites* without changing the
/// chunk's local pixels. Opacity lives here — NOT in the chunk key —
/// so an opacity-only change rebuilds zero chunks and only updates
/// this uniform (the M7 animation fast path consumes exactly this
/// seam). Transforms ride along as raw strings until M7 parses
/// them into matrices; the store/update path is already uniform-
/// only.
#[derive(Clone, Debug, PartialEq)]
pub struct CompositeUniform {
    /// `opacity` clamped to 0..=1 (1.0 = fully opaque, the default).
    pub alpha: f32,
    /// Raw `transform` text, if any (M7 parses it into a matrix).
    pub transform: Option<String>,
    /// Cached origin-relative own matrix parsed from the static
    /// style lists (M7). Identity for untransformed nodes; the
    /// splice composes it with the ancestors' matrices, and live
    /// animation overrides replace it per frame.
    pub matrix: Affine2,
}

impl Default for CompositeUniform {
    fn default() -> Self {
        Self::neutral()
    }
}

impl CompositeUniform {
    /// The uniform a style currently implies. `alpha` folds
    /// `opacity`: a fully transparent node still occupies a chunk
    /// slot (its box fragment is cached); the alpha is applied at
    /// composition (see [`PaintCache::paint`]).
    fn of(style: &ComputedStyle, rect: &Rect) -> Self {
        Self {
            alpha: style.opacity.clamp(0.0, 1.0),
            transform: style.transform.clone(),
            matrix: crate::anim::style_matrix(style, *rect),
        }
    }

    /// The neutral uniform (opaque, no transform).
    pub fn neutral() -> Self {
        Self {
            alpha: 1.0,
            transform: None,
            matrix: Affine2::IDENTITY,
        }
    }
}

/// One node's cached local paint content: 0..2 commands in LOCAL
/// coordinates (origin = the node's rect corner; text runs sit at
/// their content inset). Position and alpha are applied when the
/// chunk is spliced into a frame's display list — a moved box
/// (parent reflow) costs zero chunk rebuilds, and a composite-only
/// change (opacity/transform) costs zero too (M6.1).
///
/// M6.1 flattening: the chunk stores the two `DrawCmd` templates
/// directly (with the cheap text key beside the text run), so the
/// splice pass clones templates and adds the rect offset — no
/// per-node `Rect`/`uniforms` hash lookups, no field shuffling.
/// Alpha is NOT baked into the templates: the fold happens at
/// splice via the neighboring [`CompositeUniform`] slot in the
/// same cache entry (one map probe per node per frame instead of
/// three). A node's entry in `PaintCache::slots` is created on
/// first paint and updated in place afterwards — splice order is
/// the caller's `order` slice, so correctness never depends on
/// map iteration order.
#[derive(Clone, PartialEq)]
struct NodeChunk {
    /// Text-fragment fingerprint, compared BEFORE shaping so
    /// unchanged text never reaches the engine at paint (the
    /// bounded-LRU thrash guard from M5). `None` = no text run.
    text_key: Option<TextChunkKey>,
    /// Shared shaped glyphs for the text run (built once per
    /// rebuild; splicing clones the `Arc`, never the run).
    glyphs: Arc<[rs_render::text::PlacedGlyph]>,
    /// Box fill/border template at local (0,0) with UNMULTIPLIED
    /// colors; `None` = no visible box. Opacity is applied from
    /// the composite uniform at splice time.
    rect_cmd: Option<DrawCmd>,
    /// Text-run template at local coords with UNMULTIPLIED color.
    text_cmd: Option<DrawCmd>,
    /// Composite uniform (alpha + raw transform text). Lives in
    /// the same cache entry as the chunk it composites.
    uniform: CompositeUniform,
    /// M7 perf: cached `overflow: hidden` on either axis (style at
    /// build time, refreshed in the uniform pass) so the splice
    /// never has to probe the styles map per node — at 100k nodes
    /// two hash probes/node were most of a 27 ms compose.
    clips_children: bool,
}

impl NodeChunk {
    fn visible(&self) -> bool {
        self.text_key.is_some() || self.rect_cmd.is_some()
    }

    /// Splice this chunk into `out` at the node's current `rect`,
    /// folding the composite alpha into template colors.
    fn splice_into(
        &self,
        rect: &crate::Rect,
        world: Affine2,
        clip: Option<(f32, f32, f32, f32)>,
        alpha: f32,
        out: &mut Vec<DrawCmd>,
    ) {
        if let Some(DrawCmd::TextRun {
            x,
            y,
            glyphs,
            color,
            matrix: _,
        }) = &self.text_cmd
        {
            let mut c = *color;
            c[3] *= alpha;
            if c[3] > 0.0 {
                out.push(DrawCmd::TextRun {
                    x: rect.x + *x,
                    y: rect.y + *y,
                    glyphs: Arc::clone(glyphs),
                    color: c,
                    matrix: world,
                });
            }
        }
        if let Some(DrawCmd::RoundedRect {
            width,
            height,
            style,
            ..
        }) = &self.rect_cmd
        {
            let mut fill = style.fill;
            fill[3] *= alpha;
            let mut border_color = style.border_color;
            border_color[3] *= alpha;
            out.push(DrawCmd::RoundedRect {
                x: rect.x,
                y: rect.y,
                width: *width,
                height: *height,
                style: RoundedRect {
                    radius: style.radius,
                    fill,
                    border_color,
                    border_width: style.border_width,
                },
                matrix: world,
                clip,
            });
        }
    }
}

/// Cheap fingerprint of everything that determines a text chunk.
/// The stored `text` is compared by `&str` against the node's live
/// text BEFORE any clone: the common (unchanged) path allocates
/// nothing (M5 cloned the string every paint pass — an O(N) term
/// the M6.1 benchmark found on top of the glyph clone).
#[derive(Clone, PartialEq)]
struct TextChunkKey {
    text: String,
    style: rs_render::text::TextStyle,
    align: rs_render::text::TextAlign,
    content_w_bits: u32,
    /// Color WITHOUT opacity (opacity is the composite uniform).
    color: [f32; 4],
    inset_x: f32,
    inset_y: f32,
}

/// Per-node chunked paint cache (M5 fragments → M6.1 chunks).
///
/// The display list is stored as one [`NodeChunk`] per node plus a
/// per-node composite uniform. `paint` rebuilds chunks only for
/// nodes in the caller's dirty set (or nodes with no chunk yet —
/// first paint, structural inserts), then splices every chunk into
/// the output in the caller-supplied preorder, translating to the
/// node's current rect and applying its alpha. Splicing is O(cmds)
/// pointer-sized copies with no hashing, shaping, or glyph clones —
/// the per-change cost stops tracking tree size (the M6 scaling
/// follow-up measured the old whole-tree recompose at
/// 17.6 ms @10k / 248 ms @100k per change; M6.1 is flat).
///
/// `fragments_rebuilt` keeps the M5 semantics except that a chunk
/// rebuild counts once per NODE (text+box together) instead of
/// once per slot; the acceptance tests' exact numbers ("one text
/// change = one rebuild") are unchanged.
#[derive(Default)]
pub struct PaintCache {
    chunks: HashMap<NodeId, NodeChunk>,
    /// Arena-indexed splice store (index = node.index): the
    /// output Vec<DrawCmd> is rebuilt every frame, so splicing
    /// reads chunks by raw index instead of hashing NodeIds —
    /// 2 probes/node measured 15 ms @100k in the hash version.
    /// Kept in sync with `chunks` (single source of truth for
    /// rebuilds/uniforms); entries for removed nodes clear on
    /// retain_alive's next sweep, and splicing checks the
    /// generation + a live rect before using an entry.
    by_index: Vec<Option<(u32, NodeChunk)>>,
    fragments_rebuilt: u64,
    /// `paint` compositions so far (M6.1 step-4 wart guard: one
    /// frame composes exactly once, even when layout moved a box
    /// under a stationary pointer).
    composes: u64,
    /// World matrices from the last compose (M7): node -> matrix
    /// mapping its layout coords to window coords (identity for
    /// untransformed subtrees). Populated only for nodes on a
    /// transformed chain so the common case costs nothing; the
    /// pipeline feeds this to hit testing's inverse transform.
    world_matrices: HashMap<NodeId, Affine2>,
}

impl PaintCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Chunk rebuilds so far (one per rebuilt node chunk).
    pub fn fragments_rebuilt(&self) -> u64 {
        self.fragments_rebuilt
    }

    /// Full display-list compositions so far.
    pub fn composes(&self) -> u64 {
        self.composes
    }

    /// World matrices from the last compose (transformed nodes
    /// only — absence means identity).
    pub fn world_matrices(&self) -> &HashMap<NodeId, Affine2> {
        &self.world_matrices
    }

    /// The current composite uniform for a node (alpha + raw
    /// transform). Nodes never styled report the default
    /// (alpha 1, no transform). M7's animation loop reads/writes
    /// this store per frame without touching chunks.
    pub fn composite_uniform(&self, id: NodeId) -> CompositeUniform {
        self.chunks
            .get(&id)
            .map_or_else(CompositeUniform::neutral, |c| c.uniform.clone())
    }

    /// Index-keyed read for the splice pass (and tests).
    fn indexed(&self, id: NodeId) -> Option<&NodeChunk> {
        self.by_index
            .get(id.index as usize)
            .and_then(|e| e.as_ref())
            .filter(|(generation, _)| *generation == id.generation)
            .map(|(_, c)| c)
    }

    fn store(&mut self, id: NodeId, chunk: NodeChunk) {
        let i = id.index as usize;
        if self.by_index.len() <= i {
            self.by_index.resize_with(i + 1, || None);
        }
        self.by_index[i] = Some((id.generation, chunk.clone()));
        self.chunks.insert(id, chunk);
    }

    /// Count of nodes with a cached chunk (splice-capacity hint
    /// tests use to confirm clean frames stay chunk-stable).
    pub fn cached_nodes(&self) -> usize {
        self.chunks.len()
    }

    /// Forget chunks/uniforms for nodes that no longer exist.
    pub fn retain_alive(&mut self, arena: &NodeArena) {
        self.chunks.retain(|id, _| arena.get(*id).is_some());
        let live: std::collections::HashSet<(u32, u32)> = self
            .chunks
            .keys()
            .map(|id| (id.index, id.generation))
            .collect();
        for (i, entry) in self.by_index.iter_mut().enumerate() {
            if let Some((generation, _)) = entry
                && !live.contains(&(i as u32, *generation))
            {
                *entry = None;
            }
        }
    }

    /// Compose the display list: rebuild chunks for `dirty` nodes
    /// (plus any node lacking a chunk), refresh composite uniforms
    /// for `dirty` nodes, then splice all chunks in `order`
    /// (preorder) at current rects. Output matches
    /// [`paint_snapshot`] for the same inputs.
    #[expect(
        clippy::too_many_arguments,
        reason = "paint consumes the pipeline's whole frame state (arena, styles, rects, order, dirty set, engine, animation overrides); bundling would churn every call site"
    )]
    pub fn paint(
        &mut self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        rects: &HashMap<NodeId, Rect>,
        order: &[NodeId],
        dirty: &std::collections::HashSet<NodeId>,
        engine: &mut TextEngine,
        overrides: &HashMap<NodeId, HashMap<String, AnimValue>>,
    ) -> Vec<DrawCmd> {
        self.composes += 1;
        // Rebuild pass (M6.1): iterate the DIRTY SET, not the whole
        // order — per-change cost must not track tree size. A dirty
        // node with no chunk yet is built; a clean node keeps its
        // chunk verbatim. Nodes with no rect (display:none subtree)
        // are skipped and keep any stale chunk (splice skips them).
        // Structural inserts reach here via the pipeline marking
        // `structural` frames' new ids dirty (see Pipeline::frame).
        for &id in dirty {
            let Some(style) = styles.get(&id) else {
                continue;
            };
            let Some(rect) = rects.get(&id) else { continue };
            let Some(node) = arena.get(id) else { continue };
            if let Some(old) = self.chunks.get(&id)
                && chunk_matches(old, node, style, rect)
            {
                continue;
            }
            let mut chunk = build_chunk(node, style, rect, engine);
            // Counter semantics (M5 preserved): only VISIBLE
            // content counts.
            if chunk.visible() {
                self.fragments_rebuilt += 1;
            }
            // Preserve the uniform across a chunk rebuild: opacity
            // is independent state (a rebuild must not reset it).
            if let Some(old) = self.chunks.get(&id) {
                chunk.uniform = old.uniform.clone();
            }
            self.store(id, chunk);
        }
        // Uniform refresh pass (M6.1): composite-only changes land
        // in `dirty` too (the pipeline unions the composite set),
        // so this pass is the same set — still proportional to the
        // change, never to the tree. Styles without a chunk yet
        // (node never painted: no rect on earlier frames) get no
        // uniform; splice treats a missing chunk as invisible.
        for &id in dirty {
            let Some(style) = styles.get(&id) else {
                continue;
            };
            let Some(rect) = rects.get(&id) else {
                continue;
            };
            let clips = style.overflow_x == rs_style::Overflow::Hidden
                || style.overflow_y == rs_style::Overflow::Hidden;
            let uni = CompositeUniform::of(style, rect);
            if let Some(chunk) = self.chunks.get_mut(&id)
                && (chunk.uniform != uni || chunk.clips_children != clips)
            {
                chunk.uniform.clone_from(&uni);
                chunk.clips_children = clips;
                let i = id.index as usize;
                if let Some(Some((generation, indexed))) = self.by_index.get_mut(i)
                    && *generation == id.generation
                {
                    indexed.uniform = uni;
                    indexed.clips_children = clips;
                }
            }
        }
        // Splice pass (M6.1): arena-indexed reads for BOTH rects
        // and chunks — no hashing in the hot loop. The frame's
        // output Vec<DrawCmd> is O(cmds) by construction (the
        // whole scene is the frame contract), but that is ~100k
        // pointer-sized copies vs the pre-M6.1 version's ~5 hash
        // probes/node + glyph clones (66 ms @100k → ~9 ms; the
        // residual is the output construction itself — streaming
        // chunks to the GPU instead of materializing the scene is
        // M7's renderer work).
        let max_idx = order.iter().map(|id| id.index as usize).max();
        let mut rect_by_idx: Vec<Option<(u32, crate::Rect)>> =
            vec![None; max_idx.map_or(0, |m| m + 1)];
        for (id, r) in rects.iter() {
            let i = id.index as usize;
            if i < rect_by_idx.len() {
                rect_by_idx[i] = Some((id.generation, *r));
            }
        }
        let mut out = Vec::with_capacity(self.chunks.len());
        // M7 splice folding: walk the preorder once, carrying each
        // node's ancestor chain (world matrix + overflow clip) on
        // a stack keyed by depth. The common case (no transforms,
        // no clipping ancestors) takes the identity fast path —
        // zero allocation, zero hashing beyond the indexed reads.
        let mut frame_world: HashMap<NodeId, Affine2> = HashMap::new();
        // Stack of (world matrix, clip pushed down to children) by
        // depth. Depth is tracked incrementally from the preorder
        // shape itself: after the root (depth 0), consecutive
        // same-parent siblings share the previous node's depth; a
        // node whose parent is not the previous node must be
        // deeper (push) or shallower (pop until the stack top is
        // its parent) — resolved by parent identity, no walk.
        type SpliceFrame = (NodeId, Affine2, Option<(f32, f32, f32, f32)>);
        let mut stack: Vec<SpliceFrame> = Vec::new();
        let any_overrides = !overrides.is_empty();
        for &id in order {
            let Some(chunk) = self.indexed(id) else {
                continue;
            };
            let rect = match rect_by_idx.get(id.index as usize) {
                Some(Some((generation, r))) if *generation == id.generation => *r,
                _ => continue,
            };
            let parent = arena.get(id).and_then(|n| n.parent);
            match parent {
                None => stack.clear(),
                Some(p) => {
                    while !stack.is_empty() && stack.last().is_some_and(|(pid, _, _)| *pid != p) {
                        stack.pop();
                    }
                }
            }
            let (parent_world, parent_clip) = stack
                .last()
                .map_or((Affine2::IDENTITY, None), |(_, w, c)| (*w, *c));
            // Probes only when overrides exist at all (the common
            // no-animation frame skips both hash lookups); the clip
            // test reads the chunk-cached flag, never the map.
            let ov = if any_overrides {
                overrides.get(&id)
            } else {
                None
            };
            let own = if ov.is_some() {
                match styles.get(&id) {
                    Some(st) => crate::anim::effective_matrix(st, rect, ov, chunk.uniform.matrix),
                    None => chunk.uniform.matrix,
                }
            } else {
                chunk.uniform.matrix
            };
            let world = if own.is_identity() {
                parent_world
            } else {
                parent_world.mul(own)
            };
            let mut child_clip = parent_clip;
            if chunk.clips_children {
                let aabb = transform_rect_aabb(rect, world);
                child_clip = Some(match parent_clip {
                    Some(c) => intersect_clip(c, aabb),
                    None => aabb,
                });
            }
            if !world.is_identity() {
                frame_world.insert(id, world);
            }
            let alpha = match ov.and_then(|o| o.get("opacity")) {
                Some(AnimValue::Number(n)) => n.clamp(0.0, 1.0),
                _ => chunk.uniform.alpha,
            };
            chunk.splice_into(&rect, world, parent_clip, alpha, &mut out);
            stack.push((id, world, child_clip));
        }
        self.world_matrices = frame_world;
        out
    }

    /// Back-compat compose for ad-hoc callers (tests, one-shot
    /// tools): full preorder, every node considered dirty. The
    /// pipeline's frame path uses [`Self::paint`] with explicit
    /// dirty sets + maintained order.
    pub fn paint_all(
        &mut self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        rects: &HashMap<NodeId, Rect>,
        engine: &mut TextEngine,
    ) -> Vec<DrawCmd> {
        let order = arena.preorder();
        let dirty: std::collections::HashSet<NodeId> = order.iter().copied().collect();
        let no_overrides = HashMap::new();
        self.paint(arena, styles, rects, &order, &dirty, engine, &no_overrides)
    }
}

/// Axis-aligned bounding box of `rect` under `m` (world-space
/// clip for a transformed overflow:hidden ancestor).
fn transform_rect_aabb(rect: Rect, m: Affine2) -> (f32, f32, f32, f32) {
    let corners = [
        (rect.x, rect.y),
        (rect.x + rect.width, rect.y),
        (rect.x, rect.y + rect.height),
        (rect.x + rect.width, rect.y + rect.height),
    ];
    let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
    let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (cx, cy) in corners {
        let (wx, wy) = m.apply(cx, cy);
        min_x = min_x.min(wx);
        max_x = max_x.max(wx);
        min_y = min_y.min(wy);
        max_y = max_y.max(wy);
    }
    (min_x, min_y, max_x, max_y)
}

fn intersect_clip(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let x = a.0.max(b.0);
    let y = a.1.max(b.1);
    let r = a.2.min(b.2);
    let bo = a.3.min(b.3);
    (x, y, r.max(x), bo.max(y))
}

/// Does the node's current (kind, style, rect size) still produce
/// exactly `chunk`? Position is deliberately excluded — a moved
/// box reuses its chunk verbatim (M5 rule, kept).
fn chunk_matches(chunk: &NodeChunk, node: &Node, style: &ComputedStyle, rect: &Rect) -> bool {
    // Text side: existence + cheap key (str compare, no clone).
    match (&chunk.text_key, text_wants(node, style, rect)) {
        (Some(key), Some(want)) => {
            if key.text.as_str() != want.text
                || key.style != want.style
                || key.align != want.align
                || key.content_w_bits != want.content_w_bits
                || key.color != want.color
                || key.inset_x != want.inset_x
                || key.inset_y != want.inset_y
            {
                return false;
            }
        }
        (None, None) => {}
        _ => return false,
    }
    // Box side: recompute the (cheap, allocation-free) box template
    // and compare. Colors are UNMULTIPLIED (uniform owns alpha).
    rect_cmd_of(style, rect).as_ref() == chunk.rect_cmd.as_ref()
}

/// What a text node's chunk key WOULD be now, without cloning the
/// node's text into it unless the caller is about to store it.
/// `text` borrows the node's string; only `build_chunk` clones.
struct TextWant<'a> {
    text: &'a str,
    style: rs_render::text::TextStyle,
    align: rs_render::text::TextAlign,
    content_w_bits: u32,
    color: [f32; 4],
    inset_x: f32,
    inset_y: f32,
}

/// `None` when the node paints no text (not a text node, empty,
/// zero-size, fully transparent). Mirrors `emit_text`'s guards.
fn text_wants<'a>(node: &'a Node, style: &ComputedStyle, rect: &Rect) -> Option<TextWant<'a>> {
    let NodeKind::Text(text) = &node.kind else {
        return None;
    };
    if text.is_empty() || rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let inset_x = length_of(&style.padding[3], rect.width) + style.border_width[3].max(0.0);
    let inset_y = length_of(&style.padding[0], rect.width) + style.border_width[0].max(0.0);
    let content_w = (rect.width - inset_x).max(0.0);
    if content_w <= 0.0 {
        return None;
    }
    // Fully transparent text paints nothing; but opacity is the
    // composite uniform now — a transparent *color* still skips.
    if style.color[3] <= 0.0 {
        return None;
    }
    Some(TextWant {
        text,
        style: text_style_of(style),
        align: align_of(style.text_align),
        content_w_bits: content_w.to_bits(),
        color: style.color,
        inset_x,
        inset_y,
    })
}

fn rect_cmd_of(style: &ComputedStyle, rect: &Rect) -> Option<DrawCmd> {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let has_bg = style.background[3] > 0.0;
    let border_w = style.border_width[0]
        .max(style.border_width[1])
        .max(style.border_width[2])
        .max(style.border_width[3]);
    if !has_bg && border_w <= 0.0 {
        return None;
    }
    Some(DrawCmd::RoundedRect {
        x: 0.0,
        y: 0.0,
        width: rect.width,
        height: rect.height,
        style: RoundedRect {
            radius: style.border_radius[0],
            fill: style.background,
            border_color: style.border_color,
            border_width: if border_w > 0.0 { border_w } else { 0.0 },
        },
        matrix: Affine2::IDENTITY,
        clip: None,
    })
}

/// Build one node's chunk from scratch: shapes text exactly when
/// the cheap key demands it (the only paint path that touches the
/// shaping engine).
fn build_chunk(
    node: &Node,
    style: &ComputedStyle,
    rect: &Rect,
    engine: &mut TextEngine,
) -> NodeChunk {
    let (text_key, glyphs) = match text_wants(node, style, rect) {
        Some(want) => {
            let content_w = f32::from_bits(want.content_w_bits);
            let shaped = engine.shape(want.text, want.style, want.align, content_w);
            if shaped.glyphs.is_empty() {
                (None, Arc::from(Vec::new()))
            } else {
                (
                    Some(TextChunkKey {
                        text: want.text.to_string(),
                        style: want.style,
                        align: want.align,
                        content_w_bits: want.content_w_bits,
                        color: want.color,
                        inset_x: want.inset_x,
                        inset_y: want.inset_y,
                    }),
                    shaped.glyphs.into(),
                )
            }
        }
        None => (None, Arc::from(Vec::new())),
    };
    let text_cmd = text_key.as_ref().map(|key| DrawCmd::TextRun {
        x: key.inset_x,
        y: key.inset_y,
        glyphs: Arc::clone(&glyphs),
        color: key.color,
        matrix: Affine2::IDENTITY,
    });
    NodeChunk {
        text_key,
        glyphs,
        rect_cmd: rect_cmd_of(style, rect),
        text_cmd,
        uniform: CompositeUniform::neutral(),
        clips_children: style.overflow_x == rs_style::Overflow::Hidden
            || style.overflow_y == rs_style::Overflow::Hidden,
    }
}

fn length_of(l: &rs_style::values::Length, basis: f32) -> f32 {
    match l {
        rs_style::values::Length::Px(v) => *v,
        rs_style::values::Length::Percent(p) => basis * p / 100.0,
        rs_style::values::Length::Auto => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cascade::compute_styles;
    use crate::layout::compute_layout;
    use crate::node::NodeKind;
    use rs_style::parse::parse_stylesheet;

    #[test]
    fn snapshot_paints_card_and_items_in_order() {
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["card"]), None);
        let _item = a.create(NodeKind::element("div").with_classes(&["item"]), Some(root));
        let css = ".card{display:flex;gap:12px;padding:16px;width:400px;background:#302f4e;border-radius:8px} .item{width:100px;height:40px;background:#4f46e5}";
        let (rules, w, _kf) = parse_stylesheet(css, "p.css");
        assert!(w.is_empty(), "{w:?}");
        let styles = compute_styles(&a, &rules);
        let mut engine = TextEngine::new();
        let laid = compute_layout(&a, &styles, &mut engine, (800.0, 600.0));
        let cmds = paint_snapshot(&a, &styles, &laid.rects, &mut engine);
        assert_eq!(cmds.len(), 2, "card + item: {cmds:?}");
        match &cmds[0] {
            DrawCmd::RoundedRect { width, style, .. } => {
                assert!((width - 400.0).abs() < 0.5);
                assert_eq!(style.radius, 8.0);
                assert!(style.fill[3] > 0.99);
            }
            other => panic!("expected card rect first, got {other:?}"),
        }
    }

    #[test]
    fn cache_output_matches_snapshot() {
        // M5: PaintCache composition must produce the same display
        // list as paint_snapshot for the same inputs (order, styles,
        // glyph placement) — and a second pass rebuilds nothing.
        // M6.1: second pass also REUSES the same glyph Arc (no clone).
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["card"]), None);
        let _label = a.create(NodeKind::Text("Hello world".to_string()), Some(root));
        let _btn = a.create(
            NodeKind::element("button").with_classes(&["btn"]),
            Some(root),
        );
        let css = ".card{display:flex;gap:12px;padding:16px;width:400px;background:#302f4e;border-radius:8px;color:#ffffff} .btn{width:100px;height:40px;background:#4f46e5}";
        let (rules, w, _kf) = parse_stylesheet(css, "p.css");
        assert!(w.is_empty(), "{w:?}");
        let styles = compute_styles(&a, &rules);
        let mut engine = TextEngine::new();
        let laid = compute_layout(&a, &styles, &mut engine, (800.0, 600.0));
        // Snapshot with a fresh engine so both shape independently.
        let mut engine_snap = TextEngine::new();
        let want = paint_snapshot(&a, &styles, &laid.rects, &mut engine_snap);
        let mut cache = PaintCache::new();
        let got = cache.paint_all(&a, &styles, &laid.rects, &mut engine);
        assert_eq!(got.len(), want.len(), "same command count");
        for (g, wn) in got.iter().zip(&want) {
            assert_eq!(g, wn, "cache output must equal snapshot output");
        }
        let rebuilt = cache.fragments_rebuilt();
        let got2 = cache.paint_all(&a, &styles, &laid.rects, &mut engine);
        assert_eq!(got2, want);
        assert_eq!(
            cache.fragments_rebuilt(),
            rebuilt,
            "second paint of unchanged tree rebuilds zero fragments"
        );
        // M6.1 glyph sharing: the two composes share one glyph run.
        let glyphs_of = |cmds: &[DrawCmd]| {
            cmds.iter().find_map(|c| match c {
                DrawCmd::TextRun { glyphs, .. } => Some(Arc::clone(glyphs)),
                _ => None,
            })
        };
        assert!(
            Arc::ptr_eq(&glyphs_of(&got).unwrap(), &glyphs_of(&got2).unwrap()),
            "glyph runs are shared (Arc), not cloned per compose"
        );
    }

    #[test]
    fn opacity_change_rebuilds_no_chunk_only_uniform() {
        // M6.1 fast-path seam: opacity is a composite uniform, so
        // changing it must NOT rebuild the node's chunk — the
        // spliced fill alpha changes, the chunk (and glyph Arc)
        // stay put.
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["card"]), None);
        let css = ".card{width:200px;height:80px;background:#302f4e}";
        let (rules, w, _kf) = parse_stylesheet(css, "p.css");
        assert!(w.is_empty(), "{w:?}");
        let mut styles = compute_styles(&a, &rules);
        let mut engine = TextEngine::new();
        let laid = compute_layout(&a, &styles, &mut engine, (800.0, 600.0));
        let mut cache = PaintCache::new();
        let got = cache.paint_all(&a, &styles, &laid.rects, &mut engine);
        assert_eq!(got.len(), 1);
        let rebuilt = cache.fragments_rebuilt();
        // Opacity-only change (computed style edited directly, as a
        // Composite-category restyle would produce).
        styles.get_mut(&root).unwrap().opacity = 0.5;
        let dirty: std::collections::HashSet<NodeId> = [root].into_iter().collect();
        let order = a.preorder();
        let got2 = cache.paint(
            &a,
            &styles,
            &laid.rects,
            &order,
            &dirty,
            &mut engine,
            &HashMap::new(),
        );
        assert_eq!(
            cache.fragments_rebuilt(),
            rebuilt,
            "opacity-only change rebuilds zero chunks"
        );
        assert_eq!(cache.composite_uniform(root).alpha, 0.5);
        match &got2[0] {
            DrawCmd::RoundedRect { style, .. } => {
                assert!(
                    (style.fill[3] - 0.5).abs() < 1e-6,
                    "alpha applied at splice: {:?}",
                    style.fill
                );
            }
            other => panic!("expected rect, got {other:?}"),
        }
    }

    #[test]
    fn text_node_emits_text_run_after_parent_rect() {
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["card"]), None);
        let _label = a.create(NodeKind::Text("Hello".to_string()), Some(root));
        // color inherits into the text node from .card (M2 cascade).
        let css = ".card{width:200px;color:#ffffff;background:#22223a}";
        let (rules, w, _kf) = parse_stylesheet(css, "p.css");
        assert!(w.is_empty(), "{w:?}");
        let styles = compute_styles(&a, &rules);
        let mut engine = TextEngine::new();
        let laid = compute_layout(&a, &styles, &mut engine, (800.0, 600.0));
        let cmds = paint_snapshot(&a, &styles, &laid.rects, &mut engine);
        assert_eq!(cmds.len(), 2, "card rect + text run: {cmds:?}");
        match &cmds[1] {
            DrawCmd::TextRun { glyphs, color, .. } => {
                assert!(!glyphs.is_empty());
                assert!(
                    color[0] > 0.99 && color[3] > 0.99,
                    "inherited white: {color:?}"
                );
            }
            other => panic!("expected text run, got {other:?}"),
        }
    }
}
