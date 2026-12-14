//! CSS parsing via lightningcss (spec §5/§8 — grammar is *not*
//! hand-rolled).
//!
//! Output is fully owned (`'static` via lightningcss's `into_owned`):
//! selector lists keep their lightningcss/`parcel_selectors` form and
//! are matched in `rs-layout` (see there for why the `Element` adapter
//! lives in the crate that owns the node tree). Declarations are
//! flattened to `(name, value)` text pairs *after* lightningcss has
//! validated/normalized them — the cascade then only deals with
//! specificity/order, and `ComputedStyle::apply_declaration` handles
//! the interpreted subset.
//!
//! **Never crash on bad CSS:** parsing runs with `error_recovery`, all
//! warnings are collected with file/line, and parse failures degrade
//! to "no rules" plus a warning. Unknown property names warn at the
//! rule's location and are kept (they may be custom properties or a
//! property a later milestone interprets).

use std::sync::{Arc, RwLock};

use lightningcss::declaration::DeclarationBlock;
use lightningcss::error::Error as CssError;
use lightningcss::printer::PrinterOptions;
use lightningcss::rules::CssRule;
use lightningcss::selector::{Component, PseudoClass, Selector};
use lightningcss::stylesheet::ParserOptions;
use lightningcss::stylesheet::StyleSheet;
use lightningcss::values::ident::Ident;
use lightningcss::values::string::CowArcStr;

use crate::computed::ComputedStyle;

/// Properties RuSS interprets at M2 (everything `apply_declaration`
/// matches). A property lightningcss knows but this list doesn't is
/// *accepted silently* if it is in [`KNOWN_BUT_UNINTERPRETED`] and
/// warned about otherwise — lightningcss itself accepts the full CSS
/// property set, so an unknown-to-RuSS name is almost always a typo.
const INTERPRETED: &[&str] = &[
    "display",
    "flex-direction",
    "justify-content",
    "align-items",
    "align-self",
    "gap",
    "row-gap",
    "column-gap",
    "width",
    "height",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "margin",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border",
    "border-width",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "border-color",
    "border-radius",
    "background",
    "background-color",
    "color",
    "font-size",
    "font-weight",
    "font-family",
    "line-height",
    "text-align",
    "letter-spacing",
    "opacity",
    "position",
    "box-sizing",
    "overflow",
    "overflow-x",
    "overflow-y",
    "flex-grow",
    "flex-shrink",
    "flex-basis",
    "flex",
    "flex-wrap",
    "align-content",
    "inset",
    "top",
    "right",
    "bottom",
    "left",
    "grid-template-columns",
    "grid-template-rows",
    "box-shadow",
    "transform",
    "transform-origin",
    "scale",
    "translate",
    "rotate",
    "transition",
    "transition-property",
    "transition-duration",
    "transition-timing-function",
    "transition-delay",
    "animation",
    "animation-name",
    "animation-duration",
    "animation-timing-function",
    "animation-delay",
    "animation-iteration-count",
    "animation-direction",
    "animation-fill-mode",
];

/// Real CSS properties whose values are preserved by the cascade but
/// not interpreted until a later milestone (grid tracks land with the
/// grid pass; gradients/shadows with paint). No warning.
const KNOWN_BUT_UNINTERPRETED: &[&str] = &[
    "grid-row",
    "background-image",
    "background-size",
    "background-position",
    "cursor",
    "user-select",
    "pointer-events",
    "visibility",
    "z-index",
    "font-style",
    "text-decoration",
    "white-space",
    "word-break",
];

fn is_known(name: &str) -> bool {
    INTERPRETED.contains(&name) || KNOWN_BUT_UNINTERPRETED.contains(&name)
}

/// A stylesheet-level problem: source location + message. RuSS never
/// fails closed on CSS input — warnings are data, not errors.
/// Severity of a [`CssWarning`] (M4 two-level definition): `Warning`
/// = logged, stylesheet still applies (unknown property, recovered
/// rule). `Error` = unparseable/broken file: the app keeps the last
/// good stylesheet and shows the error overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CssLevel {
    #[default]
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CssWarning {
    /// Warning vs error level (M4).
    pub level: CssLevel,
    pub filename: String,
    /// 1-based line (lightningcss reports 0-based; we normalize so
    /// humans and editors land on the right line).
    pub line: u32,
    pub column: u32,
    pub message: String,
}

impl std::fmt::Display for CssWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.level == CssLevel::Error {
            write!(
                f,
                "{}:{}:{}: error: {}",
                self.filename, self.line, self.column, self.message
            )
        } else {
            write!(
                f,
                "{}:{}:{}: {}",
                self.filename, self.line, self.column, self.message
            )
        }
    }
}

/// One parsed style rule: **one** selector (selector lists are
/// split at parse time, m2.1 — see `push_style_rule`) in
/// lightningcss form for `parcel_selectors` matching, plus flattened
/// declarations in source order. `order` is the source position of
/// the originating rule, used for cascade ties (later wins at equal
/// specificity); split siblings share it.
#[derive(Clone, Debug)]
pub struct StyleRuleOwned {
    pub selectors: lightningcss::selector::SelectorList<'static>,
    pub declarations: Vec<Declaration>,
    pub order: u32,
    /// 1-based source line of the rule (for warnings).
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}

/// One `@keyframes` block (M7): name + (offset, declarations)
/// stops, offsets in 0..=1 (`from`=0, `to`=1).
#[derive(Clone, Debug)]
pub struct KeyframesRule {
    pub name: String,
    pub stops: Vec<(f32, Vec<Declaration>)>,
}

/// Parse a stylesheet. Never panics/errors on bad input: on total
/// parse failure returns no rules and one warning.
pub fn parse_stylesheet(
    code: &str,
    filename: &str,
) -> (Vec<StyleRuleOwned>, Vec<CssWarning>, Vec<KeyframesRule>) {
    parse_stylesheet_inner(code, filename, false)
}

fn parse_stylesheet_inner(
    code: &str,
    filename: &str,
    css_modules: bool,
) -> (Vec<StyleRuleOwned>, Vec<CssWarning>, Vec<KeyframesRule>) {
    let warnings = Arc::new(RwLock::new(Vec::new()));
    let options = ParserOptions {
        filename: filename.to_string(),
        error_recovery: true,
        warnings: Some(Arc::clone(&warnings)),
        // Scoped styles (M8.1) parse with css_modules enabled so
        // lightningcss recognizes `:global(...)`; the css-modules
        // Config is never used for printing (renaming happens at
        // print time in lightningcss, and we never print sheets),
        // so author's class names stay verbatim.
        css_modules: css_modules.then(lightningcss::css_modules::Config::default),
        ..Default::default()
    };

    let sheet = match StyleSheet::parse(code, options) {
        Ok(s) => s,
        Err(e) => {
            return (
                Vec::new(),
                vec![CssWarning {
                    level: CssLevel::Error,
                    filename: filename.to_string(),
                    line: e.loc.as_ref().map_or(1, |l| l.line + 1),
                    column: e.loc.as_ref().map_or(1, |l| l.column),
                    message: format!("stylesheet parse failed: {e}"),
                }],
                Vec::new(),
            );
        }
    };
    // Owned: sever the borrow of `code` (lightningcss `into_owned`).
    let sheet: StyleSheet<'static> = static_self::IntoOwned::into_owned(sheet);

    let mut out: Vec<CssWarning> = warnings
        .read()
        .map(|ws| {
            ws.iter()
                .map(|w| warning_from(w, filename))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let mut rules = Vec::new();
    let mut keyframes = Vec::new();
    collect_rules(
        &sheet.rules.0,
        filename,
        &mut rules,
        &mut out,
        &mut keyframes,
    );
    (rules, out, keyframes)
}

/// Stable per-component scope id (M8.1): `rs-<name-lower>-<16hex>`
/// where the hex is FNV-1a-64 over the normalized source path +
/// component name. Path separators are normalized (`\` → `/`)
/// *before* hashing, so the id is identical on Windows and Linux
/// for the same source file (snapshot/CI parity across platforms).
/// The macro computes the same value from the invocation span's
/// file (design §D4).
pub fn scope_id_for(path: &str, component_name: &str) -> String {
    let normalized = path.replace('\\', "/");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in normalized
        .as_bytes()
        .iter()
        .chain(b"\n")
        .chain(component_name.as_bytes())
    {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("rs-{}-{:016x}", component_name.to_lowercase(), hash)
}

/// Parse `code` as a component-scoped stylesheet (M8.1):
/// every compound selector in every rule gains `.<scope_id>`
/// (including after combinators), `:not()`/`:is()`/`:where()`
/// interiors are left untouched, `*` becomes `*.rs-…`, selector
/// lists are scoped per selector (lists are already split at
/// parse time), and `:global(...)` escapes scoping unscattered
/// (its components are spliced in place of the pseudo-class —
/// the matcher would never match a leftover `:global()`, and a
/// scoped class must not land on the global compound).
///
/// `@keyframes` are renamed `<name>@<scope_id>` and references in
/// `animation-name` / the `animation` shorthand are rewritten to
/// match, so two components may both define `@keyframes pulse`
/// without colliding (design gap 1).
///
/// The scope class is a real class component: specificity rises
/// by (0,1,0) per compound, so scoped rules beat global rules of
/// equal authoring — documented behavior (design gap 5).
pub fn scope_stylesheet(
    code: &str,
    filename: &str,
    scope_id: &str,
) -> (Vec<StyleRuleOwned>, Vec<CssWarning>, Vec<KeyframesRule>) {
    let (mut rules, warnings, mut keyframes) = parse_stylesheet_inner(code, filename, true);
    let scope_class = Component::Class(Ident(CowArcStr::from(scope_id.to_string())));
    for rule in &mut rules {
        for sel in rule.selectors.0.iter_mut() {
            *sel = scope_selector(sel.clone(), &scope_class);
        }
    }
    // Rename keyframes + declaration references (only names this
    // stylesheet actually defines; unknown names pass through,
    // matching CSS's "missing @keyframes = inert" rule).
    let rename: std::collections::HashMap<String, String> = keyframes
        .iter()
        .map(|k| (k.name.clone(), format!("{}@{}", k.name, scope_id)))
        .collect();
    for kf in &mut keyframes {
        if let Some(new) = rename.get(&kf.name) {
            kf.name = new.clone();
        }
    }
    if !rename.is_empty() {
        for rule in &mut rules {
            for decl in &mut rule.declarations {
                if decl.name == "animation-name" || decl.name == "animation" {
                    decl.value = rename_animation_refs(&decl.value, &rename);
                }
            }
        }
    }
    (rules, warnings, keyframes)
}

/// Rewrite animation-name tokens that match a renamed keyframe.
/// Values are flattened declaration text (`pulse 1s ease-in`,
/// `pulse, spin 2s`): a token is a maximal run outside
/// parentheses at top level; only whole tokens equal to a defined
/// name are replaced (timing/duration tokens never equal a bare
/// keyframe name in practice, and `none`/`initial` pass through
/// because they are not defined names here).
fn rename_animation_refs(
    value: &str,
    rename: &std::collections::HashMap<String, String>,
) -> String {
    let mut out = String::with_capacity(value.len());
    let mut depth = 0i32;
    let mut tok_start: Option<usize> = None;
    let bytes = value.as_bytes();
    let flush = |out: &mut String, start: usize, end: usize| {
        let tok = &value[start..end];
        match rename.get(tok) {
            Some(new) => out.push_str(new),
            None => out.push_str(tok),
        }
    };
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b',' | b' ' | b'\t' | b'\n' => {
                if depth == 0
                    && let Some(s) = tok_start.take()
                {
                    flush(&mut out, s, i);
                }
                out.push(bytes[i] as char);
                i += 1;
            }
            _ => {
                if depth == 0 && tok_start.is_none() {
                    tok_start = Some(i);
                }
                i += 1;
            }
        }
    }
    if let Some(s) = tok_start {
        flush(&mut out, s, value.len());
    }
    out
}

/// Scoped rewrite of one selector. Storage is match order
/// (rightmost compound first; within a compound, components are
/// kept in parse order — so the scope class belongs at the END
/// of a compound's run in storage *before* that compound's
/// combinator, except that lightningcss serializes a compound
/// with a pseudo-class first... in practice the builder's
/// `build` reorders simple selectors within a compound by its
/// own cost rules; what matters for matching/specificity is
/// that the scope class lands in the right compound. We rebuild
/// via `Selector::from(vec)` with components in MATCH order,
/// which the builder treats as parse order — i.e. the reverse:
/// the builder's output storage is the reverse of its input
/// compound order. So: feed compounds in reverse (leftmost
/// storage-compound first), each compound's components
/// reversed as well, and the builder re-derives storage.
/// Verified against `iter_raw_match_order` dumps (M8.1 probe).
fn scope_selector(sel: Selector<'static>, scope: &Component<'static>) -> Selector<'static> {
    // Storage (match order): rightmost compound first; within a
    // compound, components are in source order (probe: `.c:hover`
    // stores `[.c, :hover]`). The builder reverses compound order
    // into storage, so feed it parse order: compounds
    // left-to-right, combinators between them, components in
    // source order within each compound.
    let storage: Vec<Component<'static>> = sel.iter_raw_match_order().cloned().collect();
    let mut storage_compounds: Vec<Vec<Component<'static>>> = Vec::new();
    let mut storage_combinators: Vec<lightningcss::selector::Combinator> = Vec::new();
    let mut cur: Vec<Component<'static>> = Vec::new();
    for c in storage {
        match c {
            Component::Combinator(k) => {
                storage_combinators.push(k);
                storage_compounds.push(std::mem::take(&mut cur));
            }
            other => cur.push(other),
        }
    }
    storage_compounds.push(cur);
    // Expand :global/:local per compound; pure-global compounds
    // (every part came from :global()) get no scope class.
    let mut expanded: Vec<Vec<Component<'static>>> = Vec::with_capacity(storage_compounds.len());
    let mut pure_global: Vec<bool> = Vec::with_capacity(storage_compounds.len());
    for comp in &storage_compounds {
        let (parts, global) = expand_compound(comp);
        pure_global.push(global);
        expanded.push(parts);
    }
    for (parts, global) in expanded.iter_mut().zip(&pure_global) {
        if !*global && !parts.is_empty() {
            parts.push(scope.clone());
        }
    }
    // Parse order: reverse compounds and combinators.
    let mut feed: Vec<Component<'static>> = Vec::new();
    let parse_combinators: Vec<_> = storage_combinators.iter().rev().copied().collect();
    for (i, parts) in expanded.iter().rev().enumerate() {
        if i > 0 {
            feed.push(Component::Combinator(parse_combinators[i - 1]));
        }
        feed.extend(parts.iter().cloned());
    }
    Selector::from(feed)
}

/// Expand one compound: splice each `:global(inner)` /
/// `:local(inner)` component's inner selector components in
/// place (storage order within the inner selector). Returns
/// the flattened parts and whether every part came from a
/// `:global()` (a pure-global compound gets no scope class).
/// `:not()`/`:is()`/`:where()` components are passed through
/// untouched, so their interiors stay unscattered.
fn expand_compound(parts: &[Component<'static>]) -> (Vec<Component<'static>>, bool) {
    let mut out: Vec<Component<'static>> = Vec::new();
    let mut saw_local = false;
    for part in parts {
        match part {
            Component::NonTSPseudoClass(PseudoClass::Global { selector }) => {
                out.extend(selector.iter_raw_match_order().cloned());
            }
            Component::NonTSPseudoClass(PseudoClass::Local { selector }) => {
                saw_local = true;
                out.extend(selector.iter_raw_match_order().cloned());
            }
            other => {
                saw_local = true;
                out.push(other.clone());
            }
        }
    }
    (out, !saw_local)
}

fn warning_from<'i>(
    w: &CssError<lightningcss::error::ParserError<'i>>,
    filename: &str,
) -> CssWarning {
    CssWarning {
        level: CssLevel::Error,
        filename: w
            .loc
            .as_ref()
            .map_or_else(|| filename.to_string(), |l| l.filename.clone()),
        line: w.loc.as_ref().map_or(1, |l| l.line + 1),
        column: w.loc.as_ref().map_or(1, |l| l.column),
        message: w.kind.to_string(),
    }
}

fn collect_rules(
    css_rules: &[CssRule<'static>],
    filename: &str,
    rules: &mut Vec<StyleRuleOwned>,
    warnings: &mut Vec<CssWarning>,
    keyframes: &mut Vec<KeyframesRule>,
) {
    for rule in css_rules {
        match rule {
            CssRule::Style(style) => push_style_rule(style, filename, rules, warnings),
            // @media/@supports bodies are deferred (spec §14); their
            // nested rules are still collected so a future
            // media-query pass only adds a condition check, but at M2
            // media rules without a matching environment don't apply
            // — so we intentionally skip the body here. @keyframes is
            // M7. Everything else (import/font-face/…) is ignored.
            CssRule::Keyframes(kf) => {
                let name = match &kf.name {
                    lightningcss::rules::keyframes::KeyframesName::Ident(id) => id.0.to_string(),
                    lightningcss::rules::keyframes::KeyframesName::Custom(n) => n.to_string(),
                };
                let mut stops = Vec::new();
                for frame in &kf.keyframes {
                    let mut decls = Vec::new();
                    flatten_block(&frame.declarations, filename, 1, warnings, &mut decls);
                    for sel in &frame.selectors {
                        let off = match sel {
                            lightningcss::rules::keyframes::KeyframeSelector::Percentage(p) => p.0,
                            lightningcss::rules::keyframes::KeyframeSelector::From => 0.0,
                            lightningcss::rules::keyframes::KeyframeSelector::To => 1.0,
                            lightningcss::rules::keyframes::KeyframeSelector::TimelineRangePercentage(_) => continue,
                        };
                        stops.push((off.clamp(0.0, 1.0), decls.clone()));
                    }
                }
                keyframes.push(KeyframesRule { name, stops });
            }
            CssRule::Media(_)
            | CssRule::Supports(_)
            | CssRule::Import(_)
            | CssRule::FontFace(_)
            | CssRule::Page(_)
            | CssRule::Namespace(_)
            | CssRule::LayerBlock(_)
            | CssRule::LayerStatement(_)
            | CssRule::Container(_)
            | CssRule::Scope(_)
            | CssRule::StartingStyle(_)
            | CssRule::CounterStyle(_)
            | CssRule::FontPaletteValues(_)
            | CssRule::FontFeatureValues(_)
            | CssRule::Property(_)
            | CssRule::CustomMedia(_)
            | CssRule::MozDocument(_)
            | CssRule::Nesting(_)
            | CssRule::NestedDeclarations(_)
            | CssRule::Viewport(_)
            | CssRule::ViewTransition(_)
            | CssRule::PositionTry(_)
            | CssRule::Unknown(_)
            | CssRule::Custom(_)
            | CssRule::Ignored => {}
        }
    }
}

fn push_style_rule(
    style: &lightningcss::rules::style::StyleRule<'static>,
    filename: &str,
    rules: &mut Vec<StyleRuleOwned>,
    warnings: &mut Vec<CssWarning>,
) {
    let line = style.loc.line + 1;
    let mut declarations = Vec::new();
    flatten_block(
        &style.declarations,
        filename,
        line,
        warnings,
        &mut declarations,
    );
    // Split the selector LIST into one rule per selector (reviewer
    // fix, m2.1): cascade specificity is per *matching* selector, so
    // `.a, #b { ... }` must not lend `.a` the id specificity of `#b`.
    // All splits share the source order below; within one declaration
    // block the order is identical, so splits never tie-break against
    // each other — only against other rules, where source order is
    // exactly what CSS specifies.
    let order = rules.len() as u32;
    if style.selectors.0.is_empty() {
        rules.push(StyleRuleOwned {
            selectors: style.selectors.clone(),
            declarations,
            order,
            line,
        });
    } else {
        for selector in style.selectors.0.iter() {
            let mut single = style.selectors.clone();
            single.0.clear();
            single.0.push(selector.clone());
            rules.push(StyleRuleOwned {
                selectors: single,
                declarations: declarations.clone(),
                order,
                line,
            });
        }
    }
    // Nested rules (CSS nesting): treat as following rules at M2 by
    // flattening one level; full nesting semantics land with M8's
    // scoped styles.
    for nested in &style.rules.0 {
        if let CssRule::Style(inner) = nested {
            push_style_rule(inner, filename, rules, warnings);
        }
    }
}

fn flatten_block(
    block: &DeclarationBlock<'static>,
    filename: &str,
    line: u32,
    warnings: &mut Vec<CssWarning>,
    out: &mut Vec<Declaration>,
) {
    for (prop, important) in block
        .declarations
        .iter()
        .map(|p| (p, false))
        .chain(block.important_declarations.iter().map(|p| (p, true)))
    {
        let name = prop.property_id().name().to_string();
        let value = match prop.to_css_string(important, PrinterOptions::default()) {
            Ok(v) => v,
            Err(_) => continue,
        };
        // `Property::to_css_string` serializes the WHOLE declaration
        // (`width: 20px`) — strip the leading `name:` and any
        // trailing `!important` (the flag is carried separately).
        let value = value.trim().to_string();
        let prefix = format!("{name}:");
        let without_name = value.strip_prefix(&prefix).unwrap_or(value.as_str()).trim();
        let value = without_name
            .strip_suffix("!important")
            .unwrap_or(without_name)
            .trim()
            .to_string();
        if !name.starts_with("--") && !is_known(&name) {
            warnings.push(CssWarning {
                level: CssLevel::Warning,
                filename: filename.to_string(),
                line,
                column: 1,
                message: format!("unknown property `{name}` (ignored)"),
            });
            continue;
        }
        out.push(Declaration {
            name,
            value,
            important,
        });
    }
}

/// Substitute `var(--name)` / `var(--name, fallback)` in a value using
/// the element's (already inherited) custom properties. Unresolvable
/// references without a fallback make the declaration invalid at
/// computed-value time (CSS-wide behavior: the property behaves as
/// `unset`) — we signal that with `None` and the cascade falls back
/// to the inherited/initial value. Recursion is depth-capped so a
/// self-referential `--a: var(--a)` cannot hang the engine.
pub fn resolve_vars(
    value: &str,
    custom: &std::collections::HashMap<String, String>,
) -> Option<String> {
    resolve_vars_depth(value, custom, 0)
}

fn resolve_vars_depth(
    value: &str,
    custom: &std::collections::HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    if depth > 16 {
        return None;
    }
    let mut out = String::with_capacity(value.len());
    let rest = value;
    let mut i = 0usize;
    let bytes = rest.as_bytes();
    while i < bytes.len() {
        if rest[i..].starts_with("var(") {
            // Find the matching close paren.
            let mut level = 0i32;
            let mut j = i + 3;
            let mut end = None;
            while j < bytes.len() {
                match bytes[j] {
                    b'(' => level += 1,
                    b')' => {
                        level -= 1;
                        if level == 0 {
                            end = Some(j);
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            let end = end?;
            let inner = &rest[i + 4..end];
            let (name, fallback) = match inner.find(',') {
                Some(c) => (inner[..c].trim(), Some(inner[c + 1..].trim())),
                None => (inner.trim(), None),
            };
            let replacement = {
                let v = custom.get(name).map(String::as_str).or(fallback)?;
                resolve_vars_depth(v, custom, depth + 1)?
            };
            out.push_str(&replacement);
            i = end + 1;
        } else {
            // Copy one UTF-8 char.
            let ch_len = rest[i..].chars().next().map_or(1, |c| c.len_utf8());
            out.push_str(&rest[i..i + ch_len]);
            i += ch_len;
        }
    }
    Some(out)
}

/// Convenience for tests/callers: parse a declaration value string
/// through the same machinery (var resolution against `custom`) and
/// apply it to a fresh computed style seeded from `base`.
pub fn style_with(base: &ComputedStyle, custom_name: &str, raw_value: &str) -> ComputedStyle {
    let mut s = base.clone();
    if let Some(v) = resolve_vars(raw_value, &s.custom_properties.clone()) {
        s.apply_declaration(custom_name, &v);
    }
    let _ = custom_name;
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_css_never_panics_and_warns_with_location() {
        let (rules, warnings, _kf) = parse_stylesheet(".a { widtth: 10px; color red }", "bad.css");
        // Rule may exist with the valid declaration dropped; the key
        // contract: no crash, at least one warning carrying filename.
        assert!(!warnings.is_empty(), "expected warnings, got none");
        assert!(warnings.iter().any(|w| w.filename == "bad.css"));
        assert!(warnings.iter().all(|w| w.line >= 1));
        let _ = rules;
    }

    #[test]
    fn error_vs_warning_levels() {
        // M4 two-level definition: lightningcss parse errors are
        // Error level; unknown properties are Warning level.
        let (_r, w, _kf) = parse_stylesheet(".a { frobnicate: 3; width: 12px; }", "x.css");
        assert!(
            w.iter()
                .any(|x| x.level == CssLevel::Warning && x.message.contains("frobnicate")),
            "{w:?}"
        );
        assert!(
            w.iter().all(|x| x.level != CssLevel::Error),
            "unknown prop must not be an error: {w:?}"
        );

        let (_r, w2, _kf) = parse_stylesheet("{{{{ not css at all ;;", "x.css");
        assert!(
            w2.iter().any(|x| x.level == CssLevel::Error),
            "garbage must be Error level: {w2:?}"
        );
    }

    #[test]
    fn unknown_property_warns_but_known_rules_survive() {
        let (rules, warnings, _kf) = parse_stylesheet(
            ".a { frobnicate: 3; width: 12px; } .b { height: 4px; }",
            "x.css",
        );
        assert_eq!(rules.len(), 2);
        assert!(
            warnings.iter().any(|w| w.message.contains("frobnicate")),
            "warnings: {warnings:?}"
        );
        // The known declaration in the same rule is kept.
        assert!(rules[0].declarations.iter().any(|d| d.name == "width"));
    }

    #[test]
    fn var_resolution_with_fallback_and_missing() {
        let mut custom = std::collections::HashMap::new();
        custom.insert("--brand".into(), "#4f46e5".into());
        assert_eq!(
            resolve_vars("var(--brand)", &custom).as_deref(),
            Some("#4f46e5")
        );
        assert_eq!(
            resolve_vars("1px solid var(--brand)", &custom).as_deref(),
            Some("1px solid #4f46e5")
        );
        assert_eq!(
            resolve_vars("var(--nope, 7px)", &custom).as_deref(),
            Some("7px")
        );
        assert_eq!(resolve_vars("var(--nope)", &custom), None);
    }

    #[test]
    fn var_self_reference_terminates() {
        let mut custom = std::collections::HashMap::new();
        custom.insert("--a".into(), "var(--a)".into());
        assert_eq!(resolve_vars("var(--a)", &custom), None);
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;
    use lightningcss::traits::ToCss;

    fn scoped_css(css: &str, scope: &str) -> String {
        let (rules, w, _kf) = scope_stylesheet(css, "scoped.css", scope);
        assert!(w.is_empty(), "{w:?}");
        rules
            .iter()
            .map(|r| {
                format!(
                    "{} {{ {} }}",
                    r.selectors
                        .to_css_string(lightningcss::printer::PrinterOptions::default())
                        .unwrap(),
                    r.declarations
                        .iter()
                        .map(|d| format!("{}: {}", d.name, d.value))
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn scope_id_identical_for_windows_and_linux_paths() {
        let win = scope_id_for(r"src\ui\Counter.rs", "Counter");
        let lin = scope_id_for("src/ui/Counter.rs", "Counter");
        assert_eq!(win, lin);
        assert!(win.starts_with("rs-counter-"), "{win}");
        assert_eq!(win.len(), "rs-counter-".len() + 16);
        // Different files/components differ.
        assert_ne!(win, scope_id_for("src/ui/Other.rs", "Counter"));
        assert_ne!(win, scope_id_for("src/ui/Counter.rs", "Other"));
    }

    #[test]
    fn every_compound_gets_scope_including_after_combinators() {
        let out = scoped_css(".a .b > .c:hover + #d ~ * { color: red; }", "rs-x-1");
        // Printer component order inside a compound follows the
        // builder's cost ordering (`:hover.c` etc.); the contract
        // is one scope class per compound + correct combinators.
        assert_eq!(out.matches("rs-x-1").count(), 5, "{out}");
        for frag in [".a", ".b", ".c", "#d"] {
            assert!(out.contains(frag), "{out}");
        }
        assert!(out.contains('>'), "{out}");
        assert!(out.contains('+'), "{out}");
        assert!(out.contains('~'), "{out}");
    }

    #[test]
    fn not_and_is_interiors_untouched() {
        let out = scoped_css(".a:not(.x, .y) .b:is(.p .q) { color: red; }", "rs-x-1");
        assert!(
            out.contains(":not(.x, .y)"),
            "not interior must stay unscattered: {out}"
        );
        // Only the two top compounds gain the scope class — the
        // .b:is(...) compound gets one, interiors get none.
        assert_eq!(out.matches("rs-x-1").count(), 2, "{out}");
        assert!(out.contains(".b:is(.p .q).rs-x-1"), "{out}");
    }

    #[test]
    fn universal_becomes_universal_with_scope() {
        let out = scoped_css("* { margin: 0px; }", "rs-x-1");
        // `*` + scope class: the storage drops the bare
        // universal when another component is present, so this
        // serializes as `.rs-x-1` — semantically `*.rs-x-1`.
        assert!(out.contains(".rs-x-1"), "{out}");
        assert_eq!(out.matches("rs-x-1").count(), 1, "{out}");
    }

    #[test]
    fn selector_list_scoped_per_selector() {
        let out = scoped_css(".a, .b > .c { color: red; }", "rs-x-1");
        assert!(out.contains(".a.rs-x-1"), "{out}");
        assert!(out.contains(".b.rs-x-1 > .c.rs-x-1"), "{out}");
    }

    #[test]
    fn global_escapes_scoping() {
        let out = scoped_css(":global(.dark) .card { color: red; }", "rs-x-1");
        assert_eq!(out, ".dark .card.rs-x-1 { color: red }");
        // A compound mixing :global with a local part still gets
        // scoped on the local part's compound (no scope on .dark).
        let out2 = scoped_css(":global(.dark).card { color: red; }", "rs-x-1");
        assert!(out2.contains(".dark.card.rs-x-1"), "{out2}");
        assert_eq!(out2.matches("rs-x-1").count(), 1, "{out2}");
    }

    #[test]
    fn keyframes_and_animation_refs_renamed_per_scope() {
        let (rules, w, kfs) = scope_stylesheet(
            "@keyframes pulse { from { opacity: 0; } to { opacity: 1; } } \
             .a { animation-name: pulse; } \
             .b { animation: pulse 1s ease-in infinite; } \
             .c { animation-name: other; }",
            "k.css",
            "rs-x-1",
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(kfs.len(), 1);
        assert_eq!(kfs[0].name, "pulse@rs-x-1");
        let decl = |sel: &str| -> String {
            rules
                .iter()
                .find(|r| {
                    r.selectors
                        .to_css_string(lightningcss::printer::PrinterOptions::default())
                        .unwrap()
                        .contains(sel)
                })
                .unwrap()
                .declarations
                .iter()
                .map(|d| d.value.clone())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(decl(".a"), "pulse@rs-x-1");
        // lightningcss normalizes shorthand token order
        // (name last); the rename is what we assert.
        assert!(decl(".b").contains("pulse@rs-x-1"), "{}", decl(".b"));
        // Undefined names pass through untouched.
        assert_eq!(decl(".c"), "other");
    }

    #[test]
    fn scoped_specificity_rises_by_one_class_per_compound() {
        let (rules, _, _) = scope_stylesheet(".a .b { color: red; }", "s.css", "rs-x-1");
        let spec = rules[0].selectors.0[0].specificity();
        // .a .b = 2 classes; scoped = 2 classes + 2 scope classes.
        // 2 author classes + 2 scope classes (a<<20|b<<10|c).
        assert_eq!(spec, 0x1000, "{spec:x}");
    }
}
