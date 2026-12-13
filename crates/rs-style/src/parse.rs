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
use lightningcss::stylesheet::ParserOptions;
use lightningcss::stylesheet::StyleSheet;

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
    let warnings = Arc::new(RwLock::new(Vec::new()));
    let options = ParserOptions {
        filename: filename.to_string(),
        error_recovery: true,
        warnings: Some(Arc::clone(&warnings)),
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
