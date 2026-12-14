//! M7 animation engine: transitions + `@keyframes`, driven by an
//! injectable stepped clock (the pipeline's `clock_ms`, advanced
//! only by explicit `advance_time` calls — tests step time
//! deterministically; the platform steps it by real elapsed time
//! while animations are active and parks the loop in
//! `ControlFlow::Wait` otherwise).
//!
//! Model: an animation never edits the computed style map. Tick
//! produces per-node *overrides* (`AnimValue` per property) that the
//! pipeline folds in at the stage each property category owns:
//!
//! - composite props (`opacity`, `transform`, `scale`, `translate`,
//!   `rotate`) write straight into the paint splice's uniform —
//!   zero restyles, zero layout, zero chunk rebuilds per frame
//!   (the M7 fast path);
//! - paint props (`background`, `color`) patch the style map for
//!   the frame, so chunks rebuild honestly (counters visible);
//! - layout props (`width`, `padding-*`, `font-size`, …) patch the
//!   style map too and mark the node layout-dirty every frame —
//!   legal and expensive, exactly as CSS says.
//!
//! Interruption: a transition retargeted mid-flight starts from the
//! CURRENT interpolated value sampled at the change instant, per
//! spec. Reloads snap (the pipeline suppresses transition starts
//! for one restyle pass after a stylesheet swap); first style on
//! mount never transitions.

use std::collections::HashMap;

use rs_style::computed::parse_color;
use rs_style::values::Length;
use rs_style::{ComputedStyle, KeyframesRule};

use crate::Rect;
use crate::node::NodeId;

// ---------------------------------------------------------------------------
// Easing
// ---------------------------------------------------------------------------

/// CSS timing functions. `cubic-bezier` is solved by Newton–Raphson
/// with a bisection fallback (the standard WebKit approach): the
/// parametric curve's x(t) must be inverted to get y(x).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Easing {
    Linear,
    CubicBezier(f32, f32, f32, f32),
    Steps(u32, StepsJump),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepsJump {
    JumpStart,
    JumpEnd,
    JumpNone,
    JumpBoth,
}

impl Easing {
    /// Parse a CSS `<easing-function>` token. Unrecognized input
    /// degrades to `ease` (bad CSS must never crash the engine).
    pub fn parse(s: &str) -> Self {
        let s = s.trim().to_ascii_lowercase();
        match s.as_str() {
            "linear" => Easing::Linear,
            "ease" => Easing::CubicBezier(0.25, 0.1, 0.25, 1.0),
            "ease-in" => Easing::CubicBezier(0.42, 0.0, 1.0, 1.0),
            "ease-out" => Easing::CubicBezier(0.0, 0.0, 0.58, 1.0),
            "ease-in-out" => Easing::CubicBezier(0.42, 0.0, 0.58, 1.0),
            _ => {
                if let Some(inner) = s
                    .strip_prefix("cubic-bezier(")
                    .and_then(|r| r.strip_suffix(')'))
                {
                    let nums: Vec<f32> = inner
                        .split(',')
                        .filter_map(|p| p.trim().parse().ok())
                        .collect();
                    if nums.len() == 4 {
                        // x components clamp to 0..=1 (CSS requirement);
                        // y may overshoot (springy curves are legal).
                        return Easing::CubicBezier(
                            nums[0].clamp(0.0, 1.0),
                            nums[1],
                            nums[2].clamp(0.0, 1.0),
                            nums[3],
                        );
                    }
                }
                if let Some(inner) = s.strip_prefix("steps(").and_then(|r| r.strip_suffix(')')) {
                    let parts: Vec<&str> = inner.split(',').collect();
                    if let Ok(n) = parts.first().unwrap_or(&"").trim().parse::<u32>() {
                        let jump = match parts.get(1).map(|p| p.trim()) {
                            Some("jump-start") | Some("start") => StepsJump::JumpStart,
                            Some("jump-none") | Some("none") => StepsJump::JumpNone,
                            Some("jump-both") | Some("both") => StepsJump::JumpBoth,
                            _ => StepsJump::JumpEnd,
                        };
                        return Easing::Steps(n.max(1), jump);
                    }
                }
                Easing::CubicBezier(0.25, 0.1, 0.25, 1.0)
            }
        }
    }

    /// Eased progress for raw progress `t` in 0..=1.
    pub fn apply(&self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match *self {
            Easing::Linear => t,
            Easing::CubicBezier(x1, y1, x2, y2) => cubic_bezier_y(x1, y1, x2, y2, t),
            Easing::Steps(n, jump) => {
                let n = n as f32;
                match jump {
                    StepsJump::JumpEnd => (t * n).floor() / n,
                    StepsJump::JumpStart => ((t * n).floor() + 1.0).min(n) / n,
                    StepsJump::JumpNone => ((t * n).floor() / (n - 1.0).max(1.0)).min(1.0),
                    StepsJump::JumpBoth => ((t * n).floor() + 1.0) / (n + 1.0),
                }
            }
        }
    }
}

/// y(x) of the cubic bezier through (0,0),(x1,y1),(x2,y2),(1,1).
/// Newton–Raphson on x(t), bisection fallback when the derivative
/// vanishes or Newton escapes [0,1].
fn cubic_bezier_y(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let bx = |t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * x1 + 3.0 * u * t * t * x2 + t * t * t
    };
    let by = |t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * y1 + 3.0 * u * t * t * y2 + t * t * t
    };
    let dbx = |t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * x1 + 6.0 * u * t * (x2 - x1) + 3.0 * t * t * (1.0 - x2)
    };
    // Newton from t = x (good seed: CSS curves are near-identity).
    let mut t = x;
    for _ in 0..8 {
        let err = bx(t) - x;
        if err.abs() < 1e-6 {
            return by(t);
        }
        let d = dbx(t);
        if d.abs() < 1e-6 {
            break;
        }
        t -= err / d;
        if !(0.0..=1.0).contains(&t) {
            break;
        }
    }
    // Bisection fallback: x(t) is monotonic for x1,x2 in 0..=1.
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    t = x;
    for _ in 0..40 {
        if bx(t) < x {
            lo = t;
        } else {
            hi = t;
        }
        t = 0.5 * (lo + hi);
    }
    by(t)
}

// ---------------------------------------------------------------------------
// Animatable values
// ---------------------------------------------------------------------------

/// A property value mid-animation. Colors interpolate in
/// PREMULTIPLIED linear sRGB (decision recorded in docs/decisions.md:
/// premultiplying keeps hue stable when alpha changes — a fade from
/// opaque red to transparent blue passes through translucent red,
/// not muddy purple; Oklab was rejected for v1 because our colors
/// are already linear and the perceptual win doesn't pay the
/// conversion cost yet).
#[derive(Clone, Debug, PartialEq)]
pub enum AnimValue {
    /// Unitless number (opacity, flex-grow, …).
    Number(f32),
    /// Length resolved to px against the node's containing size at
    /// animation START (endpoints captured in px; a % endpoint
    /// against a moving container resolves once — documented
    /// deviation, exact for fixed containers).
    LengthPx(f32),
    /// Color, linear RGBA (premultiplied during interpolation).
    Color([f32; 4]),
    /// Transform as a parsed function list (component-wise lerp
    /// when shapes match).
    TransformList(Vec<TransformFn>),
    /// Transform as a baked matrix (fallback when lists differ).
    Matrix(rs_render::display_list::Affine2),
    /// Not interpolatable: flips at 50% progress.
    Discrete(String),
}

impl AnimValue {
    /// Category of the property this value animates (drives which
    /// pipeline stage consumes the override).
    pub fn category(&self, prop: &str) -> PropCategory {
        match prop {
            "opacity" | "transform" | "scale" | "translate" | "rotate" => PropCategory::Composite,
            "background" | "background-color" | "color" | "border-color" => PropCategory::Paint,
            _ => PropCategory::Layout,
        }
    }

    /// Interpolate `other` at eased progress `t` (0 = self, 1 = other).
    pub fn lerp(&self, other: &AnimValue, t: f32) -> AnimValue {
        match (self, other) {
            (AnimValue::Number(a), AnimValue::Number(b)) => AnimValue::Number(a + (b - a) * t),
            (AnimValue::LengthPx(a), AnimValue::LengthPx(b)) => {
                AnimValue::LengthPx(a + (b - a) * t)
            }
            (AnimValue::Color(a), AnimValue::Color(b)) => {
                let pa = premul(*a);
                let pb = premul(*b);
                let mut out = [0.0; 4];
                for i in 0..4 {
                    out[i] = pa[i] + (pb[i] - pa[i]) * t;
                }
                AnimValue::Color(unpremul(out))
            }
            (AnimValue::TransformList(a), AnimValue::TransformList(b))
                if transform_lists_match(a, b) =>
            {
                AnimValue::TransformList(
                    a.iter()
                        .zip(b.iter())
                        .map(|(fa, fb)| lerp_fn(fa, fb, t))
                        .collect(),
                )
            }
            (AnimValue::TransformList(a), AnimValue::TransformList(b)) => {
                let ma = transform_list_matrix(a);
                let mb = transform_list_matrix(b);
                AnimValue::Matrix(lerp_matrix(ma, mb, t))
            }
            (AnimValue::TransformList(a), AnimValue::Matrix(m)) => {
                AnimValue::Matrix(lerp_matrix(transform_list_matrix(a), *m, t))
            }
            (AnimValue::Matrix(m), AnimValue::TransformList(b)) => {
                AnimValue::Matrix(lerp_matrix(*m, transform_list_matrix(b), t))
            }
            (AnimValue::Matrix(a), AnimValue::Matrix(b)) => {
                AnimValue::Matrix(lerp_matrix(*a, *b, t))
            }
            _ => {
                if t < 0.5 {
                    self.clone()
                } else {
                    other.clone()
                }
            }
        }
    }
}

fn premul(c: [f32; 4]) -> [f32; 4] {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

fn unpremul(c: [f32; 4]) -> [f32; 4] {
    if c[3] > 1e-6 {
        [c[0] / c[3], c[1] / c[3], c[2] / c[3], c[3].clamp(0.0, 1.0)]
    } else {
        [0.0, 0.0, 0.0, 0.0]
    }
}

/// One parsed transform function with px/deg-resolved parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TransformFn {
    Translate(f32, f32),
    Scale(f32, f32),
    Rotate(f32),
    Matrix(rs_render::display_list::Affine2),
}

fn transform_lists_match(a: &[TransformFn], b: &[TransformFn]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            matches!(
                (x, y),
                (TransformFn::Translate(..), TransformFn::Translate(..))
                    | (TransformFn::Scale(..), TransformFn::Scale(..))
                    | (TransformFn::Rotate(_), TransformFn::Rotate(_))
                    | (TransformFn::Matrix(_), TransformFn::Matrix(_))
            )
        })
}

fn lerp_fn(a: &TransformFn, b: &TransformFn, t: f32) -> TransformFn {
    match (*a, *b) {
        (TransformFn::Translate(x1, y1), TransformFn::Translate(x2, y2)) => {
            TransformFn::Translate(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t)
        }
        (TransformFn::Scale(x1, y1), TransformFn::Scale(x2, y2)) => {
            TransformFn::Scale(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t)
        }
        (TransformFn::Rotate(a1), TransformFn::Rotate(a2)) => {
            TransformFn::Rotate(a1 + (a2 - a1) * t)
        }
        (TransformFn::Matrix(m1), TransformFn::Matrix(m2)) => {
            TransformFn::Matrix(lerp_matrix(m1, m2, t))
        }
        _ => *a,
    }
}

fn lerp_matrix(
    a: rs_render::display_list::Affine2,
    b: rs_render::display_list::Affine2,
    t: f32,
) -> rs_render::display_list::Affine2 {
    use rs_render::display_list::Affine2;
    Affine2 {
        a: a.a + (b.a - a.a) * t,
        b: a.b + (b.b - a.b) * t,
        c: a.c + (b.c - a.c) * t,
        d: a.d + (b.d - a.d) * t,
        e: a.e + (b.e - a.e) * t,
        f: a.f + (b.f - a.f) * t,
    }
}

/// Compose a transform function list into one matrix (functions
/// apply right-to-left per CSS: `translate(...) scale(...)` means
/// scale first, then translate — compose in list order with
/// `mul` = "self after other").
pub fn transform_list_matrix(list: &[TransformFn]) -> rs_render::display_list::Affine2 {
    use rs_render::display_list::Affine2;
    let mut m = Affine2::IDENTITY;
    for f in list {
        let fm = match *f {
            TransformFn::Translate(x, y) => Affine2 {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                e: x,
                f: y,
            },
            TransformFn::Scale(x, y) => Affine2 {
                a: x,
                b: 0.0,
                c: 0.0,
                d: y,
                e: 0.0,
                f: 0.0,
            },
            TransformFn::Rotate(deg) => {
                let r = deg.to_radians();
                let (s, c) = r.sin_cos();
                Affine2 {
                    a: c,
                    b: s,
                    c: -s,
                    d: c,
                    e: 0.0,
                    f: 0.0,
                }
            }
            TransformFn::Matrix(m) => m,
        };
        m = m.mul(fm);
    }
    m
}

/// Parse a CSS `transform` value (also used for the individual
/// `scale`/`translate`/`rotate` properties by the caller). `%`
/// lengths resolve against the node's own size (x vs width, y vs
/// height). Unparseable functions are dropped (bad CSS never
/// crashes; a dropped function just doesn't apply).
pub fn parse_transform_list(value: &str, own_w: f32, own_h: f32) -> Vec<TransformFn> {
    let mut out = Vec::new();
    let mut rest = value.trim();
    while !rest.is_empty() {
        let Some(open) = rest.find('(') else { break };
        let name = rest[..open].trim().to_ascii_lowercase();
        let Some(close_rel) = rest[open..].find(')') else {
            break;
        };
        let close = open + close_rel;
        let args = &rest[open + 1..close];
        let parts: Vec<&str> = args.split(',').map(|p| p.trim()).collect();
        let len = |s: &str, basis: f32| -> f32 {
            if let Some(p) = s.strip_suffix('%') {
                p.trim().parse::<f32>().unwrap_or(0.0) * basis / 100.0
            } else {
                s.trim()
                    .strip_suffix("px")
                    .unwrap_or(s.trim())
                    .parse()
                    .unwrap_or(0.0)
            }
        };
        let num = |s: &str| s.trim().parse::<f32>().unwrap_or(0.0);
        let angle = |s: &str| -> f32 {
            let s = s.trim();
            if let Some(d) = s.strip_suffix("deg") {
                d.trim().parse().unwrap_or(0.0)
            } else if let Some(r) = s.strip_suffix("rad") {
                r.trim().parse::<f32>().unwrap_or(0.0).to_degrees()
            } else if let Some(t) = s.strip_suffix("turn") {
                t.trim().parse::<f32>().unwrap_or(0.0) * 360.0
            } else {
                s.parse().unwrap_or(0.0)
            }
        };
        match (name.as_str(), parts.as_slice()) {
            ("translate", [x]) => out.push(TransformFn::Translate(len(x, own_w), 0.0)),
            ("translate", [x, y]) => out.push(TransformFn::Translate(len(x, own_w), len(y, own_h))),
            ("translatex", [x]) => out.push(TransformFn::Translate(len(x, own_w), 0.0)),
            ("translatey", [y]) => out.push(TransformFn::Translate(0.0, len(y, own_h))),
            ("scale", [x]) => {
                let v = num(x);
                out.push(TransformFn::Scale(v, v));
            }
            ("scale", [x, y]) => out.push(TransformFn::Scale(num(x), num(y))),
            ("scalex", [x]) => out.push(TransformFn::Scale(num(x), 1.0)),
            ("scaley", [y]) => out.push(TransformFn::Scale(1.0, num(y))),
            ("rotate", [a]) => out.push(TransformFn::Rotate(angle(a))),
            ("matrix", [a, b, c, d, e, f]) => {
                out.push(TransformFn::Matrix(rs_render::display_list::Affine2 {
                    a: num(a),
                    b: num(b),
                    c: num(c),
                    d: num(d),
                    e: num(e),
                    f: num(f),
                }))
            }
            _ => {}
        }
        rest = rest[close + 1..].trim();
    }
    out
}

/// The node's own (pre-ancestor) transform matrix in absolute
/// layout coords: individual properties first (translate, rotate,
/// scale — CSS order), then the `transform` list, all about the
/// transform origin (default: rect center). `anim` supplies the
/// animated transform list when a transition/keyframe overrides
/// `transform` (the individual-property animated values fold in
/// via the same list: the caller passes the effective lists).
pub fn own_matrix(
    _rect: Rect,
    translate: &[TransformFn],
    rotate: &[TransformFn],
    scale: &[TransformFn],
    transform: &[TransformFn],
    origin: (f32, f32),
) -> rs_render::display_list::Affine2 {
    use rs_render::display_list::Affine2;
    let mut m = Affine2::IDENTITY;
    for list in [translate, rotate, scale, transform] {
        m = m.mul(transform_list_matrix(list));
    }
    // About the origin: T(origin) * M * T(-origin).
    let to_origin = Affine2 {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: origin.0,
        f: origin.1,
    };
    let from_origin = Affine2 {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: -origin.0,
        f: -origin.1,
    };
    to_origin.mul(m).mul(from_origin)
}

/// The node's own (origin-relative) matrix for a frame: static
/// style lists, replaced component-wise by any live overrides.
/// `override_matrix` is the cached parse of the static lists
/// (identity when the node has no transforms); overrides are
/// parsed here because they change every frame.
pub fn effective_matrix(
    style: &ComputedStyle,
    rect: Rect,
    overrides: Option<&HashMap<String, AnimValue>>,
    cached: rs_render::display_list::Affine2,
) -> rs_render::display_list::Affine2 {
    let has_override = overrides.is_some_and(|o| {
        ["transform", "scale", "translate", "rotate"]
            .iter()
            .any(|k| o.contains_key(*k))
    });
    if !has_override {
        return cached;
    }
    let pick = |prop: &str, raw: Option<&str>| -> Vec<TransformFn> {
        match overrides.and_then(|o| o.get(prop)) {
            Some(AnimValue::TransformList(l)) => l.clone(),
            Some(AnimValue::Matrix(m)) => vec![TransformFn::Matrix(*m)],
            _ => parse_transform_list(raw.unwrap_or(""), rect.width, rect.height),
        }
    };
    let pick_with = |prop: &str, parse: fn(&str, f32, f32) -> Vec<TransformFn>| match overrides
        .and_then(|o| o.get(prop))
    {
        Some(AnimValue::TransformList(l)) => l.clone(),
        Some(AnimValue::Matrix(m)) => vec![TransformFn::Matrix(*m)],
        _ => parse(
            match prop {
                "translate" => style.translate.as_deref(),
                "rotate" => style.rotate.as_deref(),
                _ => style.scale.as_deref(),
            }
            .unwrap_or(""),
            rect.width,
            rect.height,
        ),
    };
    let translate = pick_with("translate", parse_translate_property);
    let rotate = pick_with("rotate", parse_rotate_property);
    let scale = pick_with("scale", parse_scale_property);
    let transform = pick("transform", style.transform.as_deref());
    own_matrix(
        rect,
        &translate,
        &rotate,
        &scale,
        &transform,
        transform_origin_of(style, rect),
    )
}

/// Parse the `scale:` PROPERTY value (bare numbers, not the
/// `scale()` function): `0.96`, `0.96 0.5`, or percentages
/// (`96%` = 0.96). Function syntax still accepted (lenient).
pub fn parse_scale_property(value: &str, own_w: f32, own_h: f32) -> Vec<TransformFn> {
    let v = value.trim();
    if v.contains('(') {
        return parse_transform_list(v, own_w, own_h);
    }
    if v.is_empty() || v.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    let num = |s: &str, basis: f32| -> f32 {
        let s = s.trim();
        if let Some(p) = s.strip_suffix('%') {
            p.trim().parse::<f32>().unwrap_or(0.0) * basis / 100.0
        } else {
            s.parse::<f32>().unwrap_or(0.0)
        }
    };
    let parts: Vec<&str> = v.split_whitespace().collect();
    match parts.as_slice() {
        [x] => {
            let f = num(x, 1.0);
            vec![TransformFn::Scale(f, f)]
        }
        [x, y] => vec![TransformFn::Scale(num(x, 1.0), num(y, 1.0))],
        _ => Vec::new(),
    }
}

/// Parse the `translate:` PROPERTY value: bare lengths
/// (`10px 20%`, `none`), or function syntax (lenient).
pub fn parse_translate_property(value: &str, own_w: f32, own_h: f32) -> Vec<TransformFn> {
    let v = value.trim();
    if v.contains('(') {
        return parse_transform_list(v, own_w, own_h);
    }
    if v.is_empty() || v.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    let len = |s: &str, basis: f32| -> f32 {
        let s = s.trim();
        if let Some(p) = s.strip_suffix('%') {
            p.trim().parse::<f32>().unwrap_or(0.0) * basis / 100.0
        } else {
            s.strip_suffix("px")
                .unwrap_or(s)
                .trim()
                .parse::<f32>()
                .unwrap_or(0.0)
        }
    };
    let parts: Vec<&str> = v.split_whitespace().collect();
    match parts.as_slice() {
        [x] => vec![TransformFn::Translate(len(x, own_w), 0.0)],
        [x, y] => vec![TransformFn::Translate(len(x, own_w), len(y, own_h))],
        _ => Vec::new(),
    }
}

/// Parse the `rotate:` PROPERTY value: a bare angle (`45deg`,
/// `0.25turn`, `none`), or function syntax (lenient).
pub fn parse_rotate_property(value: &str, own_w: f32, own_h: f32) -> Vec<TransformFn> {
    let v = value.trim();
    if v.contains('(') {
        return parse_transform_list(v, own_w, own_h);
    }
    if v.is_empty() || v.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    let s = v.split_whitespace().next().unwrap_or("");
    let angle = if let Some(d) = s.strip_suffix("deg") {
        d.trim().parse::<f32>().unwrap_or(0.0)
    } else if let Some(r) = s.strip_suffix("rad") {
        r.trim().parse::<f32>().unwrap_or(0.0).to_degrees()
    } else if let Some(t) = s.strip_suffix("turn") {
        t.trim().parse::<f32>().unwrap_or(0.0) * 360.0
    } else {
        s.parse::<f32>().unwrap_or(0.0)
    };
    vec![TransformFn::Rotate(angle)]
}

/// Parse a style's static transform lists into the origin-relative
/// own matrix (identity when nothing is declared).
pub fn style_matrix(style: &ComputedStyle, rect: Rect) -> rs_render::display_list::Affine2 {
    if style.transform.is_none()
        && style.scale.is_none()
        && style.translate.is_none()
        && style.rotate.is_none()
    {
        return rs_render::display_list::Affine2::IDENTITY;
    }
    own_matrix(
        rect,
        &parse_translate_property(
            style.translate.as_deref().unwrap_or(""),
            rect.width,
            rect.height,
        ),
        &parse_rotate_property(
            style.rotate.as_deref().unwrap_or(""),
            rect.width,
            rect.height,
        ),
        &parse_scale_property(
            style.scale.as_deref().unwrap_or(""),
            rect.width,
            rect.height,
        ),
        &parse_transform_list(
            style.transform.as_deref().unwrap_or(""),
            rect.width,
            rect.height,
        ),
        transform_origin_of(style, rect),
    )
}

/// Resolve `transform-origin` (default center). Two-value syntax:
/// keywords left/center/right, top/center/bottom, or lengths/%.
pub fn transform_origin_of(style: &ComputedStyle, rect: Rect) -> (f32, f32) {
    let cx = rect.x + rect.width / 2.0;
    let cy = rect.y + rect.height / 2.0;
    let Some(raw) = &style.transform_origin else {
        return (cx, cy);
    };
    let parts: Vec<&str> = raw.split_whitespace().collect();
    let resolve_x = |p: &str| -> f32 {
        match p {
            "left" => rect.x,
            "right" => rect.x + rect.width,
            "center" => cx,
            _ => {
                if let Some(pct) = p.strip_suffix('%') {
                    rect.x + pct.trim().parse::<f32>().unwrap_or(50.0) * rect.width / 100.0
                } else {
                    rect.x
                        + p.strip_suffix("px")
                            .unwrap_or(p)
                            .trim()
                            .parse()
                            .unwrap_or(rect.width / 2.0)
                }
            }
        }
    };
    let resolve_y = |p: &str| -> f32 {
        match p {
            "top" => rect.y,
            "bottom" => rect.y + rect.height,
            "center" => cy,
            _ => {
                if let Some(pct) = p.strip_suffix('%') {
                    rect.y + pct.trim().parse::<f32>().unwrap_or(50.0) * rect.height / 100.0
                } else {
                    rect.y
                        + p.strip_suffix("px")
                            .unwrap_or(p)
                            .trim()
                            .parse()
                            .unwrap_or(rect.height / 2.0)
                }
            }
        }
    };
    match parts.as_slice() {
        [x] => (resolve_x(x), cy),
        [x, y, ..] => (resolve_x(x), resolve_y(y)),
        _ => (cx, cy),
    }
}

/// Property category an animated value feeds (mirrors the restyle
/// categorizer for the animatable subset).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PropCategory {
    Layout,
    Paint,
    Composite,
}

/// The animatable property set (v1). Anything else flips discretely
/// via `Discrete` if a transition names it (`all` only sweeps this
/// set plus discrete flips for changed props — see
/// `changed_animatable_props`).
pub const ANIMATABLE: &[&str] = &[
    "opacity",
    "transform",
    "scale",
    "translate",
    "rotate",
    "background",
    "background-color",
    "color",
    "width",
    "height",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "border-radius",
    "font-size",
    "letter-spacing",
    "flex-grow",
    "flex-shrink",
];

#[allow(dead_code)]
fn is_animatable(prop: &str) -> bool {
    ANIMATABLE.contains(&prop)
}

/// Extract an animatable value from a computed style. Lengths
/// resolve % against the node's rect (width basis for horizontal
/// props + padding/margin per CSS, height basis for vertical).
/// `basis_w`/`basis_h` are the containing-block-ish sizes the
/// pipeline passes (the node's current rect is the v1 basis —
/// documented simplification).
pub fn value_of(style: &ComputedStyle, prop: &str, rect: Rect) -> Option<AnimValue> {
    let len = |l: Length, basis: f32| -> AnimValue {
        match l {
            Length::Px(v) => AnimValue::LengthPx(v),
            Length::Percent(p) => AnimValue::LengthPx(basis * p / 100.0),
            Length::Auto => AnimValue::LengthPx(0.0),
        }
    };
    Some(match prop {
        "opacity" => AnimValue::Number(style.opacity.clamp(0.0, 1.0)),
        "transform" => AnimValue::TransformList(parse_transform_list(
            style.transform.as_deref().unwrap_or(""),
            rect.width,
            rect.height,
        )),
        "scale" => AnimValue::TransformList(parse_scale_property(
            style.scale.as_deref().unwrap_or(""),
            rect.width,
            rect.height,
        )),
        "translate" => AnimValue::TransformList(parse_translate_property(
            style.translate.as_deref().unwrap_or(""),
            rect.width,
            rect.height,
        )),
        "rotate" => AnimValue::TransformList(parse_rotate_property(
            style.rotate.as_deref().unwrap_or(""),
            rect.width,
            rect.height,
        )),
        "background" | "background-color" => AnimValue::Color(style.background),
        "color" => AnimValue::Color(style.color),
        "border-radius" => AnimValue::LengthPx(style.border_radius[0]),
        "width" => len(style.width, rect.width),
        "height" => len(style.height, rect.height),
        "min-width" => len(style.min_width, rect.width),
        "min-height" => len(style.min_height, rect.height),
        "max-width" => len(style.max_width, rect.width),
        "max-height" => len(style.max_height, rect.height),
        "padding-top" => len(style.padding[0], rect.width),
        "padding-right" => len(style.padding[1], rect.width),
        "padding-bottom" => len(style.padding[2], rect.width),
        "padding-left" => len(style.padding[3], rect.width),
        "margin-top" => len(style.margin[0], rect.width),
        "margin-right" => len(style.margin[1], rect.width),
        "margin-bottom" => len(style.margin[2], rect.width),
        "margin-left" => len(style.margin[3], rect.width),
        "font-size" => AnimValue::LengthPx(style.font_size),
        "letter-spacing" => AnimValue::LengthPx(style.letter_spacing),
        "flex-grow" => AnimValue::Number(style.flex_grow),
        "flex-shrink" => AnimValue::Number(style.flex_shrink),
        _ => return None,
    })
}

/// Value declared for `prop` in a keyframe declaration block
/// (raw text re-parsed into an `AnimValue` against the node).
fn keyframe_value(decls: &[(String, String)], prop: &str, rect: Rect) -> Option<AnimValue> {
    // `background` and `background-color` share the computed field.
    let canon = if prop == "background-color" {
        "background"
    } else {
        prop
    };
    for (name, value) in decls {
        if name == canon || (canon == "background" && name == "background-color") {
            return raw_value(prop, value, rect);
        }
    }
    None
}

/// Parse a raw declaration value into an `AnimValue`.
fn raw_value(prop: &str, value: &str, rect: Rect) -> Option<AnimValue> {
    let v = value.trim();
    Some(match prop {
        "opacity" | "flex-grow" | "flex-shrink" => AnimValue::Number(v.parse().ok()?),
        "transform" => AnimValue::TransformList(parse_transform_list(v, rect.width, rect.height)),
        "scale" => AnimValue::TransformList(parse_scale_property(v, rect.width, rect.height)),
        "translate" => {
            AnimValue::TransformList(parse_translate_property(v, rect.width, rect.height))
        }
        "rotate" => AnimValue::TransformList(parse_rotate_property(v, rect.width, rect.height)),
        "background" | "background-color" | "color" => AnimValue::Color(parse_color(v)?),
        "width" | "min-width" | "max-width" | "padding-left" | "padding-right" | "margin-left"
        | "margin-right" => AnimValue::LengthPx(resolve_len(v, rect.width)),
        "height" | "min-height" | "max-height" => AnimValue::LengthPx(resolve_len(v, rect.height)),
        "padding-top" | "padding-bottom" | "margin-top" | "margin-bottom" => {
            AnimValue::LengthPx(resolve_len(v, rect.width))
        }
        "border-radius" => {
            AnimValue::LengthPx(resolve_len(v.split('/').next().unwrap_or(v), rect.width))
        }
        "font-size" | "letter-spacing" => AnimValue::LengthPx(resolve_len(v, rect.width)),
        _ => AnimValue::Discrete(v.to_string()),
    })
}

fn resolve_len(v: &str, basis: f32) -> f32 {
    let v = v.trim();
    if let Some(p) = v.strip_suffix('%') {
        p.trim().parse::<f32>().unwrap_or(0.0) * basis / 100.0
    } else {
        v.strip_suffix("px")
            .unwrap_or(v)
            .trim()
            .parse()
            .unwrap_or(0.0)
    }
}

/// Write an animated value back into a (cloned) computed style.
/// Only layout/paint props go through here; composite props are
/// consumed by the splice instead.
pub fn apply_value(style: &mut ComputedStyle, prop: &str, value: &AnimValue) {
    match value {
        AnimValue::Number(n) => match prop {
            "opacity" => style.opacity = *n,
            "flex-grow" => style.flex_grow = *n,
            "flex-shrink" => style.flex_shrink = *n,
            _ => {}
        },
        AnimValue::LengthPx(px) => {
            let l = Length::Px(*px);
            match prop {
                "width" => style.width = l,
                "height" => style.height = l,
                "min-width" => style.min_width = l,
                "min-height" => style.min_height = l,
                "max-width" => style.max_width = l,
                "max-height" => style.max_height = l,
                "padding-top" => style.padding[0] = l,
                "padding-right" => style.padding[1] = l,
                "padding-bottom" => style.padding[2] = l,
                "padding-left" => style.padding[3] = l,
                "margin-top" => style.margin[0] = l,
                "margin-right" => style.margin[1] = l,
                "margin-bottom" => style.margin[2] = l,
                "margin-left" => style.margin[3] = l,
                "border-radius" => style.border_radius = [*px; 4],
                "font-size" => style.font_size = *px,
                "letter-spacing" => style.letter_spacing = *px,
                _ => {}
            }
        }
        AnimValue::Color(c) => match prop {
            "background" | "background-color" => style.background = *c,
            "color" => style.color = *c,
            _ => {}
        },
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Transition specs
// ---------------------------------------------------------------------------

/// One `transition:` entry (or a longhand-assembled one).
#[derive(Clone, Debug, PartialEq)]
pub struct TransitionSpec {
    pub property: String,
    pub duration_ms: u64,
    pub delay_ms: u64,
    pub easing: Easing,
}

/// Split on commas at paren depth 0 (cubic-bezier/steps contain
/// commas that must not split entries).
fn split_top_level(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Split a shorthand entry into whitespace tokens, keeping
/// parenthesized groups (cubic-bezier(...), steps(...)) intact.
fn tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth -= 1;
                cur.push(ch);
            }
            c if c.is_whitespace() && depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn parse_time_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(v) = s.strip_suffix("ms") {
        v.trim().parse::<f32>().ok().map(|f| f.max(0.0) as u64)
    } else if let Some(v) = s.strip_suffix('s') {
        v.trim()
            .parse::<f32>()
            .ok()
            .map(|f| (f.max(0.0) * 1000.0) as u64)
    } else {
        None
    }
}

fn is_easing_token(s: &str) -> bool {
    matches!(
        s,
        "linear" | "ease" | "ease-in" | "ease-out" | "ease-in-out"
    ) || s.starts_with("cubic-bezier(")
        || s.starts_with("steps(")
}

/// Parse the effective transition list for a style: the `transition`
/// shorthand entries, with longhands (`transition-property` etc.)
/// overriding per-index (CSS list-repeat semantics collapsed to
/// per-index override — a longhand list shorter than the shorthand
/// leaves the tail entries' components from the shorthand).
pub fn transition_specs(style: &ComputedStyle) -> Vec<TransitionSpec> {
    let mut specs: Vec<TransitionSpec> = Vec::new();
    if let Some(sh) = &style.transition {
        for entry in split_top_level(sh) {
            let mut property: Option<String> = None;
            let mut duration = 0u64;
            let mut delay = 0u64;
            let mut easing = Easing::CubicBezier(0.25, 0.1, 0.25, 1.0);
            let mut times = 0;
            for tok in tokens(&entry) {
                if is_easing_token(&tok) {
                    easing = Easing::parse(&tok);
                } else if let Some(ms) = parse_time_ms(&tok) {
                    if times == 0 {
                        duration = ms;
                    } else {
                        delay = ms;
                    }
                    times += 1;
                } else if property.is_none() {
                    property = Some(tok);
                }
            }
            specs.push(TransitionSpec {
                property: property.unwrap_or_else(|| "all".to_string()),
                duration_ms: duration,
                delay_ms: delay,
                easing,
            });
        }
    }
    // Longhands override per index.
    let props = style
        .transition_property
        .as_deref()
        .map(split_top_level)
        .unwrap_or_default();
    let durs = style
        .transition_duration
        .as_deref()
        .map(split_top_level)
        .unwrap_or_default();
    let delays = style
        .transition_delay
        .as_deref()
        .map(split_top_level)
        .unwrap_or_default();
    let easings = style
        .transition_timing_function
        .as_deref()
        .map(split_top_level)
        .unwrap_or_default();
    if props.is_empty()
        && durs.is_empty()
        && delays.is_empty()
        && easings.is_empty()
        && !specs.is_empty()
    {
        return specs;
    }
    let n = props.len().max(durs.len()).max(specs.len()).max(1);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let base = specs.get(i);
        out.push(TransitionSpec {
            property: props
                .get(i)
                .cloned()
                .or_else(|| base.map(|b| b.property.clone()))
                .unwrap_or_else(|| "all".to_string()),
            duration_ms: durs
                .get(i)
                .and_then(|d| parse_time_ms(d))
                .or_else(|| base.map(|b| b.duration_ms))
                .unwrap_or(0),
            delay_ms: delays
                .get(i)
                .and_then(|d| parse_time_ms(d))
                .or_else(|| base.map(|b| b.delay_ms))
                .unwrap_or(0),
            easing: easings
                .get(i)
                .map(|e| Easing::parse(e))
                .or_else(|| base.map(|b| b.easing))
                .unwrap_or(Easing::CubicBezier(0.25, 0.1, 0.25, 1.0)),
        });
    }
    out
}

/// The spec covering `prop` (exact name wins over `all`; later
/// entries win ties per CSS).
fn spec_for<'a>(specs: &'a [TransitionSpec], prop: &str) -> Option<&'a TransitionSpec> {
    let mut fallback: Option<&TransitionSpec> = None;
    for s in specs {
        if s.property == prop {
            fallback = Some(s);
        } else if s.property == "all" {
            fallback = fallback.or(Some(s));
        }
    }
    // Exact match must beat an earlier `all`: rescan preferring exact.
    for s in specs.iter().rev() {
        if s.property == prop {
            return Some(s);
        }
    }
    fallback
}

// ---------------------------------------------------------------------------
// Running animations
// ---------------------------------------------------------------------------

/// A single in-flight transition on one (node, property).
#[derive(Clone, Debug)]
pub struct ActiveTransition {
    pub node: NodeId,
    pub prop: String,
    pub from: AnimValue,
    pub to: AnimValue,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub easing: Easing,
}

impl ActiveTransition {
    /// Interpolated value at `now_ms` (holds `from` during delay).
    pub fn value_at(&self, now_ms: u64) -> AnimValue {
        if now_ms <= self.start_ms {
            return self.from.clone();
        }
        if self.duration_ms == 0 || now_ms >= self.start_ms + self.duration_ms {
            return self.to.clone();
        }
        let t = (now_ms - self.start_ms) as f32 / self.duration_ms as f32;
        self.from.lerp(&self.to, self.easing.apply(t))
    }

    pub fn finished(&self, now_ms: u64) -> bool {
        now_ms >= self.start_ms + self.duration_ms
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillMode {
    None,
    Forwards,
    Backwards,
    Both,
}

/// A running `@keyframes` animation on one node, with per-property
/// stop tables built at start (missing 0%/100% endpoints synthesized
/// from the node's computed style at start time).
#[derive(Clone, Debug)]
pub struct ActiveAnimation {
    pub node: NodeId,
    /// prop -> sorted (offset, value) stops.
    pub tracks: HashMap<String, Vec<(f32, AnimValue)>>,
    pub start_ms: u64,
    pub delay_ms: u64,
    pub duration_ms: u64,
    pub iterations: f32, // f32::INFINITY for `infinite`
    pub direction: Direction,
    pub fill: FillMode,
    pub easing: Easing,
}

impl ActiveAnimation {
    /// Raw iteration-local progress (0..=1) at `now`, plus which
    /// phase we're in. `None` = animation over and not filling.
    fn progress_at(&self, now_ms: u64) -> Option<f32> {
        let active_start = self.start_ms + self.delay_ms;
        if now_ms < active_start {
            // Delay phase: backwards/both fill shows iteration 0's start.
            return match self.fill {
                FillMode::Backwards | FillMode::Both => Some(self.directional(0.0, 0)),
                _ => None,
            };
        }
        let elapsed = (now_ms - active_start) as f32;
        // Zero-duration (the reduced-motion end-state recording):
        // the animation is already at its end regardless of fill.
        // `dur.max(1)` below would otherwise sample ~t=0 — the
        // START frame — which is the exact opposite of the intent.
        if self.duration_ms == 0 {
            let (iter, local) = end_progress(self.iterations);
            return Some(self.directional(local, iter));
        }
        let dur = self.duration_ms.max(1) as f32;
        let total = self.iterations * dur;
        if self.iterations.is_finite() && elapsed >= total {
            return match self.fill {
                FillMode::Forwards | FillMode::Both => {
                    let (iter, local) = end_progress(self.iterations);
                    Some(self.directional(local, iter))
                }
                _ => None,
            };
        }
        let iter = (elapsed / dur).floor();
        let local = (elapsed - iter * dur) / dur;
        Some(self.directional(local, iter as u32))
    }

    fn directional(&self, local: f32, iter: u32) -> f32 {
        match self.direction {
            Direction::Normal => local,
            Direction::Reverse => 1.0 - local,
            Direction::Alternate => {
                if iter.is_multiple_of(2) {
                    local
                } else {
                    1.0 - local
                }
            }
            Direction::AlternateReverse => {
                if iter.is_multiple_of(2) {
                    1.0 - local
                } else {
                    local
                }
            }
        }
    }

    pub fn finished(&self, now_ms: u64) -> bool {
        if !self.iterations.is_finite() {
            return false;
        }
        now_ms >= self.start_ms + self.delay_ms + (self.iterations * self.duration_ms as f32) as u64
    }

    /// All property values at `now` (`None` entries = not applying).
    pub fn values_at(&self, now_ms: u64, out: &mut HashMap<String, AnimValue>) {
        let Some(p) = self.progress_at(now_ms) else {
            return;
        };
        for (prop, stops) in &self.tracks {
            if let Some(v) = sample_track(stops, p, self.easing) {
                out.insert(prop.clone(), v);
            }
        }
    }
}

/// (final iteration index, local progress) for a finite iteration
/// count after it completes: exactly `n` iterations of 1.0 lands at
/// iteration n-1 local 1.0; fractional counts land mid-iteration.
fn end_progress(iterations: f32) -> (u32, f32) {
    if iterations <= 0.0 {
        return (0, 0.0);
    }
    let whole = iterations.floor();
    let frac = iterations - whole;
    if frac <= 1e-6 && whole >= 1.0 {
        ((whole - 1.0) as u32, 1.0)
    } else {
        (whole as u32, frac)
    }
}

fn sample_track(stops: &[(f32, AnimValue)], p: f32, easing: Easing) -> Option<AnimValue> {
    if stops.is_empty() {
        return None;
    }
    if p <= stops.first().unwrap().0 {
        return Some(stops.first().unwrap().1.clone());
    }
    if p >= stops.last().unwrap().0 {
        return Some(stops.last().unwrap().1.clone());
    }
    for w in stops.windows(2) {
        let (o1, v1) = &w[0];
        let (o2, v2) = &w[1];
        if p >= *o1 && p <= *o2 {
            let span = (o2 - o1).max(1e-9);
            let t = ((p - o1) / span).clamp(0.0, 1.0);
            return Some(v1.lerp(v2, easing.apply(t)));
        }
    }
    Some(stops.last().unwrap().1.clone())
}

// ---------------------------------------------------------------------------
// Engine state (owned by the pipeline)
// ---------------------------------------------------------------------------

/// Everything M7 animation state lives in one place so the pipeline
/// can tick it as one unit. Cancellation = removing entries (node
/// removal prunes by node id).
#[derive(Clone, Debug, Default)]
pub struct AnimEngine {
    transitions: Vec<ActiveTransition>,
    /// Keyframe animations by node (one per node: a new animation
    /// name replaces the old, per CSS `animation-name` change).
    animations: HashMap<NodeId, ActiveAnimation>,
    /// Manual reduced-motion flag (winit 0.30 exposes no OS API —
    /// verified by grep; the platform may add one later). When on,
    /// transitions/animations jump straight to their end values.
    pub reduced_motion: bool,
}

impl AnimEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// True while any transition or keyframe animation still has
    /// unfinished work at `now_ms`. Entries that are finished but
    /// keep applying an end state (forwards/both fill) do NOT
    /// count: their values are stable, so waking the platform for
    /// them would burn a vsync loop recomposing identical frames.
    /// A finished transition still in the vec (not yet ticked past
    /// its end) counts until the next tick retires it — correct,
    /// since its end value has not been applied yet.
    pub fn is_active_at(&self, now_ms: u64) -> bool {
        self.transitions.iter().any(|t| !t.finished(now_ms))
            || self.animations.values().any(|a| !a.finished(now_ms))
    }

    /// Live animation count (transitions + keyframe animations) —
    /// the leak check after node removal.
    pub fn live_count(&self) -> usize {
        self.transitions.len() + self.animations.len()
    }

    pub fn set_reduced_motion(&mut self, on: bool) {
        self.reduced_motion = on;
    }

    /// Drop every animation touching `node` (removal cancellation).
    pub fn cancel_node(&mut self, node: NodeId) {
        self.transitions.retain(|t| t.node != node);
        self.animations.remove(&node);
    }

    /// Prune animations whose nodes are gone (caller passes the
    /// liveness predicate — the pipeline knows the arena).
    pub fn retain_alive(&mut self, alive: impl Fn(NodeId) -> bool) {
        self.transitions.retain(|t| alive(t.node));
        self.animations.retain(|n, _| alive(*n));
    }

    /// Start transitions for every animatable property that changed
    /// between `old` and `new` on `node`, per the NEW style's
    /// transition list (`transition` resolves against the
    /// after-change style per spec). Interruption: `current` is the
    /// node's live override map — a retarget starts from the value
    /// currently on screen. Reduced motion completes instantly
    /// (no entry recorded; the caller applies the end state because
    /// the style map already holds it).
    #[allow(clippy::too_many_arguments)]
    pub fn start_transitions_for(
        &mut self,
        node: NodeId,
        old: &ComputedStyle,
        new: &ComputedStyle,
        rect: Rect,
        now_ms: u64,
        current: &HashMap<String, AnimValue>,
    ) {
        if self.reduced_motion {
            return;
        }
        let specs = transition_specs(new);
        if specs.is_empty() {
            return;
        }
        for prop in ANIMATABLE {
            let ov = value_of(old, prop, rect);
            let nv = value_of(new, prop, rect);
            let (Some(ov), Some(nv)) = (ov, nv) else {
                continue;
            };
            if ov == nv {
                continue;
            }
            let Some(spec) = spec_for(&specs, prop) else {
                continue;
            };
            // Installed transition replaced wholesale (interruption
            // starts from the live value below).
            self.transitions
                .retain(|t| !(t.node == node && t.prop == *prop));
            if spec.duration_ms == 0 {
                continue; // instant: style map already carries `new`
            }
            let from = current.get(*prop).cloned().unwrap_or(ov);
            self.transitions.push(ActiveTransition {
                node,
                prop: (*prop).to_string(),
                from,
                to: nv,
                start_ms: now_ms + spec.delay_ms,
                duration_ms: spec.duration_ms,
                easing: spec.easing,
            });
        }
    }

    /// (Re)build the node's keyframe animation from its style +
    /// the stylesheet's `@keyframes`. Called on mount and whenever
    /// the node's animation longhands change. A missing rule or a
    /// `none` name stops the animation (entries removed).
    pub fn sync_animation(
        &mut self,
        node: NodeId,
        style: &ComputedStyle,
        keyframes: &[KeyframesRule],
        rect: Rect,
        now_ms: u64,
        previous_name: Option<&str>,
    ) {
        let (name, dur_ms, delay_ms, easing, iterations, direction, fill) = animation_params(style);
        let Some(name) = name else {
            self.animations.remove(&node);
            return;
        };
        // Restart only on name change or fresh start; a pure
        // restyle that keeps the same animation running (e.g. a
        // class elsewhere changing color) must not restart it.
        if previous_name == Some(name.as_str()) && self.animations.contains_key(&node) {
            return;
        }
        let Some(rule) = keyframes.iter().find(|k| k.name == name) else {
            self.animations.remove(&node);
            return;
        };
        if self.reduced_motion {
            // Jump to end: record a finished animation so the final
            // keyframe state applies once through the normal tick.
            // Simplest correct behavior: don't record; the end
            // state equals the style's own values only when the
            // keyframe end matches computed — NOT guaranteed. So
            // record with zero duration at the end progress.
            let tracks = build_tracks(rule, style, rect);
            self.animations.insert(
                node,
                ActiveAnimation {
                    node,
                    tracks,
                    start_ms: now_ms,
                    delay_ms: 0,
                    duration_ms: 0,
                    iterations: 1.0,
                    direction,
                    fill: FillMode::Both,
                    easing,
                },
            );
            return;
        }
        let tracks = build_tracks(rule, style, rect);
        self.animations.insert(
            node,
            ActiveAnimation {
                node,
                tracks,
                start_ms: now_ms,
                delay_ms,
                duration_ms: dur_ms,
                iterations,
                direction,
                fill,
                easing,
            },
        );
    }

    /// Stop keyframe animations entirely (reduced-motion toggled
    /// on mid-flight: running animations clear so nothing keeps
    /// moving; their end state snaps via the next style diff).
    pub fn stop_all(&mut self) {
        self.transitions.clear();
        self.animations.clear();
    }

    /// Current interpolated overrides at `now_ms`, grouped by node:
    /// node -> prop -> value. Finished transitions are retired
    /// (their end value == the style map's value by construction);
    /// finished keyframe animations retire unless filling forwards.
    pub fn tick(&mut self, now_ms: u64) -> HashMap<NodeId, HashMap<String, AnimValue>> {
        let mut out: HashMap<NodeId, HashMap<String, AnimValue>> = HashMap::new();
        let mut i = 0;
        while i < self.transitions.len() {
            let t = &self.transitions[i];
            let v = t.value_at(now_ms);
            out.entry(t.node).or_default().insert(t.prop.clone(), v);
            if t.finished(now_ms) {
                self.transitions.remove(i);
            } else {
                i += 1;
            }
        }
        let finished_nodes: Vec<NodeId> = self
            .animations
            .iter()
            .filter(|(_, a)| a.finished(now_ms) && a.fill == FillMode::None)
            .map(|(n, _)| *n)
            .collect();
        for (node, anim) in &self.animations {
            let mut values = HashMap::new();
            anim.values_at(now_ms, &mut values);
            if !values.is_empty() {
                out.entry(*node).or_default().extend(values);
            }
        }
        for n in finished_nodes {
            self.animations.remove(&n);
        }
        out
    }
}

/// Resolve the effective `animation` shorthand + longhands into
/// (name, duration, delay, easing, iterations, direction, fill).
/// Longhands override the shorthand per component.
pub fn animation_name_of(style: &ComputedStyle) -> Option<String> {
    animation_params(style).0
}

pub fn animation_params(
    style: &ComputedStyle,
) -> (Option<String>, u64, u64, Easing, f32, Direction, FillMode) {
    let mut name: Option<String> = None;
    let mut dur = 0u64;
    let mut delay = 0u64;
    let mut easing = Easing::CubicBezier(0.25, 0.1, 0.25, 1.0);
    let mut iterations = 1.0f32;
    let mut direction = Direction::Normal;
    let mut fill = FillMode::None;
    if let Some(sh) = style.animation.as_deref()
        && !sh.trim().is_empty()
        && sh.trim() != "none"
    {
        let first = split_top_level(sh).into_iter().next().unwrap_or_default();
        for tok in tokens(&first) {
            let low = tok.to_ascii_lowercase();
            match low.as_str() {
                "infinite" => iterations = f32::INFINITY,
                "normal" => direction = Direction::Normal,
                "reverse" => direction = Direction::Reverse,
                "alternate" => direction = Direction::Alternate,
                "alternate-reverse" => direction = Direction::AlternateReverse,
                "none" => {}
                "forwards" => fill = FillMode::Forwards,
                "backwards" => fill = FillMode::Backwards,
                "both" => fill = FillMode::Both,
                _ if is_easing_token(&low) => easing = Easing::parse(&tok),
                _ if parse_time_ms(&tok).is_some() => {
                    // First time token = duration, second = delay.
                    // Track loosely: assign duration if unset else delay.
                    if dur == 0 {
                        dur = parse_time_ms(&tok).unwrap();
                    } else {
                        delay = parse_time_ms(&tok).unwrap();
                    }
                }
                _ if tok.parse::<f32>().is_ok() => {
                    iterations = tok.parse().unwrap_or(1.0);
                }
                _ => name = Some(tok),
            }
        }
    }
    if let Some(n) = &style.animation_name
        && !n.trim().is_empty()
    {
        name = Some(n.trim().to_string());
    }
    if let Some(d) = &style.animation_duration
        && let Some(ms) = parse_time_ms(d)
    {
        dur = ms;
    }
    if let Some(d) = &style.animation_delay
        && let Some(ms) = parse_time_ms(d)
    {
        delay = ms;
    }
    if let Some(e) = &style.animation_timing_function {
        easing = Easing::parse(e);
    }
    if let Some(i) = &style.animation_iteration_count {
        let t = i.trim();
        iterations = if t == "infinite" {
            f32::INFINITY
        } else {
            t.parse().unwrap_or(1.0)
        };
    }
    if let Some(d) = &style.animation_direction {
        direction = match d.trim() {
            "reverse" => Direction::Reverse,
            "alternate" => Direction::Alternate,
            "alternate-reverse" => Direction::AlternateReverse,
            _ => Direction::Normal,
        };
    }
    if let Some(f) = &style.animation_fill_mode {
        fill = match f.trim() {
            "forwards" => FillMode::Forwards,
            "backwards" => FillMode::Backwards,
            "both" => FillMode::Both,
            _ => FillMode::None,
        };
    }
    if name.as_deref() == Some("none") {
        name = None;
    }
    (name, dur, delay, easing, iterations, direction, fill)
}

/// Build per-property stop tracks from a `@keyframes` rule.
/// Properties not animatable are dropped; missing 0%/100% stops are
/// synthesized from the node's computed style (spec behavior).
fn build_tracks(
    rule: &KeyframesRule,
    style: &ComputedStyle,
    rect: Rect,
) -> HashMap<String, Vec<(f32, AnimValue)>> {
    // prop -> offset -> value (later declarations at same offset win)
    let mut per_prop: HashMap<String, Vec<(f32, AnimValue)>> = HashMap::new();
    for (offset, decls) in &rule.stops {
        let plain: Vec<(String, String)> = decls
            .iter()
            .map(|d| (d.name.clone(), d.value.clone()))
            .collect();
        for prop in ANIMATABLE {
            if let Some(v) = keyframe_value(&plain, prop, rect) {
                let entry = per_prop.entry((*prop).to_string()).or_default();
                if let Some(slot) = entry.iter_mut().find(|(o, _)| *o == *offset) {
                    slot.1 = v;
                } else {
                    entry.push((*offset, v));
                }
            }
        }
    }
    let mut tracks = HashMap::new();
    for (prop, mut stops) in per_prop {
        stops.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let base = value_of(style, &prop, rect);
        if let Some(base) = &base {
            if !stops.iter().any(|(o, _)| *o <= 0.0) {
                stops.insert(0, (0.0, base.clone()));
            }
            if !stops.iter().any(|(o, _)| *o >= 1.0) {
                stops.push((1.0, base.clone()));
            }
        }
        tracks.insert(prop, stops);
    }
    tracks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_known_values() {
        // CSS spec reference points.
        let ease = Easing::parse("ease");
        assert!((ease.apply(0.0) - 0.0).abs() < 1e-6);
        assert!((ease.apply(1.0) - 1.0).abs() < 1e-6);
        // ease at x=0.5 ≈ 0.8024 (well-known spec curve value).
        assert!(
            (ease.apply(0.5) - 0.8024).abs() < 0.01,
            "ease(0.5)={}",
            ease.apply(0.5)
        );
        let ease_in = Easing::parse("ease-in");
        assert!(
            (ease_in.apply(0.5) - 0.3153).abs() < 0.01,
            "ease-in(0.5)={}",
            ease_in.apply(0.5)
        );
        let ease_out = Easing::parse("ease-out");
        assert!(
            (ease_out.apply(0.5) - 0.6847).abs() < 0.01,
            "ease-out(0.5)={}",
            ease_out.apply(0.5)
        );
        let ease_in_out = Easing::parse("ease-in-out");
        assert!((ease_in_out.apply(0.5) - 0.5).abs() < 1e-4);
        // Symmetric custom curve passes through (0.5, 0.5).
        let sym = Easing::parse("cubic-bezier(0.3, 0.2, 0.7, 0.8)");
        assert!((sym.apply(0.5) - 0.5).abs() < 1e-4);
        // Overshooting y is legal and must be honored.
        let spring = Easing::parse("cubic-bezier(0.3, 1.8, 0.3, 1.0)");
        assert!(
            spring.apply(0.3) > 1.0,
            "spring overshoot: {}",
            spring.apply(0.3)
        );
        // x components clamp to 0..=1.
        let clamped = Easing::parse("cubic-bezier(-2, 0, 5, 1)");
        assert_eq!(clamped, Easing::CubicBezier(0.0, 0.0, 1.0, 1.0));
        // Monotonic non-decreasing outputs for ease-in-out.
        let mut prev = 0.0;
        for i in 0..=20 {
            let y = ease_in_out.apply(i as f32 / 20.0);
            assert!(y >= prev - 1e-6, "non-monotonic at {i}: {y} < {prev}");
            prev = y;
        }
    }

    #[test]
    fn easing_steps() {
        let end = Easing::parse("steps(4)");
        assert_eq!(end.apply(0.0), 0.0);
        assert_eq!(end.apply(0.24), 0.0);
        assert_eq!(end.apply(0.25), 0.25);
        assert_eq!(end.apply(0.99), 0.75);
        assert_eq!(end.apply(1.0), 1.0);
        let start = Easing::parse("steps(4, jump-start)");
        assert_eq!(start.apply(0.0), 0.25);
        assert_eq!(start.apply(0.99), 1.0);
    }

    #[test]
    fn color_interpolation_is_premultiplied() {
        // Opaque red -> transparent blue: premultiplied midpoint is
        // half-alpha RED (hue preserved), not purple.
        let red = AnimValue::Color([1.0, 0.0, 0.0, 1.0]);
        let blue_t = AnimValue::Color([0.0, 0.0, 1.0, 0.0]);
        let mid = red.lerp(&blue_t, 0.5);
        let AnimValue::Color(c) = mid else {
            panic!("color expected")
        };
        assert!((c[0] - 1.0).abs() < 1e-5, "r={c:?}");
        assert!(
            c[2].abs() < 1e-5,
            "b should be 0 after unpremultiply: {c:?}"
        );
        assert!((c[3] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn transform_component_and_matrix_fallback() {
        let a = AnimValue::TransformList(vec![TransformFn::Scale(1.0, 1.0)]);
        let b = AnimValue::TransformList(vec![TransformFn::Scale(0.5, 0.5)]);
        let mid = a.lerp(&b, 0.5);
        assert_eq!(
            mid,
            AnimValue::TransformList(vec![TransformFn::Scale(0.75, 0.75)])
        );
        // Mismatched lists fall back to matrix lerp.
        let c = AnimValue::TransformList(vec![TransformFn::Translate(10.0, 0.0)]);
        let m = a.lerp(&c, 0.5);
        let AnimValue::Matrix(mat) = m else {
            panic!("matrix expected")
        };
        assert!((mat.e - 5.0).abs() < 1e-5, "e={}", mat.e);
        assert!((mat.a - 1.0).abs() < 1e-5);
    }

    #[test]
    fn discrete_flips_at_half() {
        let a = AnimValue::Number(1.0);
        let b = AnimValue::Color([1.0, 0.0, 0.0, 1.0]);
        assert_eq!(a.lerp(&b, 0.4), a);
        assert_eq!(a.lerp(&b, 0.6), b);
    }

    #[test]
    fn keyframe_progress_directions_and_fill() {
        let mut anim = ActiveAnimation {
            node: crate::node::NodeId::new(0, 0),
            tracks: HashMap::new(),
            start_ms: 0,
            delay_ms: 100,
            duration_ms: 1000,
            iterations: 2.0,
            direction: Direction::Alternate,
            fill: FillMode::Both,
            easing: Easing::Linear,
        };
        // Delay + backwards fill: iteration 0 start (normal dir) = 0.
        assert_eq!(anim.progress_at(50), Some(0.0));
        // t=600ms into active: iter 0, local 0.6.
        assert!((anim.progress_at(700).unwrap() - 0.6).abs() < 1e-6);
        // t=1600: iter 1 reversed: local 0.6 -> 0.4.
        assert!((anim.progress_at(1700).unwrap() - 0.4).abs() < 1e-6);
        // After 2 iterations with forwards fill (Both): ends at
        // iteration 1 local 1.0 reversed = 0.0.
        assert_eq!(anim.progress_at(5000), Some(0.0));
        anim.fill = FillMode::None;
        assert_eq!(anim.progress_at(5000), None);
        let _ = &mut anim;
    }
}
