//! Text shaping + glyph atlas (spec §9, M3).
//!
//! The default font is **Inter** (Regular/Medium/Bold statics from the
//! official Inter 4.1 release, SIL OFL 1.1 — see
//! `assets/fonts/OFL-LICENSE.txt`), embedded with `include_bytes!` and
//! loaded into a cosmic-text `FontSystem` containing *only* those
//! faces (built via a hand-made fontdb `Database` — cosmic-text
//! 0.19's `new_with_fonts` also loads system fonts, which we avoid).
//! System fonts are deliberately not consulted: they differ by
//! machine and would make every text measurement — and every test
//! asserting one — flaky. System fallback can layer on later without
//! changing this API.
//!
//! Shaping results are cached per `(text, font size, weight,
//! line-height, letter-spacing, align, available width)` key in a
//! **bounded LRU** (default 8192 entries \u2014 a live drag-resize mints a
//! near-per-pixel-width entry, and nothing may grow without bound).
//! The per-engine `shaping_runs` counter (M3.1: moved off the
//! process-global instrumentation statics so tests are parallel-safe
//! and each app instance has its own numbers) increments only on a
//! cache miss, so tests can prove an unchanged text node is not
//! reshaped. Invalidation is narrow by construction: the key *is* the
//! set of things that can change a shape. Width changes (resize
//! reflow) reshape; identical re-measure does not.
//!
//! Rasterization also goes through cosmic-text's public API
//! (`CacheKey` + `SwashCache::get_image`). Glyphs are rasterized at
//! **physical** pixel size (`font_size * scale_factor`) — rasterizing
//! at logical size and scaling up on the GPU is exactly what makes
//! text blurry on HiDPI displays. The atlas is an `R8Unorm` texture
//! (one channel, alpha coverage); per-glyph tint comes from the
//! vertex color, so one atlas entry serves every text color.

use std::collections::HashMap;
use std::num::NonZeroUsize;

use cosmic_text::{
    Align, Attrs, Buffer, CacheKey, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap,
};

/// Embedded Inter statics (OFL, see `assets/fonts/OFL-LICENSE.txt`).
pub const FONT_INTER_REGULAR: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
pub const FONT_INTER_MEDIUM: &[u8] = include_bytes!("../assets/fonts/Inter-Medium.ttf");
pub const FONT_INTER_BOLD: &[u8] = include_bytes!("../assets/fonts/Inter-Bold.ttf");

/// CSS font properties that influence shaping (logical px).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub font_size: f32,
    /// CSS numeric weight (100..=900); mapped to the nearest bundled
    /// face (400 Regular, 500–699 Medium, 700+ Bold).
    pub font_weight: u16,
    /// Absolute line height in logical px (already resolved from the
    /// CSS multiplier by the caller).
    pub line_height: f32,
    pub letter_spacing: f32,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_size: 16.0,
            font_weight: 400,
            line_height: 19.2,
            letter_spacing: 0.0,
        }
    }
}

/// Horizontal alignment of wrapped lines within the text box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum TextAlign {
    #[default]
    Start,
    Center,
    End,
    Left,
    Right,
}

impl TextAlign {
    fn cosmic(self) -> Align {
        match self {
            TextAlign::Start | TextAlign::Left => Align::Left,
            TextAlign::Center => Align::Center,
            TextAlign::End | TextAlign::Right => Align::Right,
        }
    }
}

/// One laid-out glyph in logical px, relative to its text box origin
/// (top-left). `x`/`y` are the glyph's *visual* origin (baseline
/// pen position); the atlas bitmap placement is derived from the
/// rasterizer's placement at draw-compile time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedGlyph {
    /// cosmic-text cache key components, kept verbatim so the atlas
    /// can rasterize at any scale without re-shaping.
    pub font_id: cosmic_text::fontdb::ID,
    pub glyph_id: u16,
    pub font_weight: u16,
    /// Logical font size the glyph was shaped at.
    pub font_size: f32,
    /// Pen x offset within the line (logical px).
    pub x: f32,
    /// Baseline y offset within the text box (logical px).
    pub y: f32,
}

/// A shaped text block: visual lines of glyphs plus the logical box
/// it occupies (width = widest line, height = line count ×
/// line-height). This is what both Taffy measurement and paint
/// consume.
#[derive(Clone, Debug, PartialEq)]
pub struct ShapedText {
    pub width: f32,
    pub height: f32,
    /// Number of visual (wrapped) lines.
    pub lines: usize,
    /// Per-line glyph runs, in paint order (top to bottom).
    pub glyphs: Vec<PlacedGlyph>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ShapeKey {
    text: String,
    font_size_bits: u32,
    font_weight: u16,
    line_height_bits: u32,
    letter_spacing_bits: u32,
    align: TextAlign,
    /// Available width; `f32::INFINITY` for unconstrained measure
    /// (binarized to a sentinel so the key stays hashable/comparable).
    width_bits: u32,
}

/// Default shaping-cache bound (entries). Raised 512 -> 8192 in
/// M8.1: the keyed-`for` acceptance (append one row to 1,000
/// reshapes only that row; reversing reshapes zero) needs every
/// live row's shape resident — at 512 the LRU evicted roughly half
/// the rows between frames and the append re-shaped ~1,000
/// untouched texts, which is exactly the cost keyed diffing exists
/// to avoid. The bound still caps a pathological resize drag,
/// which mints near-per-pixel-width entries only for *visible*
/// texts (and single-line shapes now replay across offers, see
/// `offer_replay_hit`, so most drag widths never mint at all).
pub const DEFAULT_SHAPE_CACHE_CAPACITY: usize = 8192;

/// Index key for the wider-offer replay (M8.2 follow-up): the
/// text/style/align part of [`ShapeKey`], without the width. The
/// replay lookup is a hash probe here (plus at most the handful
/// of widths ever shaped for that one text) instead of a scan
/// over the cache — the M8.1 `WIDER_OFFER_SCAN_LIMIT` scan still
/// touched up to 1,024 entries per shape call, which explained
/// most of the leftover 1k/10k bench regression (see decisions).
#[derive(Clone, PartialEq, Eq, Hash)]
struct ReplayKey {
    text: String,
    font_size_bits: u32,
    font_weight: u16,
    line_height_bits: u32,
    letter_spacing_bits: u32,
    align: TextAlign,
}

impl ReplayKey {
    fn of(text: &str, style: TextStyle, align: TextAlign) -> Self {
        Self {
            text: text.to_string(),
            font_size_bits: style.font_size.to_bits(),
            font_weight: style.font_weight,
            line_height_bits: style.line_height.to_bits(),
            letter_spacing_bits: style.letter_spacing.to_bits(),
            align,
        }
    }
}

/// Shaping + rasterization engine. Owns the `FontSystem` (created
/// once; cosmic-text docs warn it is expensive) and the shape cache.
pub struct TextEngine {
    font_system: FontSystem,
    cache: lru::LruCache<ShapeKey, ShapedText>,
    /// (text, style, align) → width-bits of every shape cached
    /// for it. Kept in sync with `cache` on every put/evict so
    /// the wider-offer replay never scans. Entries may be stale
    /// for an evicted shape; the replay probe revalidates against
    /// `cache` and prunes misses.
    replay_index: HashMap<ReplayKey, Vec<u32>>,
    /// Per-instance shaping counter (M3.1): cache misses only.
    shaping_runs: u64,
}

impl TextEngine {
    /// Engine with only the bundled Inter faces (no system fonts)
    /// and the default shaping-cache bound.
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_SHAPE_CACHE_CAPACITY)
    }

    /// Engine with an explicit shaping-cache bound (0 = unbounded,
    /// diagnostics only; production uses the bounded default).
    pub fn with_capacity(capacity: usize) -> Self {
        // NOTE: FontSystem::new_with_fonts also calls load_system_fonts()
        // in cosmic-text 0.19, which would make shaping machine-dependent.
        // Build the database from ONLY the bundled Inter faces instead.
        let mut db = cosmic_text::fontdb::Database::new();
        for bytes in [FONT_INTER_REGULAR, FONT_INTER_MEDIUM, FONT_INTER_BOLD] {
            db.load_font_data(bytes.to_vec());
        }
        let font_system = FontSystem::new_with_locale_and_db("en-US".to_string(), db);
        let cache = match NonZeroUsize::new(capacity.max(1)) {
            Some(cap) => lru::LruCache::new(cap),
            None => lru::LruCache::new(NonZeroUsize::MIN),
        };
        Self {
            font_system,
            cache,
            replay_index: HashMap::new(),
            shaping_runs: 0,
        }
    }

    /// Shaping runs performed by *this* engine (cache misses only).
    /// Per-instance (M3.1): tests need no serialization mutex, and M5
    /// can assert "this app reshaped nothing" directly.
    pub fn shaping_runs(&self) -> u64 {
        self.shaping_runs
    }

    /// Number of cached shapes (diagnostics/tests).
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// Shape `text` at `style`, wrapping to `available_width`
    /// (`f32::INFINITY` = no wrap). Cache hits return a clone without
    /// incrementing this engine's `shaping_runs`.
    pub fn shape(
        &mut self,
        text: &str,
        style: TextStyle,
        align: TextAlign,
        available_width: f32,
    ) -> ShapedText {
        let width_key = if available_width.is_finite() {
            available_width.to_bits()
        } else {
            u32::MAX
        };
        let key = ShapeKey {
            text: text.to_string(),
            font_size_bits: style.font_size.to_bits(),
            font_weight: style.font_weight,
            line_height_bits: style.line_height.to_bits(),
            letter_spacing_bits: style.letter_spacing.to_bits(),
            align,
            width_bits: width_key,
        };
        if let Some(hit) = self.cache.get(&key) {
            return hit.clone();
        }
        // Wider-offer replay (M8.1): a shape produced at a wider
        // (or infinite) available width is byte-identical at any
        // narrower offer that still fits it (no wrap boundary was
        // crossed). Without this, a structural layout frame that
        // offers texts a different width mode re-shapes every
        // untouched text — the M8.1 keyed-`for` append test
        // counts exactly this. The replayed width is clamped to
        // the offer, mirroring `shape_uncached`'s clamp.
        if available_width.is_finite()
            && let Some(hit) = self.wider_offer_hit(text, style, align, available_width)
        {
            return hit;
        }
        self.shaping_runs += 1;
        let shaped = self.shape_uncached(text, style, align, available_width);
        self.cache_put(key, shaped.clone());
        shaped
    }

    /// Insert into the LRU and index the width for replay. When
    /// the put evicts the LRU entry, drop that width from the
    /// replay index so the index stays a faithful (small) image
    /// of the cache rather than accreting stale widths forever.
    fn cache_put(&mut self, key: ShapeKey, shaped: ShapedText) {
        let replay = ReplayKey {
            text: key.text.clone(),
            font_size_bits: key.font_size_bits,
            font_weight: key.font_weight,
            line_height_bits: key.line_height_bits,
            letter_spacing_bits: key.letter_spacing_bits,
            align: key.align,
        };
        let width_bits = key.width_bits;
        // `put` returns the replaced value, not the evicted key.
        // When the cache is full and this is a new key, the put
        // evicts the LRU entry — capture that victim *before*
        // the put (peek_lru after it would show the next
        // survivor) and prune its index row afterwards.
        let victim: Option<(ReplayKey, u32)> =
            if self.cache.len() >= self.cache.cap().get() && self.cache.peek(&key).is_none() {
                self.cache.peek_lru().map(|(k, _)| {
                    (
                        ReplayKey {
                            text: k.text.clone(),
                            font_size_bits: k.font_size_bits,
                            font_weight: k.font_weight,
                            line_height_bits: k.line_height_bits,
                            letter_spacing_bits: k.letter_spacing_bits,
                            align: k.align,
                        },
                        k.width_bits,
                    )
                })
            } else {
                None
            };
        self.cache.put(key, shaped);
        if let Some((vreplay, vwidth)) = victim {
            if let Some(widths) = self.replay_index.get_mut(&vreplay) {
                widths.retain(|w| *w != vwidth);
                if widths.is_empty() {
                    self.replay_index.remove(&vreplay);
                }
            }
        }
        let widths = self.replay_index.entry(replay).or_default();
        if !widths.contains(&width_bits) {
            widths.push(width_bits);
        }
    }

    /// Replay probe (M8.2): the shape cached at a wider offer
    /// is glyph-exact at `available_width` iff it is a
    /// **single-line, inline-start** (`Start`/`Left`) shape
    /// whose width fits the offer. Start maps to cosmic
    /// `Align::Left` (physical left) in this engine — there is
    /// no direction property — so glyph x positions are
    /// offer-independent for LTR *and* RTL text alike (pinned by
    /// `rtl_single_line_replay_is_exact` below); Center/End
    /// re-anchor per line width and never replay. Multi-line
    /// shapes re-break at every width and require the exact
    /// width key. Lookup is one hash probe into `replay_index`
    /// plus a probe per width ever shaped for this text — no
    /// cache scan. Returns a clone clamped to the offer; never
    /// counts as a shaping run.
    fn wider_offer_hit(
        &mut self,
        text: &str,
        style: TextStyle,
        align: TextAlign,
        available_width: f32,
    ) -> Option<ShapedText> {
        if !matches!(align, TextAlign::Start | TextAlign::Left) {
            return None;
        }
        let replay = ReplayKey::of(text, style, align);
        let widths = self.replay_index.get(&replay)?.clone();
        let mut stale: Vec<u32> = Vec::new();
        let mut hit = None;
        for width_bits in widths {
            let key = ShapeKey {
                text: text.to_string(),
                font_size_bits: replay.font_size_bits,
                font_weight: replay.font_weight,
                line_height_bits: replay.line_height_bits,
                letter_spacing_bits: replay.letter_spacing_bits,
                align,
                width_bits,
            };
            let offered = if width_bits == u32::MAX {
                f32::INFINITY
            } else {
                f32::from_bits(width_bits)
            };
            if offered < available_width {
                continue;
            }
            match self.cache.peek(&key) {
                Some(shaped) if shaped.lines == 1 && shaped.width <= available_width => {
                    let mut hit_shape = shaped.clone();
                    if hit_shape.width > available_width {
                        hit_shape.width = available_width;
                    }
                    hit = Some(hit_shape);
                    break;
                }
                Some(_) => {}
                None => stale.push(width_bits),
            }
        }
        if !stale.is_empty() {
            if let Some(ws) = self.replay_index.get_mut(&replay) {
                ws.retain(|w| !stale.contains(w));
                if ws.is_empty() {
                    self.replay_index.remove(&replay);
                }
            }
        }
        hit
    }

    fn shape_uncached(
        &mut self,
        text: &str,
        style: TextStyle,
        align: TextAlign,
        available_width: f32,
    ) -> ShapedText {
        let metrics = Metrics::new(style.font_size.max(0.1), style.line_height.max(0.1));
        let mut buffer = Buffer::new_empty(metrics);
        buffer.set_wrap(Wrap::WordOrGlyph);
        let width_opt = available_width
            .is_finite()
            .then_some(available_width.max(0.0));
        buffer.set_size(width_opt, None);
        // cosmic-text's letter_spacing is in EM units (verified:
        // 1.0 adds ~font_size px per glyph); TextStyle carries CSS
        // px, so convert. (Width goes non-monotonic otherwise.)
        let mut attrs = Attrs::new()
            .family(Family::Name("Inter"))
            .weight(Weight(style.font_weight));
        if style.letter_spacing != 0.0 {
            attrs = attrs.letter_spacing(style.letter_spacing / style.font_size.max(0.1));
        }
        buffer.set_text(text, &attrs, Shaping::Advanced, Some(align.cosmic()));
        buffer.shape_until_scroll(&mut self.font_system, false);

        let mut glyphs = Vec::new();
        let mut lines = 0usize;
        let mut width = 0f32;
        let mut height = 0f32;
        // cosmic-text reports run.line_y as the line's baseline y
        // measured from the buffer top (first line: y = ascent), and
        // glyph y relative to that line. CSS line boxes stack from
        // the content-box top, so re-base everything by the first
        // line's y: block height = lines * line_height, glyph
        // baselines relative to the content top. (Height was
        // over-counted by one ascent before this re-base — caught by
        // the Chromium text fixtures.)
        let mut origin_y = 0f32;
        let mut first = true;
        for run in buffer.layout_runs() {
            lines += 1;
            width = width.max(run.line_w);
            if first {
                origin_y = run.line_y - run.line_height;
                first = false;
            }
            height = (run.line_y - origin_y).max(0.0);
            for g in run.glyphs {
                glyphs.push(PlacedGlyph {
                    font_id: g.font_id,
                    glyph_id: g.glyph_id,
                    font_weight: g.font_weight.0,
                    font_size: g.font_size,
                    x: (g.x + g.x_offset * g.font_size),
                    y: (run.line_y + g.y + g.y_offset * g.font_size),
                });
            }
        }
        for g in &mut glyphs {
            g.y -= origin_y;
        }
        if lines == 0 {
            // Empty text still occupies one line box in CSS terms.
            lines = 1;
            height = style.line_height;
        }
        ShapedText {
            width,
            height,
            lines,
            glyphs,
        }
    }

    /// Rasterize one glyph at *physical* size (`font_size * scale`)
    /// via cosmic-text's swash cache. Returns (alpha bitmap,
    /// placement) where placement gives the bitmap's pixel offset
    /// from the glyph's pen origin (standard swash semantics:
    /// bitmap origin = pen + (left, top)).
    pub fn rasterize(
        &mut self,
        swash: &mut SwashCache,
        glyph: &PlacedGlyph,
        scale: f32,
    ) -> Option<RasterizedGlyph> {
        let font_id = glyph.font_id;
        let (key, _, _) = CacheKey::new(
            font_id,
            glyph.glyph_id,
            glyph.font_size * scale,
            (0.0, 0.0),
            cosmic_text::fontdb::Weight(glyph.font_weight),
            cosmic_text::CacheKeyFlags::empty(),
        );
        let image = swash.get_image(&mut self.font_system, key).as_ref()?;
        Some(RasterizedGlyph {
            width: image.placement.width,
            height: image.placement.height,
            left: image.placement.left,
            top: image.placement.top,
            data: image.data.clone(),
        })
    }
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// A rasterized alpha glyph: `width × height` 8-bit coverage.
#[derive(Clone, Debug, PartialEq)]
pub struct RasterizedGlyph {
    pub width: u32,
    pub height: u32,
    /// Bitmap origin relative to the pen position (px, physical).
    pub left: i32,
    pub top: i32,
    pub data: Vec<u8>,
}

impl RasterizedGlyph {
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.data.iter().all(|&b| b == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_font_shapes_and_measures() {
        let mut e = TextEngine::new();
        let s = e.shape(
            "Hello",
            TextStyle::default(),
            TextAlign::Start,
            f32::INFINITY,
        );
        assert_eq!(s.lines, 1);
        assert!(
            s.width > 20.0,
            "Hello at 16px should measure wide: {}",
            s.width
        );
        assert!((s.height - 19.2).abs() < 0.01);
        assert!(!s.glyphs.is_empty());
    }

    #[test]
    fn unchanged_text_is_not_reshaped() {
        // Per-instance counter (M3.1): no serialization mutex needed,
        // and each engine's numbers are independent.
        let mut e = TextEngine::new();
        assert_eq!(e.shaping_runs(), 0);
        let a = e.shape("cache me", TextStyle::default(), TextAlign::Start, 200.0);
        let b = e.shape("cache me", TextStyle::default(), TextAlign::Start, 200.0);
        assert_eq!(a, b);
        assert_eq!(e.shaping_runs(), 1, "second shape must be a cache hit");
        // M8.1 offer replay: "cache me" is one unwrapped line, so
        // its glyphs are identical at any offer that fits — a
        // different width must NOT cost a run. (Pre-M8.1 this was
        // pinned as a reshape; the keyed-list append acceptance
        // requires the replay: a list that grows wider must not
        // re-shape untouched rows.)
        let c = e.shape("cache me", TextStyle::default(), TextAlign::Start, 100.0);
        assert_eq!(c, a, "single-line shape replays byte-identical");
        assert_eq!(e.shaping_runs(), 1, "offer replay is not a shaping run");
        // Wrapped text is width-sensitive: a narrower offer than
        // any cached shape fits still reshapes (different lines).
        let wrapped = "the quick brown fox jumps over the lazy dog";
        let wide = e.shape(wrapped, TextStyle::default(), TextAlign::Start, 600.0);
        assert_eq!(wide.lines, 1);
        let narrow = e.shape(wrapped, TextStyle::default(), TextAlign::Start, 120.0);
        assert!(narrow.lines > 1, "narrow offer wraps: {}", narrow.lines);
        assert_eq!(e.shaping_runs(), 3, "wrap-changing offer reshapes");
        let other = TextEngine::new();
        assert_eq!(other.shaping_runs(), 0, "counters are per-instance");
    }

    #[test]
    fn shaping_cache_stays_bounded() {
        // M3.1 item 1: a drag-resize mints a new width key per pixel
        // for *wrapped* text; the cache must never exceed its
        // bound, and the most recent entries must survive (LRU,
        // not FIFO). (Single-line texts replay across offers
        // without minting entries at all — the common drag
        // case — so the probe text wraps at every width here.)
        let mut e = TextEngine::with_capacity(16);
        let probe = "the quick brown fox jumps over the lazy dog again and again";
        for w in 0..200 {
            let _ = e.shape(
                probe,
                TextStyle::default(),
                TextAlign::Start,
                100.0 + w as f32,
            );
            assert!(
                e.cache_len() <= 16,
                "cache grew past its bound at width {w}: {}",
                e.cache_len()
            );
        }
        let runs = e.shaping_runs();
        assert!(runs > 16, "wrapped probes must mint entries: {runs}");
        assert!(e.cache_len() <= 16, "bound holds: {}", e.cache_len());
        // Most recent width is still cached — no reshape.
        let _ = e.shape(probe, TextStyle::default(), TextAlign::Start, 299.0);
        assert_eq!(e.shaping_runs(), runs, "LRU must retain the newest entry");
        // The oldest width was evicted — and no cached shape
        // fits it (every survivor was shaped narrower, so its
        // glyphs exceed the offer) — reshaping costs a run.
        let _ = e.shape(probe, TextStyle::default(), TextAlign::Start, 100.0);
        assert_eq!(e.shaping_runs(), runs + 1);
    }

    #[test]
    fn wrapping_increases_lines_and_height() {
        let mut e = TextEngine::new();
        let text = "the quick brown fox jumps over the lazy dog";
        let wide = e.shape(text, TextStyle::default(), TextAlign::Start, 600.0);
        let narrow = e.shape(text, TextStyle::default(), TextAlign::Start, 120.0);
        assert_eq!(wide.lines, 1);
        assert!(narrow.lines > 1, "narrow width must wrap: {}", narrow.lines);
        assert!((narrow.height - narrow.lines as f32 * 19.2).abs() < 0.05);
        assert!(
            narrow.width <= 120.0 + 1.0,
            "lines fit the box: {}",
            narrow.width
        );
    }

    #[test]
    fn rtl_single_line_replay_is_offer_independent() {
        // Reviewer concern (M8.2): for RTL text, Start-from-right
        // alignment would make glyph x depend on the offer width,
        // so wider-offer replay could be wrong. This engine maps
        // Start to cosmic physical-Left (no direction property),
        // so single-line glyph positions are offer-independent for
        // RTL too — pinned here, and Right/Center stay excluded
        // from replay (their positions DO move with the offer).
        let hebrew = "\u{05e9}\u{05dc}\u{05d5}\u{05dd} \u{05e2}\u{05d5}\u{05dc}\u{05dd}";
        let sig = |s: &ShapedText| -> Vec<(u32, u32, u16)> {
            s.glyphs
                .iter()
                .map(|g| (g.x.to_bits(), g.y.to_bits(), g.glyph_id))
                .collect()
        };
        // Ground truth: two fresh engines, two offers, Start.
        let mut wide = TextEngine::new();
        let at_400 = wide.shape(hebrew, TextStyle::default(), TextAlign::Start, 400.0);
        let mut narrow = TextEngine::new();
        let at_200 = narrow.shape(hebrew, TextStyle::default(), TextAlign::Start, 200.0);
        assert_eq!(at_400.lines, 1);
        assert!(!at_400.glyphs.is_empty());
        assert_eq!(
            sig(&at_400),
            sig(&at_200),
            "RTL Start glyphs must not depend on the offer"
        );
        // Replay on one engine: second offer costs no shaping run.
        let replayed = wide.shape(hebrew, TextStyle::default(), TextAlign::Start, 200.0);
        assert_eq!(wide.shaping_runs(), 1, "RTL Start replay must be a hit");
        assert_eq!(sig(&replayed), sig(&at_200));
        // Right alignment positions from the right edge: excluded
        // from replay, so a narrower offer reshapes.
        let mut e = TextEngine::new();
        let _ = e.shape(hebrew, TextStyle::default(), TextAlign::Right, 400.0);
        let _ = e.shape(hebrew, TextStyle::default(), TextAlign::Right, 200.0);
        assert_eq!(e.shaping_runs(), 2, "Right must never replay across offers");
    }

    #[test]
    fn rasterizes_at_physical_size() {
        let mut e = TextEngine::new();
        let mut swash = SwashCache::new();
        let s = e.shape("A", TextStyle::default(), TextAlign::Start, f32::INFINITY);
        let g = &s.glyphs[0];
        let at_1x = e.rasterize(&mut swash, g, 1.0).expect("glyph");
        let at_2x = e.rasterize(&mut swash, g, 2.0).expect("glyph");
        assert!(at_1x.width > 0 && at_1x.height > 0);
        assert!(
            at_2x.width > at_1x.width && at_2x.height > at_1x.height,
            "2x raster must be larger: {}x{} vs {}x{}",
            at_2x.width,
            at_2x.height,
            at_1x.width,
            at_1x.height
        );
        assert!(!at_2x.is_empty());
    }
}

#[cfg(test)]
mod word_width_tests {
    use super::*;

    /// M4.2: word widths vs Chromium with the bundled Inter actually
    /// loaded (`document.fonts.load` awaited; see
    /// tests-references/word-widths.html). The M4.1 table measured
    /// Chromium's fallback font, not Inter — the old fixtures used a
    /// wrong relative @font-face path AND measured synchronously.
    /// With Inter loaded both engines agree to ~0.01px.
    #[test]
    fn word_widths_match_chromium_loaded_inter() {
        let cases: &[(&str, f32)] = &[
            ("the", 24.031),
            ("quick", 41.063),
            ("brown", 47.406),
            ("fox", 23.422),
            ("jumps", 45.594),
            ("over", 33.313),
            ("lazy", 30.688),
            ("dog", 29.203),
            ("and", 28.234),
            ("runs", 33.391),
            ("far", 20.688),
            ("away", 39.828),
            ("hello", 36.141),
            ("world", 42.344),
            ("RuSS", 40.297),
            ("framework", 81.438),
            ("repaint", 52.594),
            ("i", 3.875),
            ("W", 15.766),
            ("m", 14.016),
            ("ill", 11.625),
            ("mim", 31.906),
            ("WW", 31.922),
        ];
        let style = TextStyle {
            font_size: 16.0,
            font_weight: 400,
            line_height: 19.2,
            letter_spacing: 0.0,
        };
        let mut engine = TextEngine::new();
        for (word, expected) in cases {
            let shaped = engine.shape(word, style, TextAlign::Start, f32::INFINITY);
            assert!(
                (shaped.width - expected).abs() <= 1.0,
                "{word}: cosmic {:.3} vs Chromium {expected}",
                shaped.width
            );
        }
    }
}
