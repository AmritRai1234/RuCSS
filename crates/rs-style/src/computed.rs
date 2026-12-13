//! Computed style: the fully cascaded, inherited, var()-resolved style
//! of one element (spec §8).
//!
//! `ComputedStyle` is what layout and paint consume. Fields not yet
//! wired to the renderer (shadow/gradient/text metrics) are already
//! typed so M2's paint snapshot and M3's text pass slot in without
//! changing this struct's shape.

use std::collections::HashMap;

use crate::values::Length;

/// `display` values RuSS lays out (spec §8 layout properties).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Display {
    #[default]
    Block,
    Flex,
    Grid,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FlexDirection {
    #[default]
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum JustifyContent {
    #[default]
    Normal,
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    Stretch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlignContent {
    #[default]
    Normal,
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    Baseline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlexWrap {
    #[default]
    NoWrap,
    Wrap,
    WrapReverse,
}

/// One grid track size token from `grid-template-*` (m2.1 review
/// item 1: basic grid must lay out, not just parse).
#[derive(Clone, Debug, PartialEq)]
pub enum GridTrack {
    Fixed(Length),
    Fraction(f32),
    Auto,
    MinContent,
    MaxContent,
    MinMax(Box<GridTrack>, Box<GridTrack>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AlignItems {
    #[default]
    Normal,
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
}

/// One computed style. `Default` is the CSS initial-value set for the
/// properties RuSS interprets at M2; inheritance is applied by the
/// cascade (`cascade.rs`) before this is stored.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    // --- layout ---
    pub display: Display,
    pub flex_direction: FlexDirection,
    pub justify_content: JustifyContent,
    pub align_items: AlignItems,
    /// `row-gap`, `column-gap` in px (the `gap` shorthand splits).
    pub row_gap: f32,
    pub column_gap: f32,
    pub width: Length,
    pub height: Length,
    pub min_width: Length,
    pub min_height: Length,
    pub max_width: Length,
    pub max_height: Length,
    /// Clockwise TRBL, logical px (percentages resolved by layout).
    pub margin: [Length; 4],
    pub padding: [Length; 4],
    /// Border widths TRBL, logical px. Style is solid-only at M2 (spec
    /// §8 paint properties: "border (width, color, style solid)").
    pub border_width: [f32; 4],
    /// 1-4 values, logical px (CSS border-radius shorthand order).
    pub border_radius: [f32; 4],
    pub position: Position,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Length,
    /// `align-content` (multi-line flex cross-axis distribution;
    /// m2.1 wrap case). Shares the `AlignItems` keyword set.
    pub align_content: AlignContent,
    /// `flex-wrap`.
    pub flex_wrap: FlexWrap,
    /// `inset` components TRBL (`top/right/bottom/left` write here).
    /// Used by positioned (relative/absolute) boxes.
    pub inset: [Length; 4],
    /// Explicit `box-sizing` (default border-box, see decisions.md).
    pub box_sizing_content: bool,
    /// Parsed `grid-template-columns`/`-rows` track lists.
    pub grid_template_columns: Vec<GridTrack>,
    pub grid_template_rows: Vec<GridTrack>,

    // --- paint ---
    /// Background color, linear RGBA; alpha 0 = transparent/none.
    pub background: [f32; 4],
    pub color: [f32; 4],
    pub border_color: [f32; 4],
    pub font_size: f32,
    pub font_weight: u16,
    pub font_family: Option<String>,
    pub line_height: f32,
    pub text_align: TextAlign,
    pub letter_spacing: f32,
    /// `cursor` (M6). Inherited.
    pub cursor: Cursor,
    /// `pointer-events` (M6). Inherited.
    pub pointer_events: PointerEvents,
    /// `z-index` (M6): stacking order among siblings during hit
    /// testing (and, later, paint). `auto` is represented as 0 for
    /// sibling ordering — z-index only orders positioned elements in
    /// CSS, but RuSS's flat painter has no stacking contexts yet, so
    /// sibling order is (z_index, document order) until M7.
    pub z_index: i32,
    /// `box-shadow` raw declaration text (parsed value type lands with
    /// shadow painting; kept so the cascade preserves it).
    pub box_shadow: Option<String>,

    // --- composite ---
    pub opacity: f32,
    /// `transform`/`scale`/`translate`/`rotate` raw text (interpolation
    /// engine is M7; the cascade must still carry these).
    pub transform: Option<String>,
    pub scale: Option<String>,
    pub translate: Option<String>,
    pub rotate: Option<String>,
    /// `transform-origin` raw text (default `50% 50%`, CSS).
    pub transform_origin: Option<String>,
    pub transition: Option<String>,
    /// Transition longhands (M7): raw text, comma lists allowed.
    pub transition_property: Option<String>,
    pub transition_duration: Option<String>,
    pub transition_timing_function: Option<String>,
    pub transition_delay: Option<String>,
    /// Animation (M7): `animation` shorthand + longhands, raw text.
    pub animation: Option<String>,
    pub animation_name: Option<String>,
    pub animation_duration: Option<String>,
    pub animation_timing_function: Option<String>,
    pub animation_delay: Option<String>,
    pub animation_iteration_count: Option<String>,
    pub animation_direction: Option<String>,
    pub animation_fill_mode: Option<String>,

    /// Resolved custom properties (`--name` → token text), inherited.
    pub custom_properties: HashMap<String, String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Scroll,
}

/// `cursor` (spec §10, M6): the mouse-cursor shape a node requests.
/// Inherited in CSS (cursor is an inherited property), so the cascade
/// copies it down like `color`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cursor {
    #[default]
    Default,
    Pointer,
    Text,
    NotAllowed,
    // `auto` is not modelled yet: RuSS resolves it to `default` (or
    // `text` over an input) at dispatch time (M6).
}

/// `pointer-events` (spec §10, M6): whether the node can be the
/// target of pointer hit testing. Inherited in CSS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PointerEvents {
    #[default]
    Auto,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAlign {
    #[default]
    Start,
    Center,
    End,
    Left,
    Right,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        // CSS initial values for the interpreted subset (spec §8).
        // Percentages for max-* use a sentinel: `none` max is "no limit".
        Self {
            display: Display::Block,
            flex_direction: FlexDirection::Row,
            justify_content: JustifyContent::Normal,
            align_items: AlignItems::Normal,
            row_gap: 0.0,
            column_gap: 0.0,
            width: Length::Auto,
            height: Length::Auto,
            min_width: Length::Auto,
            min_height: Length::Auto,
            max_width: Length::Auto,
            max_height: Length::Auto,
            margin: [Length::Px(0.0); 4],
            padding: [Length::Px(0.0); 4],
            border_width: [0.0; 4],
            border_radius: [0.0; 4],
            position: Position::Static,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: Length::Auto,
            align_content: AlignContent::Normal,
            flex_wrap: FlexWrap::NoWrap,
            inset: [Length::Auto; 4],
            box_sizing_content: false,
            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            background: [0.0, 0.0, 0.0, 0.0],
            color: srgb_black(),
            border_color: [0.0, 0.0, 0.0, 0.0],
            font_size: 16.0,
            font_weight: 400,
            font_family: None,
            line_height: 1.2,
            text_align: TextAlign::Start,
            letter_spacing: 0.0,
            cursor: Cursor::Default,
            pointer_events: PointerEvents::Auto,
            z_index: 0,
            box_shadow: None,
            opacity: 1.0,
            transform: None,
            scale: None,
            translate: None,
            rotate: None,
            transform_origin: None,
            transition: None,
            transition_property: None,
            transition_duration: None,
            transition_timing_function: None,
            transition_delay: None,
            animation: None,
            animation_name: None,
            animation_duration: None,
            animation_timing_function: None,
            animation_delay: None,
            animation_iteration_count: None,
            animation_direction: None,
            animation_fill_mode: None,
            custom_properties: HashMap::new(),
        }
    }
}

fn srgb_black() -> [f32; 4] {
    let b = crate::values::srgb(0, 0, 0);
    [b[0], b[1], b[2], 1.0]
}

impl ComputedStyle {
    /// Parse a single declaration value already resolved through var()
    /// substitution. Unknown/invalid values are ignored (warning was
    /// emitted at parse time) — computed style never fails.
    pub fn apply_declaration(&mut self, name: &str, raw_value: &str) {
        let v = raw_value.trim();
        match name {
            "display" => {
                self.display = match v {
                    "flex" => Display::Flex,
                    "grid" => Display::Grid,
                    "none" => Display::None,
                    _ => Display::Block,
                }
            }
            "flex-direction" => {
                self.flex_direction = match v {
                    "row-reverse" => FlexDirection::RowReverse,
                    "column" => FlexDirection::Column,
                    "column-reverse" => FlexDirection::ColumnReverse,
                    _ => FlexDirection::Row,
                }
            }
            "justify-content" => {
                self.justify_content = match v {
                    "flex-start" | "start" => JustifyContent::FlexStart,
                    "flex-end" | "end" => JustifyContent::FlexEnd,
                    "center" => JustifyContent::Center,
                    "space-between" => JustifyContent::SpaceBetween,
                    "space-around" => JustifyContent::SpaceAround,
                    "space-evenly" => JustifyContent::SpaceEvenly,
                    "stretch" => JustifyContent::Stretch,
                    _ => JustifyContent::Normal,
                }
            }
            "align-items" | "align-self" => {
                self.align_items = match v {
                    "stretch" => AlignItems::Stretch,
                    "flex-start" | "start" => AlignItems::FlexStart,
                    "flex-end" | "end" => AlignItems::FlexEnd,
                    "center" => AlignItems::Center,
                    "baseline" => AlignItems::Baseline,
                    _ => AlignItems::Normal,
                }
            }
            "gap" => {
                let mut it = v.split_whitespace();
                let row = it.next().and_then(parse_px_or_zero);
                let col = it
                    .next()
                    .and_then(parse_px_or_zero)
                    .unwrap_or(row.unwrap_or(0.0));
                self.row_gap = row.unwrap_or(0.0);
                self.column_gap = col;
            }
            "row-gap" => self.row_gap = parse_px_or_zero(v).unwrap_or(0.0),
            "column-gap" => self.column_gap = parse_px_or_zero(v).unwrap_or(0.0),
            "width" => self.width = parse_length(v),
            "height" => self.height = parse_length(v),
            "min-width" => self.min_width = parse_length(v),
            "min-height" => self.min_height = parse_length(v),
            "max-width" => self.max_width = parse_length(v),
            "max-height" => self.max_height = parse_length(v),
            "margin" => self.margin = expand_clockwise(v),
            "margin-top" => self.margin[0] = parse_length(v),
            "margin-right" => self.margin[1] = parse_length(v),
            "margin-bottom" => self.margin[2] = parse_length(v),
            "margin-left" => self.margin[3] = parse_length(v),
            "padding" => self.padding = expand_clockwise(v),
            "padding-top" => self.padding[0] = parse_length(v),
            "padding-right" => self.padding[1] = parse_length(v),
            "padding-bottom" => self.padding[2] = parse_length(v),
            "padding-left" => self.padding[3] = parse_length(v),
            "border" => self.apply_border_shorthand(v),
            "border-width" => {
                let w = parse_px_or_zero(v).unwrap_or(0.0);
                self.border_width = [w; 4];
            }
            "border-top-width" => self.border_width[0] = parse_px_or_zero(v).unwrap_or(0.0),
            "border-right-width" => self.border_width[1] = parse_px_or_zero(v).unwrap_or(0.0),
            "border-bottom-width" => self.border_width[2] = parse_px_or_zero(v).unwrap_or(0.0),
            "border-left-width" => self.border_width[3] = parse_px_or_zero(v).unwrap_or(0.0),
            "border-color" => {
                if let Some(c) = parse_color(v) {
                    self.border_color = c;
                }
            }
            "border-radius" => {
                // Radius shorthand: values before '/' are the radii.
                let radii = v.split('/').next().unwrap_or(v);
                let vals: Vec<f32> = radii
                    .split_whitespace()
                    .filter_map(parse_px_or_zero)
                    .collect();
                self.border_radius = expand4(vals);
            }
            "background" => {
                if let Some(c) = parse_color(v) {
                    self.background = c;
                }
            }
            "background-color" => {
                if let Some(c) = parse_color(v) {
                    self.background = c;
                }
            }
            "color" => {
                if let Some(c) = parse_color(v) {
                    self.color = c;
                }
            }
            "font-size" => {
                if let Some(n) = parse_px_or_zero(v) {
                    self.font_size = n;
                }
            }
            "font-weight" => {
                self.font_weight = match v {
                    "normal" => 400,
                    "bold" => 700,
                    "bolder" => 700,
                    "lighter" => 300,
                    _ => v.parse().unwrap_or(400),
                }
            }
            "font-family" => {
                self.font_family = Some(v.trim_matches('"').trim_matches('\'').to_string())
            }
            "line-height" => {
                if let Ok(n) = v.parse::<f32>() {
                    self.line_height = n;
                } else if let Some(px) = parse_px_or_zero(v) {
                    self.line_height = px
                        / if self.font_size > 0.0 {
                            self.font_size
                        } else {
                            16.0
                        };
                }
            }
            "text-align" => {
                self.text_align = match v {
                    "center" => TextAlign::Center,
                    "right" | "end" => TextAlign::End,
                    "left" | "start" => TextAlign::Start,
                    "justify" => TextAlign::Start,
                    _ => TextAlign::Start,
                }
            }
            "letter-spacing" => self.letter_spacing = parse_px_or_zero(v).unwrap_or(0.0),
            "cursor" => {
                self.cursor = match v {
                    "pointer" => Cursor::Pointer,
                    "text" => Cursor::Text,
                    "not-allowed" => Cursor::NotAllowed,
                    // `default`, `auto`, and every other keyword we do
                    // not model yet resolve to Default at M6.
                    _ => Cursor::Default,
                }
            }
            "pointer-events" => {
                self.pointer_events = match v {
                    "none" => PointerEvents::None,
                    _ => PointerEvents::Auto,
                }
            }
            "z-index" => {
                // `auto` → 0 (sibling ordering falls back to document
                // order among equal z-indexes; see field docs).
                self.z_index = v.parse::<i32>().unwrap_or(0);
            }
            "opacity" => {
                if let Ok(n) = v.parse::<f32>() {
                    self.opacity = n.clamp(0.0, 1.0);
                }
            }
            "position" => {
                self.position = match v {
                    "relative" => Position::Relative,
                    "absolute" => Position::Absolute,
                    _ => Position::Static,
                }
            }
            "overflow" => {
                let o = match v {
                    "hidden" => Overflow::Hidden,
                    "scroll" => Overflow::Scroll,
                    _ => Overflow::Visible,
                };
                self.overflow_x = o;
                self.overflow_y = o;
            }
            "overflow-x" => {
                self.overflow_x = match v {
                    "hidden" => Overflow::Hidden,
                    "scroll" => Overflow::Scroll,
                    _ => Overflow::Visible,
                }
            }
            "overflow-y" => {
                self.overflow_y = match v {
                    "hidden" => Overflow::Hidden,
                    "scroll" => Overflow::Scroll,
                    _ => Overflow::Visible,
                }
            }
            "flex-grow" => self.flex_grow = v.parse().unwrap_or(0.0),
            "flex-shrink" => self.flex_shrink = v.parse().unwrap_or(1.0),
            "flex-basis" => self.flex_basis = parse_length(v),
            "flex" => {
                // `flex: <grow> [<shrink>] [<basis>]` (subset).
                let parts: Vec<&str> = v.split_whitespace().collect();
                if let Some(g) = parts.first().and_then(|p| p.parse::<f32>().ok()) {
                    self.flex_grow = g;
                }
                if let Some(s) = parts.get(1).and_then(|p| p.parse::<f32>().ok()) {
                    self.flex_shrink = s;
                }
                if let Some(b) = parts.get(2) {
                    self.flex_basis = parse_length(b);
                }
            }
            "flex-wrap" => {
                self.flex_wrap = match v {
                    "wrap" => FlexWrap::Wrap,
                    "wrap-reverse" => FlexWrap::WrapReverse,
                    _ => FlexWrap::NoWrap,
                }
            }
            "align-content" => {
                self.align_content = match v {
                    "stretch" => AlignContent::Stretch,
                    "flex-start" | "start" => AlignContent::FlexStart,
                    "flex-end" | "end" => AlignContent::FlexEnd,
                    "center" => AlignContent::Center,
                    "space-between" => AlignContent::SpaceBetween,
                    "space-around" => AlignContent::SpaceAround,
                    "space-evenly" => AlignContent::SpaceEvenly,
                    "baseline" => AlignContent::Baseline,
                    _ => AlignContent::Normal,
                }
            }
            "box-sizing" => self.box_sizing_content = v == "content-box",
            "inset" => self.inset = expand_clockwise(v),
            "top" => self.inset[0] = parse_length(v),
            "right" => self.inset[1] = parse_length(v),
            "bottom" => self.inset[2] = parse_length(v),
            "left" => self.inset[3] = parse_length(v),
            "grid-template-columns" => self.grid_template_columns = parse_grid_tracks(v),
            "grid-template-rows" => self.grid_template_rows = parse_grid_tracks(v),
            "box-shadow" => self.box_shadow = Some(v.to_string()),
            "transform" => self.transform = Some(v.to_string()),
            "scale" => self.scale = Some(v.to_string()),
            "translate" => self.translate = Some(v.to_string()),
            "rotate" => self.rotate = Some(v.to_string()),
            "transition" => self.transition = Some(v.to_string()),
            "transform-origin" => self.transform_origin = Some(v.to_string()),
            "transition-property" => self.transition_property = Some(v.to_string()),
            "transition-duration" => self.transition_duration = Some(v.to_string()),
            "transition-timing-function" => self.transition_timing_function = Some(v.to_string()),
            "transition-delay" => self.transition_delay = Some(v.to_string()),
            "animation" => self.animation = Some(v.to_string()),
            "animation-name" => self.animation_name = Some(v.to_string()),
            "animation-duration" => self.animation_duration = Some(v.to_string()),
            "animation-timing-function" => self.animation_timing_function = Some(v.to_string()),
            "animation-delay" => self.animation_delay = Some(v.to_string()),
            "animation-iteration-count" => self.animation_iteration_count = Some(v.to_string()),
            "animation-direction" => self.animation_direction = Some(v.to_string()),
            "animation-fill-mode" => self.animation_fill_mode = Some(v.to_string()),
            _ => {
                // Custom properties and accepted-but-uninterpreted
                // properties are preserved by the cascade; unknown
                // names were already warned about at parse time.
            }
        }
    }

    fn apply_border_shorthand(&mut self, v: &str) {
        for tok in v.split_whitespace() {
            if let Some(px) = parse_px_or_zero(tok) {
                self.border_width = [px; 4];
            } else if tok == "0" {
                self.border_width = [0.0; 4];
            } else if let Some(c) = parse_color(tok) {
                self.border_color = c;
            }
            // `solid`/`dashed`/… style keywords: solid-only at M2.
        }
    }
}

/// `12px` / `-4px` / `0` → Some(px). Percentages return None here
/// (callers that need them use [`parse_length`]).
pub fn parse_px_or_zero(s: &str) -> Option<f32> {
    let s = s.trim();
    if s == "0" {
        return Some(0.0);
    }
    s.strip_suffix("px")?.parse().ok()
}

pub fn parse_length(s: &str) -> Length {
    let s = s.trim();
    if s == "auto" || s == "none" {
        return Length::Auto;
    }
    if let Some(p) = s.strip_suffix('%')
        && let Ok(n) = p.parse::<f32>()
    {
        return Length::Percent(n);
    }
    if let Some(px) = parse_px_or_zero(s) {
        return Length::Px(px);
    }
    Length::Auto
}

/// Parse a `grid-template-*` track list (subset: lengths, percents,
/// `<n>fr`, `auto`, `min-content`/`max-content`, `minmax(a, b)`;
/// `repeat()` is expanded only for a literal count).
pub fn parse_grid_tracks(v: &str) -> Vec<GridTrack> {
    let mut out = Vec::new();
    let mut rest = v.trim();
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(after) = rest.strip_prefix("repeat(") {
            match matching_paren(after) {
                Some(end) => {
                    let inner = &after[..end];
                    if let Some((count, track)) = inner.split_once(',')
                        && let Ok(n) = count.trim().parse::<usize>()
                    {
                        let one = parse_grid_tracks(track.trim());
                        for t in one {
                            out.extend(std::iter::repeat_n(t, n));
                        }
                    }
                    rest = &after[end + 1..];
                    continue;
                }
                None => break,
            }
        }
        if let Some(after) = rest.strip_prefix("minmax(") {
            match matching_paren(after) {
                Some(end) => {
                    let inner = &after[..end];
                    let parts: Vec<&str> = split_top_level(inner, ',').collect();
                    if parts.len() == 2 {
                        let lo = parse_one_track(parts[0]);
                        let hi = parse_one_track(parts[1]);
                        out.push(GridTrack::MinMax(Box::new(lo), Box::new(hi)));
                    }
                    rest = &after[end + 1..];
                    continue;
                }
                None => break,
            }
        }
        let tok_end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
        out.push(parse_one_track(&rest[..tok_end]));
        rest = &rest[tok_end..];
    }
    out
}

fn parse_one_track(s: &str) -> GridTrack {
    let s = s.trim().to_ascii_lowercase();
    match s.as_str() {
        "auto" => GridTrack::Auto,
        "min-content" => GridTrack::MinContent,
        "max-content" => GridTrack::MaxContent,
        _ => match s.strip_suffix("fr") {
            Some(n) => GridTrack::Fraction(n.trim().parse().unwrap_or(1.0)),
            None => GridTrack::Fixed(parse_length(&s)),
        },
    }
}

/// Index of the `)` matching an already-consumed `(` (callers strip the
/// prefix `minmax(`/`repeat(`), so depth starts at 1.
fn matching_paren(s: &str) -> Option<usize> {
    let mut depth = 1i32;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_level(s: &str, sep: char) -> impl Iterator<Item = &str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ if c == sep && depth == 0 => {
                parts.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts.into_iter()
}

/// Clockwise TRBL expansion of a 1–4 value box shorthand.
fn expand_clockwise(v: &str) -> [Length; 4] {
    let vals: Vec<Length> = v.split_whitespace().take(4).map(parse_length).collect();
    match vals.len() {
        0 => [Length::Px(0.0); 4],
        1 => [vals[0]; 4],
        2 => [vals[0], vals[1], vals[0], vals[1]],
        3 => [vals[0], vals[1], vals[2], vals[1]],
        _ => [vals[0], vals[1], vals[2], vals[3]],
    }
}

fn expand4(vals: Vec<f32>) -> [f32; 4] {
    match vals.len() {
        0 => [0.0; 4],
        1 => [vals[0]; 4],
        2 => [vals[0], vals[1], vals[0], vals[1]],
        3 => [vals[0], vals[1], vals[2], vals[1]],
        _ => [vals[0], vals[1], vals[2], vals[3]],
    }
}

/// Parse a color token: `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb()/rgba()`,
/// and the common named colors used in examples/tests. Colors needing
/// real conversion (hsl etc.) arrive via lightningcss's typed values in
/// `parse.rs` — this is the string fallback for var()-substituted text.
pub fn parse_color(s: &str) -> Option<[f32; 4]> {
    let s = s.trim().to_ascii_lowercase();
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex(hex);
    }
    if let Some(inner) = s.strip_prefix("rgb(").and_then(|r| r.strip_suffix(')')) {
        return parse_rgb(inner, false);
    }
    if let Some(inner) = s.strip_prefix("rgba(").and_then(|r| r.strip_suffix(')')) {
        return parse_rgb(inner, true);
    }
    named_color(&s)
}

fn parse_hex(hex: &str) -> Option<[f32; 4]> {
    let nib = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok();
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    let (r, g, b, a) = match hex.len() {
        3 => (nib(0)? * 17, nib(1)? * 17, nib(2)? * 17, 255),
        4 => (nib(0)? * 17, nib(1)? * 17, nib(2)? * 17, nib(3)? * 17),
        6 => (byte(0)?, byte(2)?, byte(4)?, 255),
        8 => (byte(0)?, byte(2)?, byte(4)?, byte(6)?),
        _ => return None,
    };
    let c = crate::values::srgb(r, g, b);
    Some([c[0], c[1], c[2], a as f32 / 255.0])
}

fn parse_rgb(inner: &str, has_alpha: bool) -> Option<[f32; 4]> {
    let parts: Vec<&str> = inner
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() < 3 {
        return None;
    }
    let chan = |p: &str| -> Option<u8> {
        if let Some(pct) = p.strip_suffix('%') {
            pct.parse::<f32>()
                .ok()
                .map(|n| (n.clamp(0.0, 100.0) * 2.55) as u8)
        } else {
            p.parse::<i32>().ok().map(|n| n.clamp(0, 255) as u8)
        }
    };
    let (r, g, b) = (chan(parts[0])?, chan(parts[1])?, chan(parts[2])?);
    let a = if has_alpha && parts.len() > 3 {
        parts[3].parse::<f32>().ok()?
    } else {
        1.0
    };
    let c = crate::values::srgb(r, g, b);
    Some([c[0], c[1], c[2], a.clamp(0.0, 1.0)])
}

fn named_color(s: &str) -> Option<[f32; 4]> {
    let (r, g, b, a): (u8, u8, u8, f32) = match s {
        "black" => (0, 0, 0, 1.0),
        "white" => (255, 255, 255, 1.0),
        "red" => (255, 0, 0, 1.0),
        "green" => (0, 128, 0, 1.0),
        "blue" => (0, 0, 255, 1.0),
        "transparent" => (0, 0, 0, 0.0),
        _ => return None,
    };
    let c = crate::values::srgb(r, g, b);
    Some([c[0], c[1], c[2], a])
}
