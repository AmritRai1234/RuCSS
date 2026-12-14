//! RuSS `component!` proc-macro (M8.2, full grammar).
//!
//! ```ignore
//! component! {
//!     Counter
//!     state count = 0;
//!     view {
//!         box.card {
//!             text { count }
//!             button.primary on_click(|| count += 1) { "Add" }
//!         }
//!     }
//!     style { .card { display: flex; } }
//! }
//! ```
//!
//! Grammar (decisions.md §4 + amendments): the component name is
//! the mandatory first token inside the braces (D1 corrected
//! form). Blocks (`props`, `state`, `memo`, `fn`, `view`,
//! `style`) may follow in any order; `view` is required. One
//! shared namespace across props/state/memo/fn (duplicates are
//! macro errors).
//!
//! Emits, per component `Name`:
//! - `pub struct NameProps { .. }` when a `props` block exists
//!   (data props converted at the use site per D8, callbacks
//!   stored as-is);
//! - mount fns on `Name` (`mount` only for prop-less
//!   components; `__rs_mount_component` always) plus the
//!   span-guard canaries as associated consts
//!   (`Name::__RS_LINE_MAPPED`, `Name::__RS_SCOPE`); `Name`
//!   itself is a unit struct implementing
//!   `rs::component::Component`.
//!
//! `.get()` sugar, defined precisely: in a **text hole** (and in
//! attr/`class(expr)` holes), a bare ident naming a declared
//! `state`, `memo` or data `prop` reads via `.get()`; every
//! other expression is used exactly as written — a user who
//! wants arithmetic writes `count.get() * 2`. Event handlers
//! accept `|| …` and `|ev| …`; the wrapper takes the closure's
//! own parameter ident (or a fresh `__ev`) and rebinds each
//! captured *mutable* reactive ident with `let mut` so `FnMut`
//! bodies like `|| count += 1` compile and mutate the handle.
//!
//! Capture discipline (decisions D5 corrected — NO token
//! scanning for cloning): every hole is a `move` closure over
//! same-name shadow clones (`let count = count;` for Copy
//! handles, `.clone()` for Rc declares) emitted at the hole
//! site, so user token streams are used **verbatim** — inline
//! format args like `format!("{count}")` keep resolving, and
//! no renaming ever happens. Handlers additionally rebind
//! reactive captures `let mut` so `FnMut` bodies compile.
//! `for` rows are the one place with a fresh set: each row
//! builds its own `HoleSet` (row-local hole numbering) because
//! the row item capture differs per row.
//!
//! Hole numbering is per-kind, deterministic pre-order (D3):
//! element visit → attrs (source order) → cond classes →
//! `class(expr)` → `value(..)` → events → children recursively;
//! `text {}` holes at visit; `if` branches share the
//! surrounding (creator) counters — both branches are walked
//! once at the creator mount and the factory mounts whichever
//! branch the cond selects; `for`: list hole, then the row
//! walk in a per-row HoleSet; component uses: props are not
//! holes, the children fragment walk continues the parent
//! counters against the *creator* scope class (D6).
//!
//! Factories (`ifs`/`fors`/`components`) receive the ctx
//! positioned at their slot; the builder owns scopes/indexes.
//! Generated `__rs_mount_component` swaps the component's own
//! HoleSet (and children factory) into the ctx for the mount
//! and restores the parent's after; row factories do the same
//! with the per-row set. Nested scoped styles register
//! explicitly via `MountCtx::register_styles` and drain
//! through the pipeline's scoped sink.
//!
//! Crate path: resolved via `proc-macro-crate` (`::rs`
//! fallback). Scope id: FNV-1a64 over normalized
//! `file + '\n' + Name`, computed at expansion (identical to
//! `rs_style::scope_id_for`). Style text: sliced from the
//! source file by line/col (D4), token-join fallback. Dev
//! metadata only under the `hot-reload` feature.

use std::collections::HashSet;

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2, TokenTree};
use quote::ToTokens;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream, Result};
use syn::spanned::Spanned;
use syn::{Error, Expr, Ident, LitStr, Token, Type, token};

// ----------------------------------------------------------------
// AST
// ----------------------------------------------------------------

struct StateDecl {
    name: Ident,
    ty: Option<Type>,
    init: TokenStream2,
}
struct MemoDecl {
    name: Ident,
    ty: Option<Type>,
    expr: TokenStream2,
}
struct FnDecl {
    name: Ident,
    params: TokenStream2, // inside | … |
    ret: Option<Type>,
    body: TokenStream2, // braced block tokens
}
struct PropDecl {
    name: Ident,
    callback: bool,
    ty: Type,
}

enum Node {
    Element(Element),
    TextHole(TokenStream2),
    TextLit(LitStr),
    If {
        cond: TokenStream2,
        then: Vec<Node>,
        els: Option<Vec<Node>>,
    },
    For {
        var: Ident,
        list: TokenStream2,
        key: Option<TokenStream2>,
        body: Vec<Node>,
    },
    Component(ComponentUse),
    Children(Ident),
}

struct Element {
    tag: Ident,
    id: Option<Ident>,
    classes: Vec<Ident>,
    cond_classes: Vec<(Ident, TokenStream2)>,
    class_hole: Option<TokenStream2>,
    attrs: Vec<(Ident, AttrVal)>,
    events: Vec<(Ident, Expr, bool)>, // name, closure expr, has_param
    value: Option<TokenStream2>,
    children: Vec<Node>,
}

enum AttrVal {
    Static(LitStr),
    Hole(TokenStream2),
}

struct ComponentUse {
    name: Ident,
    props: Vec<(Ident, TokenStream2, bool)>, // name, expr tokens, is_closure
    children: Vec<Node>,
}

struct Component {
    name: Ident,
    spans: Vec<(String, Span, Span)>, // (block, start, end) for DevMeta
    props: Option<Vec<PropDecl>>,
    states: Vec<StateDecl>,
    memos: Vec<MemoDecl>,
    helpers: Vec<FnDecl>,
    view: (Vec<Node>, Span),                   // nodes + view-brace span
    style: Option<(Span, Span, TokenStream2)>, // brace spans + inner tokens
    line_mapped: bool,
    file: String,
    scope_id: String,
}

const BUILTIN_TAGS: &[&str] = &["box", "text", "button", "input", "image", "scroll"];

/// Builtin tail tag → arena element tag (`box` is a `div`).
fn builtin_tag(tag: &str) -> &'static str {
    match tag {
        "box" => "div",
        "text" => "span",
        "button" => "button",
        "input" => "input",
        "image" => "img",
        "scroll" => "scroll",
        _ => "div",
    }
}

/// `on_x` tail name → builder event kind (`""` = unknown).
fn event_kind(name: &str) -> &'static str {
    match name.strip_prefix("on_").unwrap_or(name) {
        "click" => "click",
        "pointer_move" | "pointermove" => "pointermove",
        "pointer_press" | "pointerpress" => "pointerpress",
        "pointer_release" | "pointerrelease" => "pointerrelease",
        "key" | "keydown" | "key_down" => "keydown",
        "input" => "input",
        _ => "",
    }
}

fn scope_id_for(path: &str, component_name: &str) -> String {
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

fn is_block_keyword(s: &str) -> bool {
    matches!(s, "props" | "state" | "memo" | "fn" | "view" | "style")
}

// ----------------------------------------------------------------
// Parser
// ----------------------------------------------------------------

struct Parser {
    ns: HashSet<String>,
}

/// Collect tokens until a brace group at depth 0 (the `if`/`for`
/// control-flow brace, or the `style` body end). `syn`'s `Expr`
/// parse is greedy about struct literals (`if flag {}` would eat
/// the block as a struct-literal body); collecting raw tokens
/// stops exactly at the block brace, at any nesting depth.
fn collect_until_brace(input: ParseStream) -> Result<TokenStream2> {
    let mut out = TokenStream2::new();
    while !input.is_empty() && !input.peek(token::Brace) {
        let tt: TokenTree = input.parse()?;
        out.extend(tt.to_token_stream());
    }
    Ok(out)
}

/// Read brace-delimited content, returning (inner stream, open
/// span, close span).
fn braced_content<F, R>(input: ParseStream, f: F) -> Result<(R, Span, Span)>
where
    F: FnOnce(ParseStream) -> Result<R>,
{
    let content;
    let brace = syn::braced!(content in input);
    let open = brace.span.open();
    let close = brace.span.close();
    let out = f(&content)?;
    Ok((out, open, close))
}

impl Parser {
    fn declare(&mut self, name: &Ident) -> Result<()> {
        if !self.ns.insert(name.to_string()) {
            return Err(Error::new(
                name.span(),
                format!(
                    "component!: duplicate declaration of `{name}` \
                     (props/state/memo/fn share one namespace)"
                ),
            ));
        }
        Ok(())
    }

    fn parse_view_nodes(&mut self, input: ParseStream) -> Result<Vec<Node>> {
        let mut out = Vec::new();
        while !input.is_empty() {
            out.push(self.parse_node_entry(input)?);
        }
        Ok(out)
    }

    /// Node entry: bare string literals, then the ident forms.
    fn parse_node_entry(&mut self, input: ParseStream) -> Result<Node> {
        if input.peek(LitStr) {
            let lit: LitStr = input.parse()?;
            return Ok(Node::TextLit(lit));
        }
        self.parse_node(input)
    }

    fn parse_node(&mut self, input: ParseStream) -> Result<Node> {
        // if / for control flow come before any tag.
        if input.peek(Token![if]) {
            input.parse::<Token![if]>()?;
            let cond = collect_until_brace(input)?;
            if cond.is_empty() {
                return Err(Error::new(
                    input.span(),
                    "component!: `if` needs a condition before `{ … }`",
                ));
            }
            let content;
            syn::braced!(content in input);
            let then = self.parse_view_nodes(&content)?;
            let els = if input.peek(Token![else]) {
                input.parse::<Token![else]>()?;
                if input.peek(Token![if]) {
                    let nested = self.parse_node(input)?;
                    Some(vec![nested])
                } else {
                    let c2;
                    syn::braced!(c2 in input);
                    Some(self.parse_view_nodes(&c2)?)
                }
            } else {
                None
            };
            return Ok(Node::If { cond, then, els });
        }
        if input.peek(Token![for]) {
            input.parse::<Token![for]>()?;
            let var: Ident = input.parse()?;
            input.parse::<Token![in]>()?;
            // list tokens, then optional `key` ident + key tokens,
            // then the braced body. The list is collected up to a
            // top-level `key` ident (followed by more tokens) or
            // the brace.
            let for_toks = collect_until_for_parts(input)?;
            let body_content;
            syn::braced!(body_content in input);
            let body = self.parse_view_nodes(&body_content)?;
            return Ok(Node::For {
                var,
                list: for_toks.0,
                key: for_toks.1,
                body,
            });
        }

        let ident = input.call(Ident::parse_any)?;
        // `children` slot (bare ident, no tail).
        if ident == "children" && !input.peek(Token![.]) && !input.peek(token::Brace) {
            return Ok(Node::Children(ident));
        }
        self.parse_tagged(input, ident)
    }

    fn parse_tagged(&mut self, input: ParseStream, tag: Ident) -> Result<Node> {
        let tag_s = tag.to_string();
        let is_component = tag_s.chars().next().is_some_and(|c| c.is_ascii_uppercase());
        if !is_component && !BUILTIN_TAGS.contains(&tag_s.as_str()) {
            return Err(Error::new(
                tag.span(),
                format!(
                    "component!: unknown tag `{tag_s}` — built-in tags are \
                     box, text, button, input, image, scroll \
                     (a Capitalised name is a component use)"
                ),
            ));
        }
        // text { expr } / text { "lit" } leaf sugar (no tail).
        if tag_s == "text" && input.peek(token::Brace) {
            let content;
            syn::braced!(content in input);
            let look = content.fork();
            match look.parse::<LitStr>() {
                Ok(lit) if look.is_empty() => {
                    let _ = content.parse::<LitStr>();
                    return Ok(Node::TextLit(lit));
                }
                _ => {
                    let toks = content.parse::<TokenStream2>()?;
                    return Ok(Node::TextHole(toks));
                }
            }
        }

        // Component use with props paren directly on the tag:
        // `Card(title: "Hi", count: sig) { … }` (decisions §4).
        // Parsed here by splitting top-level commas; each entry
        // is `name: expr` or a bare `name("lit")`/`name(expr)`
        // call-like entry (the tail loop below also collects
        // those, so both spellings work). The colon form is
        // the documented one.
        let mut cu_props: Vec<(Ident, TokenStream2, bool)> = Vec::new();
        if is_component && input.peek(token::Paren) {
            let pc;
            syn::parenthesized!(pc in input);
            while !pc.is_empty() {
                let pname: Ident = pc.call(Ident::parse_any)?;
                // `name: expr` (colon) or `name(expr)` — the
                // latter arrives as ident+paren inside.
                if pc.peek(Token![:]) && !pc.peek(Token![::]) {
                    pc.parse::<Token![:]>()?;
                    let ft = pc.fork();
                    let _ = ft.parse::<Expr>();
                    // Read expr tokens up to the next top-level
                    // comma by balancing on the fork-validated
                    // Expr span: simpler — collect TokenTrees
                    // until a depth-0 comma.
                    let mut toks = TokenStream2::new();
                    while !pc.is_empty() {
                        let tt: TokenTree = pc.parse()?;
                        if let TokenTree::Punct(pu) = &tt
                            && pu.as_char() == ','
                        {
                            break;
                        }
                        toks.extend(tt.to_token_stream());
                    }
                    cu_props.push((pname, toks, false));
                } else if pc.peek(token::Paren) {
                    let pc2;
                    syn::parenthesized!(pc2 in pc);
                    let mut dummy_attrs: Vec<(Ident, AttrVal)> = Vec::new();
                    push_attr(&mut dummy_attrs, pname.clone(), &pc2)?;
                    for (an, av) in dummy_attrs {
                        match av {
                            AttrVal::Hole(t) => cu_props.push((an, t, false)),
                            AttrVal::Static(l) => {
                                let sv = l.value();
                                cu_props.push((an, quote! { #sv }, false));
                            }
                        }
                    }
                } else {
                    return Err(Error::new(
                        pname.span(),
                        format!(
                            "component!: prop `{pname}` on `{tag_s}` needs                              `name: expr` (or `name(expr)`) syntax"
                        ),
                    ));
                }
                if pc.peek(Token![,]) {
                    pc.parse::<Token![,]>()?;
                }
            }
        }

        let mut el = Element {
            tag: tag.clone(),
            id: None,
            classes: Vec::new(),
            cond_classes: Vec::new(),
            class_hole: None,
            attrs: Vec::new(),
            events: Vec::new(),
            value: None,
            children: Vec::new(),
        };

        // Element tail: `.class`, `.name(cond)`, `#id`, `name(..)`.
        loop {
            if input.peek(Token![.]) {
                input.parse::<Token![.]>()?;
                let name = self.parse_dash_joined(input)?;
                if input.peek(token::Paren) {
                    let pc;
                    syn::parenthesized!(pc in input);
                    let expr = pc.parse::<TokenStream2>()?;
                    el.cond_classes.push((name, expr));
                } else {
                    el.classes.push(name);
                }
                continue;
            }
            if input.peek(Token![#]) {
                input.parse::<Token![#]>()?;
                let idname = self.parse_dash_joined(input)?;
                if el.id.is_some() {
                    // duplicate `#id` — last wins is surprising;
                    // keep the first and error on the second.
                    return Err(Error::new(
                        idname.span(),
                        "component!: duplicate `#id` on one element",
                    ));
                }
                el.id = Some(idname);
                continue;
            }
            if input.peek(Ident) && input.peek2(token::Paren) {
                let probe = input.fork();
                let aname: Ident = probe.call(Ident::parse_any)?;
                let a_str = aname.to_string();
                if let Some(rest) = a_str.strip_prefix("on_") {
                    if event_kind(&a_str).is_empty() {
                        return Err(Error::new(
                            aname.span(),
                            format!(
                                "component!: unknown event handler `{a_str}` — \
                                 known handlers: on_click, on_pointer_move, \
                                 on_pointer_press, on_pointer_release, on_key, \
                                 on_input (got `on_{rest}`)"
                            ),
                        ));
                    }
                    input.call(Ident::parse_any)?; // consume aname
                    let pc;
                    syn::parenthesized!(pc in input);
                    let expr: Expr = pc.parse()?;
                    let has_param = match &expr {
                        Expr::Closure(c) => !c.inputs.is_empty(),
                        _ => {
                            return Err(Error::new(
                                expr.span(),
                                format!(
                                    "component!: handler `{a_str}` must be a closure \
                                     (`|| …` or `|ev| …`), not an arbitrary expression"
                                ),
                            ));
                        }
                    };
                    el.events.push((aname, expr, has_param));
                } else if a_str == "class" {
                    input.call(Ident::parse_any)?;
                    let pc;
                    syn::parenthesized!(pc in input);
                    let expr = pc.parse::<TokenStream2>()?;
                    if el.class_hole.is_some() {
                        return Err(Error::new(
                            aname.span(),
                            "component!: duplicate `class(expr)` on one element",
                        ));
                    }
                    el.class_hole = Some(expr);
                } else if a_str == "value" {
                    if tag_s != "input" {
                        return Err(Error::new(
                            aname.span(),
                            "component!: `value(expr)` is only valid on `input` \
                             (two-way binding needs a text field)",
                        ));
                    }
                    input.call(Ident::parse_any)?;
                    let pc;
                    syn::parenthesized!(pc in input);
                    let expr = pc.parse::<TokenStream2>()?;
                    el.value = Some(expr);
                } else if a_str == "id" {
                    return Err(Error::new(
                        aname.span(),
                        "component!: dynamic `id(expr)` is rejected in v1 \
                         (ids are template-static; use `#name` or classes)",
                    ));
                } else if is_component {
                    // Component-use prop: name(expr) hole or
                    // name("lit") static — handled below uniformly.
                    input.call(Ident::parse_any)?;
                    let pc;
                    syn::parenthesized!(pc in input);
                    push_attr(&mut el.attrs, aname, &pc)?;
                } else {
                    input.call(Ident::parse_any)?;
                    let pc;
                    syn::parenthesized!(pc in input);
                    push_attr(&mut el.attrs, aname, &pc)?;
                }
                continue;
            }
            break;
        }

        // Optional children braces.
        let mut children = Vec::new();
        if input.peek(token::Brace) {
            let content;
            syn::braced!(content in input);
            children = self.parse_view_nodes(&content)?;
        }

        if is_component {
            // Component use: the "tail" calls were props.
            let mut props: Vec<(Ident, TokenStream2, bool)> = Vec::new();
            for (aname, aval) in el.attrs {
                match aval {
                    AttrVal::Hole(t) => props.push((aname, t, false)),
                    AttrVal::Static(l) => {
                        let s = l.value();
                        let toks = quote! { #s };
                        props.push((aname, toks, false));
                    }
                }
            }
            if !el.classes.is_empty()
                || !el.cond_classes.is_empty()
                || el.class_hole.is_some()
                || !el.events.is_empty()
                || el.value.is_some()
                || el.id.is_some()
            {
                return Err(Error::new(
                    tag.span(),
                    format!(
                        "component!: `{tag_s}` is a component use — classes, \
                         events and `value(..)` belong inside its own view"
                    ),
                ));
            }
            if !cu_props.is_empty() && !props.is_empty() {
                return Err(Error::new(
                    tag.span(),
                    "component!: component props given both ways — use                      `Name(name: expr, …)` once (tail `name(expr)`                      props also feed the same struct)",
                ));
            }
            props.extend(cu_props);
            return Ok(Node::Component(ComponentUse {
                name: tag,
                props,
                children,
            }));
        }

        Ok(Node::Element(Element { children, ..el }))
    }

    /// `.foo-bar` / `#my-id`: CSS class/id names may contain
    /// dashes, which Rust tokens read as subtraction. Join
    /// `ident (- ident)*` into one dashed name (spans keep the
    /// first segment's).
    fn parse_dash_joined(&mut self, input: ParseStream) -> Result<Ident> {
        let first: Ident = input.call(Ident::parse_any)?;
        let mut text = first.to_string();
        let span = first.span();
        while input.peek(Token![-]) {
            let look = input.fork();
            let _ = look.parse::<Token![-]>();
            if look.peek(Ident) {
                input.parse::<Token![-]>()?;
                let seg: Ident = input.call(Ident::parse_any)?;
                text.push('-');
                text.push_str(&seg.to_string());
            } else {
                break;
            }
        }
        Ok(Ident::new(&text, span))
    }
}

/// `name("lit")` static attr vs `name(expr)` hole (parenthesised
/// content already open).
fn push_attr(
    attrs: &mut Vec<(Ident, AttrVal)>,
    aname: Ident,
    pc: &syn::parse::ParseBuffer,
) -> Result<()> {
    let f = pc.fork();
    let is_lit = f.parse::<LitStr>().is_ok() && f.is_empty();
    if is_lit {
        // Consume for real (fork parses do NOT advance `pc`).
        let lit: LitStr = pc.parse()?;
        attrs.push((aname, AttrVal::Static(lit)));
        return Ok(());
    }
    // Validate as ONE syn Expr on a fork (TokenStream2 parsing
    // alone cannot tell `v(raw)` from two stray idents, and a
    // second expr here is a hard error with a span), then keep
    // the original tokens verbatim for codegen/sugar.
    let vf = pc.fork();
    vf.parse::<Expr>()?;
    if !vf.is_empty() {
        return Err(Error::new(
            aname.span(),
            "component!: attribute/prop takes exactly one expression",
        ));
    }
    let expr = pc.parse::<TokenStream2>()?;
    attrs.push((aname, AttrVal::Hole(expr)));
    Ok(())
}

/// Split `for` header tokens into (list, Option<key>) at a
/// top-level `key` ident that is followed by more tokens and is
/// not the sole list expression.
fn collect_until_for_parts(input: ParseStream) -> Result<(TokenStream2, Option<TokenStream2>)> {
    let mut list = TokenStream2::new();
    let mut seen: Vec<TokenTree> = Vec::new();
    // Buffer one token of lookahead so `key` is only special when
    // more tokens follow it before the brace.
    while !input.is_empty() && !input.peek(token::Brace) {
        let tt: TokenTree = input.parse()?;
        seen.push(tt);
    }
    let mut i = 0;
    while i < seen.len() {
        if let TokenTree::Ident(id) = &seen[i]
            && id == "key"
            && i > 0
            && i + 1 < seen.len()
        {
            let key_toks: TokenStream2 = seen[i + 1..].iter().cloned().collect();
            return Ok((list, Some(key_toks)));
        }
        list.extend(seen[i].to_token_stream());
        i += 1;
    }
    Ok((list, None))
}

impl Parse for Component {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut p = Parser { ns: HashSet::new() };
        // Name first (D1 corrected).
        let first: Ident = input.call(Ident::parse_any).map_err(|_| {
            Error::new(
                input.span(),
                "component!: needs a name first, e.g. \
                 `component! { Counter state count = 0; … }`",
            )
        })?;
        let name_text = first.to_string();
        if is_block_keyword(&name_text)
            || !name_text
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
        {
            return Err(Error::new(
                first.span(),
                "component!: needs a component name first (Capitalised), e.g. \
                 `component! { Counter state count = 0; … }`",
            ));
        }
        let name = first;

        let mut props: Option<Vec<PropDecl>> = None;
        let mut states: Vec<StateDecl> = Vec::new();
        let mut memos: Vec<MemoDecl> = Vec::new();
        let mut helpers: Vec<FnDecl> = Vec::new();
        let mut view: Option<(Vec<Node>, Span)> = None;
        let mut style: Option<(Span, Span, TokenStream2)> = None;
        let mut spans: Vec<(String, Span, Span)> = Vec::new();

        while !input.is_empty() {
            let kw: Ident = input.call(Ident::parse_any)?;
            match kw.to_string().as_str() {
                "props" => {
                    if props.is_some() {
                        return Err(Error::new(kw.span(), "component!: duplicate `props` block"));
                    }
                    let (decls, open, close) = braced_content(input, |content| {
                        let mut decls = Vec::new();
                        while !content.is_empty() {
                            let mut callback = false;
                            if content.peek(Ident) {
                                let f = content.fork();
                                if let Ok(id) = f.call(Ident::parse_any)
                                    && id == "callback"
                                {
                                    content.parse::<Ident>()?;
                                    callback = true;
                                }
                            }
                            let pname: Ident = content.parse()?;
                            content.parse::<Token![:]>()?;
                            let ty: Type = content.parse()?;
                            decls.push(PropDecl {
                                name: pname,
                                callback,
                                ty,
                            });
                            if content.peek(Token![,]) {
                                content.parse::<Token![,]>()?;
                            }
                        }
                        Ok(decls)
                    })?;
                    for d in &decls {
                        p.declare(&d.name)?;
                    }
                    spans.push(("props".into(), open, close));
                    props = Some(decls);
                }
                "state" => {
                    let sname: Ident = input.parse()?;
                    let start = sname.span();
                    let sty: Option<Type> = if input.peek(Token![:]) {
                        input.parse::<Token![:]>()?;
                        Some(input.parse::<Type>()?)
                    } else {
                        None
                    };
                    input.parse::<Token![=]>()?;
                    let init = {
                        let mut toks = TokenStream2::new();
                        while !input.is_empty() && !input.peek(Token![;]) {
                            let tt: TokenTree = input.parse()?;
                            toks.extend(tt.to_token_stream());
                        }
                        toks
                    };
                    if init.is_empty() {
                        return Err(Error::new(
                            start,
                            format!("component!: `state {sname}` needs an initial value"),
                        ));
                    }
                    let end = init
                        .clone()
                        .into_iter()
                        .last()
                        .map_or(start, |t: TokenTree| t.span());
                    input.parse::<Token![;]>()?;
                    spans.push(("state".into(), start, end));
                    p.declare(&sname)?;
                    states.push(StateDecl {
                        name: sname,
                        ty: sty,
                        init,
                    });
                }
                "memo" => {
                    let mname: Ident = input.parse()?;
                    let start = mname.span();
                    let mty: Option<Type> = if input.peek(Token![:]) {
                        input.parse::<Token![:]>()?;
                        Some(input.parse::<Type>()?)
                    } else {
                        None
                    };
                    input.parse::<Token![=]>()?;
                    let expr = {
                        let mut toks = TokenStream2::new();
                        while !input.is_empty() && !input.peek(Token![;]) {
                            let tt: TokenTree = input.parse()?;
                            toks.extend(tt.to_token_stream());
                        }
                        toks
                    };
                    if expr.is_empty() {
                        return Err(Error::new(
                            start,
                            format!("component!: `memo {mname}` needs an expression"),
                        ));
                    }
                    let end = expr
                        .clone()
                        .into_iter()
                        .last()
                        .map_or(start, |t: TokenTree| t.span());
                    input.parse::<Token![;]>()?;
                    spans.push(("memo".into(), start, end));
                    p.declare(&mname)?;
                    memos.push(MemoDecl {
                        name: mname,
                        ty: mty,
                        expr,
                    });
                }
                "fn" => {
                    let fname: Ident = input.parse()?;
                    let start = fname.span();
                    let pc;
                    syn::parenthesized!(pc in input);
                    let params = pc.parse::<TokenStream2>()?;
                    let ret = if input.peek(Token![->]) {
                        input.parse::<Token![->]>()?;
                        Some(input.parse::<Type>()?)
                    } else {
                        None
                    };
                    let bc;
                    let brace = syn::braced!(bc in input);
                    let end = brace.span.close();
                    let body = bc.parse::<TokenStream2>()?;
                    spans.push(("fn".into(), start, end));
                    p.declare(&fname)?;
                    helpers.push(FnDecl {
                        name: fname,
                        params,
                        ret,
                        body,
                    });
                }
                "view" => {
                    if view.is_some() {
                        return Err(Error::new(kw.span(), "component!: duplicate `view` block"));
                    }
                    let (nodes, open, close) =
                        braced_content(input, |content| p.parse_view_nodes(content))?;
                    spans.push(("view".into(), open, close));
                    view = Some((nodes, open));
                }
                "style" => {
                    if style.is_some() {
                        return Err(Error::new(kw.span(), "component!: duplicate `style` block"));
                    }
                    let (toks, open, close) =
                        braced_content(input, |content| content.parse::<TokenStream2>())?;
                    spans.push(("style".into(), open, close));
                    style = Some((open, close, toks));
                }
                other => {
                    return Err(Error::new(
                        kw.span(),
                        format!(
                            "component!: unknown block `{other}` — expected \
                             props, state, memo, fn, view or style"
                        ),
                    ));
                }
            }
        }

        let (view_nodes, view_span) = match view {
            Some(v) => v,
            None => {
                return Err(Error::new(
                    name.span(),
                    "component!: missing required `view` block",
                ));
            }
        };

        // Span guard: line 0 means spans degraded (future rustc).
        let line_mapped = name.span().start().line != 0;
        let file = if line_mapped {
            match name.span().file() {
                f if !f.is_empty() => f,
                _ => "<unknown>".to_string(),
            }
        } else {
            "<unknown>".to_string()
        };
        let scope_id = scope_id_for(&file, &name.to_string());

        Ok(Component {
            name,
            spans,
            props,
            states,
            memos,
            helpers,
            view: (view_nodes, view_span),
            style,
            line_mapped,
            file,
            scope_id,
        })
    }
}

// ----------------------------------------------------------------
// Codegen
// ----------------------------------------------------------------

use std::cell::Cell;
use std::collections::HashMap;

fn crate_path() -> TokenStream2 {
    match proc_macro_crate::crate_name("rs") {
        Ok(proc_macro_crate::FoundCrate::Name(n)) => {
            let clean = n.replace('-', "_");
            let id = Ident::new(&clean, Span::call_site());
            quote! { ::#id }
        }
        _ => quote! { ::rs },
    }
}

fn collect_idents(ts: &TokenStream2, out: &mut HashSet<String>) {
    for tt in ts.clone() {
        match tt {
            TokenTree::Ident(id) => {
                out.insert(id.to_string());
            }
            TokenTree::Group(g) => collect_idents(&g.stream(), out),
            _ => {}
        }
    }
}

fn idents_in(ts: &TokenStream2) -> HashSet<String> {
    let mut s = HashSet::new();
    collect_idents(ts, &mut s);
    s
}

fn single_ident(ts: &TokenStream2) -> Option<Ident> {
    let mut it = ts.clone().into_iter();
    match (it.next(), it.next()) {
        (Some(TokenTree::Ident(id)), None) => Some(id),
        _ => None,
    }
}

fn is_single_literal(ts: &TokenStream2) -> bool {
    let v: Vec<TokenTree> = ts.clone().into_iter().collect();
    match v.as_slice() {
        [TokenTree::Literal(_)] => true,
        [TokenTree::Punct(p), TokenTree::Literal(_)] => p.as_char() == '-',
        _ => false,
    }
}

fn is_closure_toks(ts: &TokenStream2) -> bool {
    matches!(
        ts.clone().into_iter().next(),
        Some(TokenTree::Punct(ref p)) if p.as_char() == '|'
    )
}

#[derive(Clone, Copy, PartialEq)]
enum CapKind {
    Copy,
    Rc,
}

#[derive(Clone)]
struct Capture {
    name: Ident,
    kind: CapKind,
}

#[derive(Clone, Copy, PartialEq)]
enum DeclKind {
    State,
    Memo,
    DataProp,
    CallbackProp,
    Helper,
}

fn shadow_lets(caps: &[Capture], present: &HashSet<String>) -> TokenStream2 {
    let mut out = TokenStream2::new();
    for c in caps {
        if present.contains(&c.name.to_string()) {
            let n = &c.name;
            out.extend(match c.kind {
                CapKind::Copy => quote! { let #n = #n; },
                CapKind::Rc => quote! { let #n = #n.clone(); },
            });
        }
    }
    out
}

/// `{ shadow lets for names present in `scan`; inner }`
fn with_shadows(caps: &[Capture], scan: &TokenStream2, inner: TokenStream2) -> TokenStream2 {
    let present = idents_in(scan);
    let lets = shadow_lets(caps, &present);
    quote! {{ #lets #inner }}
}

struct Gen {
    k: TokenStream2,
    nid: TokenStream2,
    mounted_ty: TokenStream2,
    event_ty: TokenStream2,
    agg: TokenStream2,
    reactive: HashSet<String>,
    kinds: HashMap<String, DeclKind>,
    captures: Vec<Capture>,
    scope_id: String,
    children_count: Cell<usize>,
}

#[derive(Default)]
struct Counters {
    texts: usize,
    conds: usize,
    class_lists: usize,
    attrs: usize,
    events: usize,
    values: usize,
    ifs: usize,
    fors: usize,
    components: usize,
}

struct Walker<'g> {
    g: &'g Gen,
    counters: Counters,
    stmts: Vec<TokenStream2>,
    holes: Ident,
    row_item: Option<Ident>,
}

impl<'g> Walker<'g> {
    fn captures(&self) -> Vec<Capture> {
        let mut v = self.g.captures.clone();
        if let Some(it) = &self.row_item {
            v.push(Capture {
                name: it.clone(),
                kind: CapKind::Rc,
            });
        }
        v
    }

    /// The `.get()` sugar: a bare ident naming a declared
    /// state/memo/data-prop reads via `.get()`; every other
    /// expression is used exactly as written.
    fn sugar(&self, toks: &TokenStream2) -> TokenStream2 {
        if let Some(id) = single_ident(toks)
            && self.g.reactive.contains(&id.to_string())
        {
            return quote! { #id.get() };
        }
        toks.clone()
    }
}

fn lit_str(s: &str, span: Span) -> LitStr {
    LitStr::new(s, span)
}

fn data_prop_inner(ty: &Type) -> TokenStream2 {
    if let Type::Path(tp) = ty
        && tp.qself.is_none()
        && tp.path.segments.len() == 1
    {
        let seg = &tp.path.segments[0];
        if (seg.ident == "Signal" || seg.ident == "Memo")
            && let syn::PathArguments::AngleBracketed(ab) = &seg.arguments
            && let Some(syn::GenericArgument::Type(inner)) = ab.args.first()
        {
            return quote! { #inner };
        }
    }
    quote! { #ty }
}

fn closure_parts(expr: &Expr) -> Option<(Option<Ident>, TokenStream2, bool)> {
    let c = match expr {
        Expr::Closure(c) => c,
        _ => return None,
    };
    // Single param ident, if any (e.g. `ev` in `|ev| …`).
    let mut param: Option<Ident> = None;
    if c.inputs.len() == 1
        && let syn::Pat::Ident(pi) = &c.inputs[0]
    {
        param = Some(pi.ident.clone());
    }
    let is_block = matches!(&*c.body, Expr::Block(_));
    let b = &*c.body;
    let body = quote! { #b };
    Some((param, body, is_block))
}

fn static_strs(idents: &[Ident]) -> Vec<LitStr> {
    idents
        .iter()
        .map(|i| lit_str(&i.to_string(), i.span()))
        .collect()
}

impl<'g> Walker<'g> {
    fn push(&mut self, ts: TokenStream2) {
        self.stmts.push(ts);
    }

    fn walk_nodes(&mut self, nodes: &[Node]) -> Result<Vec<TokenStream2>> {
        let mut out = Vec::new();
        for n in nodes {
            out.push(self.walk_node(n)?);
        }
        Ok(out)
    }

    fn walk_node(&mut self, node: &Node) -> Result<TokenStream2> {
        let k = &self.g.k;
        match node {
            Node::TextLit(l) => {
                let s = l.value();
                let lit = lit_str(&s, l.span());
                Ok(
                    quote! { #k::runtime::template::TemplateNode::Text(#k::runtime::template::TextTpl { hole: None, literal: #lit }) },
                )
            }
            Node::TextHole(toks) => {
                let idx = self.counters.texts;
                self.counters.texts += 1;
                let body = self.sugar(toks);
                let caps = self.captures();
                let holes = self.holes.clone();
                let push_stmt = quote! {
                    #holes.texts.push(::std::rc::Rc::new(move || (#body).to_string()));
                };
                self.push(with_shadows(&caps, toks, push_stmt));
                Ok(
                    quote! { #k::runtime::template::TemplateNode::Text(#k::runtime::template::TextTpl { hole: ::std::option::Option::Some(#idx), literal: "" }) },
                )
            }
            Node::Children(id) => {
                let n = self.g.children_count.get();
                if n >= 1 {
                    return Err(Error::new(
                        id.span(),
                        "component!: `children` slot used more than once — \
                         a component may declare the children slot only once",
                    ));
                }
                self.g.children_count.set(n + 1);
                Ok(quote! { #k::runtime::template::TemplateNode::Children })
            }
            Node::Element(el) => self.walk_element(el),
            Node::Component(cu) => self.walk_component(cu),
            Node::If { cond, then, els } => self.walk_if(cond, then, els.as_deref()),
            Node::For {
                var,
                list,
                key,
                body,
            } => self.walk_for(var, list, key.as_ref(), body),
        }
    }
}

impl<'g> Walker<'g> {
    fn wrap(&self, caps: &[Capture], scan: &TokenStream2, inner: TokenStream2) -> TokenStream2 {
        with_shadows(caps, scan, inner)
    }

    fn handler_rc(&self, expr: &Expr) -> Result<TokenStream2> {
        let (param, body, is_block) = closure_parts(expr)
            .ok_or_else(|| Error::new(expr.span(), "component!: handler must be a closure"))?;
        let ev: Ident = param.unwrap_or_else(|| Ident::new("__rs_ev", Span::call_site()));
        let ev_ty = &self.g.event_ty;
        let mut rebinds = TokenStream2::new();
        for c in &self.g.captures {
            if matches!(
                self.g.kinds.get(&c.name.to_string()),
                Some(DeclKind::State | DeclKind::Memo | DeclKind::DataProp)
            ) {
                let n = &c.name;
                // Clone first (String props etc. are not Copy).
                rebinds.extend(quote! { let mut #n = #n.clone(); });
            }
        }
        if let Some(it) = &self.row_item {
            rebinds.extend(quote! { let #it = #it.clone(); });
        }
        let body_block = if is_block {
            body
        } else {
            quote! {{ let _ = #body; }}
        };
        Ok(quote! {
            ::std::rc::Rc::new(move |#ev: &mut #ev_ty| {
                #[allow(unused_mut)]
                { #rebinds #body_block }
            })
        })
    }

    fn walk_element(&mut self, el: &Element) -> Result<TokenStream2> {
        let k = &self.g.k;
        let tn = &self.g.k;
        let holes = self.holes.clone();
        let caps = self.captures();
        let mut attr_ts: Vec<TokenStream2> = Vec::new();
        let mut cond_ts: Vec<TokenStream2> = Vec::new();
        let mut class_hole_ts = quote! { ::std::option::Option::None };
        let mut value_ts = quote! { ::std::option::Option::None };
        let mut event_ts: Vec<TokenStream2> = Vec::new();

        for (aname, aval) in &el.attrs {
            let an = lit_str(&aname.to_string(), aname.span());
            match aval {
                AttrVal::Static(l) => {
                    let sl = lit_str(&l.value(), l.span());
                    attr_ts.push(quote! { (#an, #tn::runtime::template::AttrVal::Static(#sl)) });
                }
                AttrVal::Hole(toks) => {
                    let idx = self.counters.attrs;
                    self.counters.attrs += 1;
                    let body = self.sugar(toks);
                    let h = self.holes.clone();
                    let stmt =
                        quote! { #h.attrs.push(::std::rc::Rc::new(move || (#body).to_string())); };
                    self.push(self.wrap(&caps, toks, stmt));
                    attr_ts.push(quote! { (#an, #tn::runtime::template::AttrVal::Hole(#idx)) });
                }
            }
        }
        for (cname, ctoks) in &el.cond_classes {
            let idx = self.counters.conds;
            self.counters.conds += 1;
            let cn = lit_str(&cname.to_string(), cname.span());
            let body = self.sugar(ctoks);
            let h = self.holes.clone();
            let stmt =
                quote! { #h.cond_classes.push(::std::rc::Rc::new(move || -> bool { #body })); };
            self.push(self.wrap(&caps, ctoks, stmt));
            cond_ts.push(quote! { (#cn, #idx) });
        }
        if let Some(ctoks) = &el.class_hole {
            let idx = self.counters.class_lists;
            self.counters.class_lists += 1;
            let body = self.sugar(ctoks);
            let h = self.holes.clone();
            let stmt = quote! {
                #h.class_lists.push(::std::rc::Rc::new(move || -> ::std::vec::Vec<::std::string::String> { #body }));
            };
            self.push(self.wrap(&caps, ctoks, stmt));
            class_hole_ts = quote! { ::std::option::Option::Some(#idx) };
        }
        if let Some(vtoks) = &el.value {
            let idx = self.counters.values;
            self.counters.values += 1;
            // Two-way binding needs the Signal handle itself, not
            // its value: bare state/memo idents push the handle
            // (builder registers it; reads stay sugar'd elsewhere).
            let body = match single_ident(vtoks) {
                Some(id)
                    if matches!(
                        self.g.kinds.get(&id.to_string()),
                        Some(DeclKind::State | DeclKind::DataProp)
                    ) =>
                {
                    quote! { #id }
                }
                _ => quote! { #k::reactive::Signal::new({ #vtoks }) },
            };
            let stmt = quote! { #holes.values.push({ #body }); };
            self.push(self.wrap(&caps, vtoks, stmt));
            value_ts = quote! { ::std::option::Option::Some(#idx) };
        }
        for (ename, expr, _hp) in &el.events {
            let kind = event_kind(&ename.to_string());
            let idx = self.counters.events;
            self.counters.events += 1;
            let rc = self.handler_rc(expr)?;
            let kn = lit_str(kind, ename.span());
            let stmt = quote! { #holes.events.push(#rc); };
            // Shadow-wrap like every other hole kind: without it
            // the handler's `move` closure consumes a non-Copy
            // capture (a `for` row item) and later holes in the
            // same element borrow the moved value (E0382).
            self.push(self.wrap(&caps, &expr.to_token_stream(), stmt));
            event_ts.push(quote! { (#kn, #idx) });
        }

        let child_ts = self.walk_nodes(&el.children)?;
        let tag = builtin_tag(&el.tag.to_string());
        let tag_lit = lit_str(tag, el.tag.span());
        let class_lits = static_strs(&el.classes);
        let id_ts = match &el.id {
            Some(i) => {
                let il = lit_str(&i.to_string(), i.span());
                quote! { ::std::option::Option::Some(#il) }
            }
            None => quote! { ::std::option::Option::None },
        };
        Ok(quote! {
            #tn::runtime::template::TemplateNode::Element(#tn::runtime::template::ElementTpl {
                tag: #tag_lit,
                id: #id_ts,
                classes: &[#(#class_lits),*],
                cond_classes: ::std::vec![#(#cond_ts),*],
                class_hole: #class_hole_ts,
                attrs: ::std::vec![#(#attr_ts),*],
                events: ::std::vec![#(#event_ts),*],
                value_hole: #value_ts,
                children: ::std::vec![#(#child_ts),*],
            })
        })
    }
}

/// Slice the `style { … }` block text (D4 primary): read the
/// source file at the brace spans' line/col, strip the outer
/// braces; token-join fallback when spans degraded.
fn slice_style(comp: &Component) -> String {
    if let Some((open, close, toks)) = &comp.style {
        let (s, e) = (open.start(), close.end());
        if s.line != 0
            && let Ok(src) = std::fs::read_to_string(&comp.file)
        {
            let start_off = line_col_to_offset(&src, s.line, s.column);
            let end_off = line_col_to_offset(&src, e.line, e.column);
            if let (Some(a), Some(b)) = (start_off, end_off)
                && a < b
                && b <= src.len()
            {
                let inner = &src[a..b];
                let inner = inner.strip_prefix('{').unwrap_or(inner);
                let inner = inner.strip_suffix('}').unwrap_or(inner);
                return inner.to_string();
            }
        }
        let _ = toks;
        return toks.to_string();
    }
    String::new()
}

fn line_col_to_offset(src: &str, line: usize, col: usize) -> Option<usize> {
    if line == 0 {
        return None;
    }
    let mut off = 0usize;
    for _ in 1..line {
        let nl = src[off..].find('\n')? + off;
        off = nl + 1;
    }
    // column is a byte col over the line's bytes in proc-macro2.
    let abs = off.checked_add(col)?;
    if abs <= src.len() { Some(abs) } else { None }
}

fn dummy_factory(k: &TokenStream2) -> TokenStream2 {
    quote! {
        ::std::rc::Rc::new(
            |_ctx: &mut #k::runtime::template::MountCtx,
             _p: ::std::option::Option<#k::runtime::node::NodeId>|
             -> #k::runtime::template::Mounted {
                panic!("RuSS component!: internal hole placeholder reached")
            },
        )
    }
}

impl<'g> Walker<'g> {
    fn walk_if(
        &mut self,
        cond: &TokenStream2,
        then: &[Node],
        els: Option<&[Node]>,
    ) -> Result<TokenStream2> {
        let k = &self.g.k;
        let ctx_ty = quote! { #k::runtime::template::MountCtx };
        let nid_ty = &self.g.nid;
        let mty = &self.g.mounted_ty;
        let holes = self.holes.clone();
        let id = self.counters.ifs;
        self.counters.ifs += 1;
        let dummy = dummy_factory(k);
        self.push(quote! { #holes.ifs.push(#dummy); });
        self.push(quote! { #holes.if_conds.push(::std::rc::Rc::new(|| false)); });

        let then_ts = self.walk_nodes(then)?;
        let else_ts = match els {
            Some(e) => self.walk_nodes(e)?,
            None => Vec::new(),
        };

        let caps = self.g.captures.clone();
        let body = self.sugar(cond);
        let stmt = quote! {
            #holes.if_conds[#id] = ::std::rc::Rc::new(move || -> bool { #body });
        };
        self.push(self.wrap(&caps, cond, stmt));

        let agg = &self.g.agg;
        self.push(quote! {
            #holes.ifs[#id] = ::std::rc::Rc::new(
                move |__rs_ctx: &mut #ctx_ty,
                      __rs_parent: ::std::option::Option<#nid_ty>| -> #mty {
                    let __rs_taken = __rs_ctx.holes.if_conds[#id]();
                    let __rs_cells = __rs_ctx.cells.clone();
                    let __rs_m = if __rs_taken {
                        __rs_ctx.mount_fragment(&[#(#then_ts),*], __rs_parent)
                    } else {
                        __rs_ctx.mount_fragment(&[#(#else_ts),*], __rs_parent)
                    };
                    #agg(__rs_m, __rs_cells)
                },
            );
        });
        Ok(quote! { #k::runtime::template::TemplateNode::If { id: #id } })
    }

    fn walk_for(
        &mut self,
        var: &Ident,
        list: &TokenStream2,
        key: Option<&TokenStream2>,
        body: &[Node],
    ) -> Result<TokenStream2> {
        let k = &self.g.k;
        let ctx_ty = quote! { #k::runtime::template::MountCtx };
        let nid_ty = &self.g.nid;
        let mty = &self.g.mounted_ty;
        let holes = self.holes.clone();
        let id = self.counters.fors;
        self.counters.fors += 1;
        let dummy = dummy_factory(k);
        self.push(quote! { #holes.fors.push(#dummy); });

        let row_holes = Ident::new("__rs_row_holes", Span::call_site());
        let mut row_walker = Walker {
            g: self.g,
            counters: Counters::default(),
            stmts: Vec::new(),
            holes: row_holes.clone(),
            row_item: Some(var.clone()),
        };
        let row_ts = row_walker.walk_nodes(body)?;
        let row_stmts = std::mem::take(&mut row_walker.stmts);

        let list_body = self.sugar(list);
        let caps = self.g.captures.clone();
        let list_cl = {
            let stmt = quote! { move || -> ::std::vec::Vec<_> { #list_body } };
            self.wrap(&caps, list, stmt)
        };
        let var_c = var.clone();
        let row_body_expr = quote! { {
            let #var_c = ::std::clone::Clone::clone(__rs_item);
            let mut #row_holes = #k::runtime::template::HoleSet::default();
            #(#row_stmts)*
            let __rs_saved2 = __rs_rctx.holes.clone();
            __rs_rctx.holes = ::std::rc::Rc::new(#row_holes);
            let __rs_m2 = __rs_rctx.mount_fragment(&[#(#row_ts),*], __rs_parent);
            __rs_rctx.holes = __rs_saved2;
            #k::runtime::template::aggregate(__rs_m2, __rs_rctx.cells.clone())
        } };
        let call = match key {
            Some(key_toks) => {
                let key_body = self.sugar(key_toks);
                let stmt = quote! { move |__rs_item_ref| { let #var_c = ::std::clone::Clone::clone(__rs_item_ref); #key_body } };
                let key_cl = self.wrap(&caps, key_toks, stmt);
                quote! { __rs_ctx.mount_for_keyed(#list_cl, #key_cl, move |__rs_rctx: &mut #ctx_ty, __rs_item| #row_body_expr) }
            }
            None => {
                quote! { __rs_ctx.mount_for_indexed(#list_cl, move |__rs_rctx: &mut #ctx_ty, __rs_item| #row_body_expr) }
            }
        };

        self.push(quote! {
            #holes.fors[#id] = ::std::rc::Rc::new(move |__rs_ctx: &mut #ctx_ty, __rs_parent: ::std::option::Option<#nid_ty>| -> #mty {
                let __rs_saved_holes = __rs_ctx.holes.clone();
                let __rs_out = { #call };
                __rs_ctx.holes = __rs_saved_holes;
                __rs_out
            });
        });
        Ok(quote! { #k::runtime::template::TemplateNode::For { id: #id } })
    }

    fn convert_prop(
        &self,
        cu: &ComponentUse,
        pname: &Ident,
        toks: &TokenStream2,
    ) -> Result<TokenStream2> {
        let k = &self.g.k;
        let pty = format_ident!("{}Props", cu.name);
        // Callback props don't exist on the use-side type here —
        // child props struct fields are all data (Memo) in v1;
        // a declared `callback` prop is Rc<dyn Fn> and the child
        // declares its own type. Conversion for callback fields
        // is handled by kind lookup below.
        let _ = (k, pty);
        let id_opt = single_ident(toks);
        let is_lit = is_single_literal(toks);
        let is_clo = is_closure_toks(toks);
        if let Some(id) = &id_opt {
            match self.g.kinds.get(&id.to_string()) {
                Some(DeclKind::DataProp) => {
                    let n = id;
                    return Ok(quote! { #n.clone() });
                }
                Some(DeclKind::State) => {
                    let n = id;
                    return Ok(
                        quote! { #k::reactive::Memo::const_from_signal(#n.clone(), |__rs_s| __rs_s.get()) },
                    );
                }
                Some(DeclKind::Memo) => {
                    let n = id;
                    return Ok(quote! { #n });
                }
                Some(DeclKind::CallbackProp) => {
                    let n = id;
                    return Ok(quote! { #n.clone() });
                }
                _ => {}
            }
        }
        if is_lit {
            return Ok(quote! { #k::reactive::Signal::new(#toks) });
        }
        if is_clo {
            return Err(Error::new(
                pname.span(),
                format!(
                    "component!: prop `{pname}` got a closure, but `{}` declares it as                      a data prop — declare it `callback {pname}: …` in {}Props if it is a                      function, or wrap the value",
                    cu.name, cu.name
                ),
            ));
        }
        // General expression: memo-backed, reads parent signals.
        Ok(quote! { #k::reactive::Memo::new(move || ::std::clone::Clone::clone(&(#toks))) })
    }

    fn walk_component(&mut self, cu: &ComponentUse) -> Result<TokenStream2> {
        let k = &self.g.k;
        let ctx_ty = quote! { #k::runtime::template::MountCtx };
        let nid_ty = &self.g.nid;
        let mty = &self.g.mounted_ty;
        let holes = self.holes.clone();
        let id = self.counters.components;
        self.counters.components += 1;
        let dummy = dummy_factory(k);
        self.push(quote! { #holes.components.push(#dummy); });

        let props_ty_name = format_ident!("{}Props", cu.name);
        let child_name = cu.name.clone();
        let mut field_stmts: Vec<TokenStream2> = Vec::new();
        let caps = self.captures();
        let mut prop_lets: Vec<TokenStream2> = Vec::new();
        for (pname, toks, _is_cl) in &cu.props {
            let conv = self.convert_prop(cu, pname, toks)?;
            let stmt = quote! { let #pname = #conv; };
            // Closure-token props are captured whole (no token use below).
            // Shadow lets inline (no wrapping block: `wrap`'s
            // `{ … }` would scope the `let` to the block, and
            // the factory below captures the binding by name).
            let present = idents_in(toks);
            let shadows = shadow_lets(&caps, &present);
            prop_lets.push(quote! { #shadows #stmt });
            field_stmts.push(quote! { #pname, });
        }
        for st in prop_lets {
            self.push(st);
        }
        // Children fragment: walked with shared counters; its
        // pushes land in self.stmts at parent mount time (creator
        // holes) — which is correct: child nodes address creator
        // holes, and the factory mounts them later under the
        // creator scope class (D6).
        let child_ts = self.walk_nodes(&cu.children)?;
        let creator_scope = lit_str(&self.g.scope_id, Span::call_site());
        let agg = &self.g.agg;
        let _ = agg;
        // Converted prop values are bound at the creator mount
        // and MOVED into the factory closure (they are Copy
        // handles / Rc callbacks, so the move is a handle copy);
        // the factory then just names them in the struct literal.
        self.push(quote! {
            #holes.components[#id] = ::std::rc::Rc::new(
                move |__rs_ctx: &mut #ctx_ty,
                      __rs_parent: ::std::option::Option<#nid_ty>| -> #mty {
                    let __rs_children = {
                        let __rs_child_nodes: ::std::vec::Vec<#k::runtime::template::TemplateNode> =
                            ::std::vec![#(#child_ts),*];
                        ::std::option::Option::Some(::std::rc::Rc::new(
                            move |__rs_cctx: &mut #ctx_ty,
                                  __rs_cparent: ::std::option::Option<#nid_ty>| -> #mty {
                                __rs_cctx.with_scope_class(
                                    ::std::option::Option::Some(::std::string::ToString::to_string(#creator_scope)),
                                    |__rs_c2| {
                                        let __rs_cm = __rs_c2.mount_fragment(&__rs_child_nodes, __rs_cparent);
                                        #k::runtime::template::aggregate(__rs_cm, __rs_c2.cells.clone())
                                    },
                                )
                            },
                        ) as #k::runtime::template::FactoryHole)
                    };
                    let __rs_props = #props_ty_name {
                        #(#field_stmts)*
                    };
                    #child_name::__rs_mount_component(__rs_ctx, __rs_parent, __rs_props, __rs_children)
                },
            );
        });
        Ok(quote! { #k::runtime::template::TemplateNode::Component { id: #id } })
    }
}

fn gen_component(comp: &Component) -> Result<TokenStream2> {
    let k = crate_path();
    let name = &comp.name;
    let name_s = name.to_string();
    let mc = quote! { #k::runtime::template::MountCtx };
    let nid = quote! { #k::runtime::node::NodeId };
    let mounted_ty = quote! { #k::runtime::template::Mounted };
    let event_ty = quote! { #k::runtime::input::Event };
    let scope_lit = lit_str(&comp.scope_id, Span::call_site());
    let line_mapped = comp.line_mapped;
    let file_lit = lit_str(&comp.file, Span::call_site());

    let view_nodes = &comp.view.0;
    let single = view_nodes.len() == 1 && matches!(view_nodes.first(), Some(Node::Element(_)));

    let mut kinds: HashMap<String, DeclKind> = HashMap::new();
    let mut reactive: HashSet<String> = HashSet::new();
    let mut captures: Vec<Capture> = Vec::new();
    if let Some(props) = &comp.props {
        for d in props {
            if d.callback {
                kinds.insert(d.name.to_string(), DeclKind::CallbackProp);
                captures.push(Capture {
                    name: d.name.clone(),
                    kind: CapKind::Rc,
                });
            } else {
                kinds.insert(d.name.to_string(), DeclKind::DataProp);
                reactive.insert(d.name.to_string());
                captures.push(Capture {
                    name: d.name.clone(),
                    kind: CapKind::Copy,
                });
            }
        }
    }
    for s in &comp.states {
        kinds.insert(s.name.to_string(), DeclKind::State);
        reactive.insert(s.name.to_string());
        captures.push(Capture {
            name: s.name.clone(),
            kind: CapKind::Copy,
        });
    }
    for m in &comp.memos {
        kinds.insert(m.name.to_string(), DeclKind::Memo);
        reactive.insert(m.name.to_string());
        captures.push(Capture {
            name: m.name.clone(),
            kind: CapKind::Copy,
        });
    }
    for f in &comp.helpers {
        kinds.insert(f.name.to_string(), DeclKind::Helper);
        captures.push(Capture {
            name: f.name.clone(),
            kind: CapKind::Rc,
        });
    }

    let g = Gen {
        k: k.clone(),
        nid: nid.clone(),
        mounted_ty: mounted_ty.clone(),
        event_ty: event_ty.clone(),
        agg: quote! { #k::runtime::template::aggregate },
        reactive,
        kinds,
        captures,
        scope_id: comp.scope_id.clone(),
        children_count: Cell::new(0),
    };

    let holes_id = Ident::new("__rs_holes", Span::call_site());
    let mut walker = Walker {
        g: &g,
        counters: Counters::default(),
        stmts: Vec::new(),
        holes: holes_id.clone(),
        row_item: None,
    };
    let root_nodes = walker.walk_nodes(view_nodes)?;
    let stmts = std::mem::take(&mut walker.stmts);

    let root_ts = if single {
        root_nodes.into_iter().next().unwrap()
    } else {
        quote! {
            #k::runtime::template::TemplateNode::Element(#k::runtime::template::ElementTpl {
                tag: "div",
                id: ::std::option::Option::None,
                classes: &[],
                cond_classes: ::std::vec![],
                class_hole: ::std::option::Option::None,
                attrs: ::std::vec![],
                events: ::std::vec![],
                value_hole: ::std::option::Option::None,
                children: ::std::vec![#(#root_nodes),*],
            })
        }
    };

    let style_text = slice_style(comp);
    let style_lit = lit_str(&style_text, Span::call_site());

    let dev_field = if cfg!(feature = "hot-reload") {
        let blocks: Vec<TokenStream2> = comp
            .spans
            .iter()
            .map(|(b, open, close)| {
                let bl = lit_str(b, Span::call_site());
                let (st, en) = (open.start(), close.end());
                let (sl, sc, el, ec) = (
                    st.line as u32,
                    st.column as u32,
                    en.line as u32,
                    en.column as u32,
                );
                quote! { (::std::string::ToString::to_string(#bl), #sl, #sc, #el, #ec) }
            })
            .collect();
        quote! {
            dev: ::std::option::Option::Some(#k::runtime::template::DevMeta {
                file: ::std::string::ToString::to_string(#file_lit),
                name: ::std::string::ToString::to_string(#name_s),
                blocks: ::std::vec![#(#blocks),*],
                line_mapped: #line_mapped,
            }),
        }
    } else {
        quote! {}
    };

    let props_name = format_ident!("{}Props", name);
    let props_struct = match &comp.props {
        None => quote! {},
        Some(decls) => {
            let fields: Vec<TokenStream2> = decls
                .iter()
                .map(|d| {
                    let fname = &d.name;
                    let ty = &d.ty;
                    if d.callback {
                        quote! { pub #fname: #ty }
                    } else {
                        let inner = data_prop_inner(ty);
                        quote! { pub #fname: #k::reactive::Memo<#inner> }
                    }
                })
                .collect();
            quote! {
                #[derive(::std::clone::Clone)]
                pub struct #props_name { #(#fields),* }
            }
        }
    };

    let state_lets: Vec<TokenStream2> = comp
        .states
        .iter()
        .map(|s| {
            let n = &s.name;
            let init = &s.init;
            let ann = match &s.ty {
                Some(t) => quote! { : #k::reactive::Signal<#t> },
                None => TokenStream2::new(),
            };
            quote! { let #n #ann = #k::reactive::Signal::new(#init); }
        })
        .collect();

    let memo_lets: Vec<TokenStream2> = comp
        .memos
        .iter()
        .map(|m| {
            let n = &m.name;
            let e = &m.expr;
            // Memo captures in-scope bindings by move: shadow before.
            let present = idents_in(e);
            let caps: Vec<Capture> = g
                .captures
                .iter()
                .filter(|c| present.contains(&c.name.to_string()))
                .cloned()
                .collect();
            let lets = shadow_lets(&caps, &present);
            let ann = match &m.ty {
                Some(t) => quote! { : #k::reactive::Memo<#t> },
                None => TokenStream2::new(),
            };
            quote! { #lets let #n #ann = #k::reactive::Memo::new(move || #e); }
        })
        .collect();

    let helper_lets: Vec<TokenStream2> = comp.helpers.iter().map(|f| {
        let n = &f.name;
        let params = &f.params;
        let ret = match &f.ret { Some(t) => quote! { -> #t }, None => quote! {} };
        let body = &f.body;
        quote! { let #n: ::std::rc::Rc<dyn ::std::ops::Fn(#params) #ret> = ::std::rc::Rc::new(move |#params| #ret #body); }
    }).collect();

    let props_params: Vec<TokenStream2> = match &comp.props {
        None => Vec::new(),
        Some(decls) => decls
            .iter()
            .map(|d| {
                let n = &d.name;
                quote! { let #n = __rs_props.#n; }
            })
            .collect(),
    };
    let props_sig = if comp.props.is_some() {
        quote! { __rs_props: #props_name }
    } else {
        quote! { __rs_props: () }
    };
    let empty_props = quote! { () };

    let tpl_fn = Ident::new("__rs_unique_template", Span::call_site());
    let tpl_fn_name = format_ident!("__rs_template_{}", name_s.to_lowercase());

    let mount_fn = if comp.props.is_none() {
        quote! {
            pub fn mount(
                __rs_ctx: &mut #mc,
                __rs_parent: ::std::option::Option<#nid>,
            ) -> #mounted_ty {
                Self::__rs_mount_component(__rs_ctx, __rs_parent, #empty_props, ::std::option::Option::None)
            }
        }
    } else {
        TokenStream2::new()
    };
    let out = quote! {
        #[allow(non_camel_case_types)]
        pub struct #name;

        impl #k::prelude::Component for #name {
            const NAME: &'static str = #name_s;
        }


        #props_struct

        fn #tpl_fn_name() -> &'static #k::runtime::template::Template {
            static __RS_TPL: ::std::sync::OnceLock<#k::runtime::template::Template> =
                ::std::sync::OnceLock::new();
            __RS_TPL.get_or_init(|| #k::runtime::template::Template {
                #dev_field
                root: #root_ts,
                style: #style_lit,
                scope_id: #scope_lit,
            })
        }

        impl #name {
            pub const __RS_LINE_MAPPED: bool = #line_mapped;
            pub const __RS_SCOPE: &str = #scope_lit;
            pub fn __rs_mount_component(
                __rs_ctx: &mut #mc,
                __rs_parent: ::std::option::Option<#nid>,
                #props_sig,
                __rs_children: ::std::option::Option<#k::runtime::template::FactoryHole>,
            ) -> #mounted_ty {
                let __rs_tpl: &'static #k::runtime::template::Template = #tpl_fn_name();
                __rs_ctx.register_styles(__rs_tpl);
                #(#state_lets)*
                #(#memo_lets)*
                #(#helper_lets)*
                #(#props_params)*
                let __rs_saved_holes = __rs_ctx.holes.clone();
                let __rs_saved_children = __rs_ctx.children.clone();
                __rs_ctx.children = __rs_children;
                let mut #holes_id = #k::runtime::template::HoleSet::default();
                #(#stmts)*
                __rs_ctx.holes = ::std::rc::Rc::new(#holes_id);
                let __rs_m = __rs_ctx.mount(__rs_tpl, __rs_parent);
                __rs_ctx.holes = __rs_saved_holes;
                __rs_ctx.children = __rs_saved_children;
                __rs_m
            }
            #mount_fn
        }
    };
    let _ = tpl_fn;
    Ok(out)
}

#[proc_macro]
pub fn component(input: TokenStream) -> TokenStream {
    let ts = TokenStream2::from(input);
    let comp = match syn::parse2::<Component>(ts) {
        Ok(c) => c,
        Err(e) => return e.to_compile_error().into(),
    };
    match gen_component(&comp) {
        Ok(out) => out.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

#[cfg(test)]
mod scope_parity_tests {
    use super::scope_id_for;

    #[test]
    fn scope_id_matches_rs_style_algorithm() {
        // Pinned against rs_style::scope_id_for (parse.rs:291):
        // FNV-1a64 over normalized path + '\n' + name. The
        // literal below is that function's output for these
        // inputs, computed by hand from the same constants.
        assert_eq!(
            scope_id_for("examples/rs_window.rs", "Counter"),
            "rs-counter-74485904ec5c5618"
        );
        // Backslash normalization (Windows paths hash identically).
        assert_eq!(
            scope_id_for("examples\\rs_window.rs", "Counter"),
            scope_id_for("examples/rs_window.rs", "Counter")
        );
    }
}
