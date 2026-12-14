//! RuSS `component!` proc-macro (spec §7).
//!
//! **M8.2 SPIKE:** compiles the exact Section 3 Counter including
//! `button.primary on_click(|| count += 1)` with FnMut closure rebinding
//! via per-call `let mut <name> = <name>;` shadowing.
//!
//! The spike parses `state name = init;` declarations, `view { ... }`
//! blocks (`.class` suffixes, `on_*` event handlers, `text { ... }`,
//! `if`/`for` control flow), and `style { ... }` blocks. It generates:
//!   1. A `struct <Name>` implementing `rs::prelude::Component`.
//!   2. An associated `fn states()` creating all declared `Signal`s.
//!   3. A `fn view()` returning a `Template` + `HoleSet` consumed by
//!      `Pipeline::mount_component`.
//!   4. FnMut rebinding in event closures: `on_click(|| count += 1)` becomes
//!      `|_ev| { let mut count = count; let mut f = || count += 1; f(); }`.

use proc_macro::TokenStream;
use quote::quote;
use syn::{
    Expr, Ident, LitStr, Token,
    parse::{Parse, ParseStream, Result},
    parse_macro_input,
    token::{Brace, Paren, Semi},
};

/// One `state name = init;` declaration.
struct StateDecl {
    name: Ident,
    init: Expr,
}

/// One `view` element node (spike-level parse).
#[allow(dead_code)]
enum ViewNode {
    /// `text { expr }` or `text { "literal" }`
    Text {
        hole: Option<Expr>,
        literal: Option<LitStr>,
    },
    /// `tag.class... { children }` with optional `on_click(closure)` etc.
    Element {
        tag: Ident,
        classes: Vec<Ident>,
        events: Vec<(Ident, Expr)>,
        children: Vec<ViewNode>,
    },
    /// `if cond { ... } else { ... }`
    If {
        cond: Expr,
        then: Vec<ViewNode>,
        r#else: Option<Vec<ViewNode>>,
    },
    /// `for item in list { ... }`
    For {
        var: Ident,
        list: Expr,
        body: Vec<ViewNode>,
    },
}

/// One `style { ... }` block — captured verbatim as a string literal.
struct StyleBlock(LitStr);

/// The full `component!` input: blocks in any order, `view` required.
struct ComponentInput {
    states: Vec<StateDecl>,
    view: Vec<ViewNode>,
    style: Option<StyleBlock>,
}

impl Parse for ComponentInput {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut states = Vec::new();
        let mut view: Option<Vec<ViewNode>> = None;
        let mut style: Option<StyleBlock> = None;

        while !input.is_empty() {
            let ahead: Ident = input.parse()?;
            if ahead == "state" {
                let name: Ident = input.parse()?;
                input.parse::<Token![=]>()?;
                let init: Expr = input.parse()?;
                input.parse::<Semi>()?;
                states.push(StateDecl { name, init });
            } else if ahead == "view" {
                let content;
                syn::braced!(content in input);
                view = Some(parse_view_children(&content)?);
            } else if ahead == "style" {
                let content;
                syn::braced!(content in input);
                // Capture raw CSS tokens between { ... } as a single string,
                // joining with no separator so `.card` stays `.card` not
                // `. card`.
                let mut css_parts = Vec::new();
                while !content.is_empty() {
                    let tt: proc_macro2::TokenTree = content.parse()?;
                    css_parts.push(tt.to_string());
                }
                let css = css_parts.join("");
                let span = proc_macro2::Span::call_site();
                style = Some(StyleBlock(LitStr::new(&css, span)));
            } else if ahead == "memo" || ahead == "fn" {
                let _ = input.parse::<Expr>()?;
                if input.peek(Semi) {
                    input.parse::<Semi>()?;
                }
            } else {
                return Err(syn::Error::new(
                    ahead.span(),
                    "expected `state`, `view`, or `style` block",
                ));
            }
        }

        let view = view.ok_or_else(|| {
            syn::Error::new(
                proc_macro2::Span::call_site(),
                "component! requires a `view { ... }` block",
            )
        })?;

        Ok(ComponentInput {
            states,
            view,
            style,
        })
    }
}

/// Parse the children of a `view { ... }` block.
fn parse_view_children(input: ParseStream) -> Result<Vec<ViewNode>> {
    let mut nodes = Vec::new();
    while !input.is_empty() {
        if input.peek(LitStr) {
            let lit: LitStr = input.parse()?;
            nodes.push(ViewNode::Text {
                hole: None,
                literal: Some(lit),
            });
            continue;
        }
        if input.peek(Token![if]) {
            input.parse::<Token![if]>()?;
            let cond: Expr = input.parse()?;
            let then_content;
            syn::braced!(then_content in input);
            let then_nodes = parse_view_children(&then_content)?;
            let r#else = if input.peek(Token![else]) {
                input.parse::<Token![else]>()?;
                let else_content;
                syn::braced!(else_content in input);
                Some(parse_view_children(&else_content)?)
            } else {
                None
            };
            nodes.push(ViewNode::If {
                cond,
                then: then_nodes,
                r#else,
            });
            continue;
        }
        if input.peek(Token![for]) {
            input.parse::<Token![for]>()?;
            let var: Ident = input.parse()?;
            input.parse::<Token![in]>()?;
            let list: Expr = input.parse()?;
            let body_content;
            syn::braced!(body_content in input);
            let body_nodes = parse_view_children(&body_content)?;
            nodes.push(ViewNode::For {
                var,
                list,
                body: body_nodes,
            });
            continue;
        }

        // `text { expr }` or `text { "literal" }` — a text leaf node.
        // `text` is not a Rust keyword, so we peek for the ident followed by `{`.
        if input.peek(Ident) {
            let fork = input.fork();
            if let Ok(ident) = fork.parse::<Ident>()
                && ident == "text"
                && fork.peek(Brace)
            {
                input.parse::<Ident>()?; // consume `text`
                let content;
                syn::braced!(content in input);
                // Try to parse as a literal string first, then as an expression.
                if content.peek(LitStr) {
                    let lit: LitStr = content.parse()?;
                    nodes.push(ViewNode::Text {
                        hole: None,
                        literal: Some(lit),
                    });
                } else {
                    let expr: Expr = content.parse()?;
                    nodes.push(ViewNode::Text {
                        hole: Some(expr),
                        literal: None,
                    });
                }
                continue;
            }
        }

        // `box` is a Rust keyword but a valid built-in tag (spec §3).
        // Parse it as a keyword token and re-emit as an Ident.
        let tag: Ident = if input.peek(syn::Token![box]) {
            let _box_tok: syn::Token![box] = input.parse()?;
            Ident::new("box", proc_macro2::Span::call_site())
        } else {
            input.parse()?
        };
        let mut classes: Vec<Ident> = Vec::new();
        let mut events: Vec<(Ident, Expr)> = Vec::new();

        while input.peek(Token![.]) {
            input.parse::<Token![.]>()?;
            let class: Ident = input.parse()?;
            classes.push(class);
        }

        loop {
            let fork = input.fork();
            let ev_name: Ident = match fork.parse() {
                Ok(i) => i,
                Err(_) => break,
            };
            if !fork.peek(Paren) {
                break;
            }
            input.parse::<Ident>()?; // consume event name
            let _paren;
            syn::parenthesized!(_paren in input);
            let closure: Expr = _paren.parse()?;
            events.push((ev_name, closure));
        }

        let children = if input.peek(Brace) {
            let content;
            syn::braced!(content in input);
            parse_view_children(&content)?
        } else {
            Vec::new()
        };

        nodes.push(ViewNode::Element {
            tag,
            classes,
            events,
            children,
        });
    }
    Ok(nodes)
}

/// Generate `let name = Signal::new(init);` for each state.
/// Returns a Vec so each declaration can be repeated independently.
fn gen_state_decls(states: &[StateDecl]) -> Vec<proc_macro2::TokenStream> {
    states
        .iter()
        .map(|s| {
            let name = &s.name;
            let init = &s.init;
            quote! {
                let #name = rs::reactive::Signal::new(#init);
            }
        })
        .collect()
}

/// Generate an event-handler closure with FnMut rebinding for every
/// declared state. `on_click(|| count += 1)` becomes:
///
/// ```rust
/// move |_ev| {
///     let mut count = count;     // Copy handle, rebound mutable per call
///     let mut f = || count += 1; // user closure, refers to shadowed binding
///     f();
/// }
/// ```
///
/// The outer closure is `Fn(&mut Event)` (matches `EventHole`).
/// `Signal<T>` is `Copy` for all `T`, so `let mut count = count;` copies
/// the handle into a fresh mutable binding per call. The user closure
/// (`|| count += 1`) refers to the shadowed mutable binding.
#[allow(dead_code)]
fn gen_event_wrapper(events: &[(Ident, Expr)], state_names: &[Ident]) -> proc_macro2::TokenStream {
    let rebindings: Vec<_> = state_names
        .iter()
        .map(|name| {
            quote! {
                #[allow(unused_mut)]
                let mut #name = #name;
            }
        })
        .collect();

    // Multiple events: chain wrappers. Each event gets its own hole index
    // assigned by the caller; here we just generate the closure bodies.
    let closures: Vec<_> = events
        .iter()
        .map(|(_ev_name, closure)| {
            quote! {
                move |_ev| {
                    #(#rebindings)*
                    let mut f = #closure;
                    f();
                }
            }
        })
        .collect();

    quote! {
        #(#closures)*
    }
}

/// Generate code that builds `TemplateNode`s and pushes holes into `holes_var`.
/// Returns a comma-separated list of `TemplateNode` expressions (for sibling
/// children) plus side-effect statements that push into `holes_var`.
///
/// `hole_idx` is a running counter assigning deterministic hole numbers
/// (pre-order walk) — pinned by M8.2 insta snapshots.
fn gen_view(
    nodes: &[ViewNode],
    state_names: &[Ident],
    holes_var: &Ident,
    hole_idx: &mut usize,
) -> proc_macro2::TokenStream {
    let rt = quote::quote! { rs::runtime::template };
    let rc = quote::quote! { std::rc::Rc };

    let mut stmts = Vec::new(); // hole-push statements
    let mut parts = Vec::new(); // TemplateNode expressions

    for node in nodes {
        match node {
            ViewNode::Text { hole, literal } => {
                if let Some(expr) = hole {
                    let _idx = *hole_idx;
                    *hole_idx += 1;
                    stmts.push(quote! {
                        #holes_var.texts.push(#rc::new(move || #expr.get().to_string()));
                    });
                    parts.push(quote! {
                        #rt::TemplateNode::Text(#rt::TextTpl { hole: Some(#_idx), literal: "" })
                    });
                } else if let Some(lit) = literal {
                    parts.push(quote! {
                        #rt::TemplateNode::Text(#rt::TextTpl { hole: None, literal: #lit })
                    });
                }
            }
            ViewNode::Element {
                tag,
                classes,
                events,
                children,
            } => {
                // Tag names and class names must be string literals (&'static str),
                // not idents — `box` is a keyword, `text`/`button` are plain idents.
                let tag_str = LitStr::new(&tag.to_string(), tag.span());
                let class_lits: Vec<_> = classes
                    .iter()
                    .map(|c| LitStr::new(&c.to_string(), c.span()))
                    .collect();
                let children_code = gen_view(children, state_names, holes_var, hole_idx);

                // Push event holes, one per event, in order.
                let mut event_stmts = Vec::new();
                for (_ev_name, closure) in events {
                    let _idx = *hole_idx;
                    *hole_idx += 1;
                    // Generate the wrapper closure inline.
                    let rebindings: Vec<_> = state_names
                        .iter()
                        .map(|name| {
                            quote! {
                                #[allow(unused_mut)]
                                let mut #name = #name;
                            }
                        })
                        .collect();
                    event_stmts.push(quote! {
                        #holes_var.events.push(#rc::new(move |_ev| {
                            #(#rebindings)*
                            let mut f = #closure;
                            f();
                        }));
                    });
                }

                if events.is_empty() {
                    parts.push(quote! {
                        #rt::TemplateNode::Element(
                            #rt::ElementTpl::new(#tag_str)
                                .with_classes(&[#(#class_lits),*])
                                .with_children(#children_code)
                        )
                    });
                } else {
                    parts.push(quote! {
                        {
                            let mut __rs_el = #rt::ElementTpl::new(#tag_str)
                                .with_classes(&[#(#class_lits),*])
                                .with_children(#children_code);
                            #(#event_stmts)*
                            #rt::TemplateNode::Element(__rs_el)
                        }
                    });
                }
            }
            ViewNode::If { cond, then, r#else } => {
                let _idx = *hole_idx;
                *hole_idx += 1;
                stmts.push(quote! {
                    #holes_var.if_conds.push(#rc::new(move || #cond));
                });
                let _then_code = gen_view(then, state_names, holes_var, hole_idx);
                let _else_part = match r#else {
                    Some(r) => gen_view(r, state_names, holes_var, hole_idx),
                    None => quote! {},
                }; // spike: else not yet wired into TemplateNode::If
                parts.push(quote! {
                    #rt::TemplateNode::If { id: #_idx }
                });
            }
            ViewNode::For { var: _, list, body } => {
                let _idx = *hole_idx;
                *hole_idx += 1;
                stmts.push(quote! {
                    // spike: for list hole not yet wired
                    let _ = #list;
                });
                let _body_code = gen_view(body, state_names, holes_var, hole_idx);
                parts.push(quote! {
                    #rt::TemplateNode::For { id: #_idx }
                });
            }
        }
    }

    // Emit hole-push statements first, then the node expressions collected
    // into a Vec<TemplateNode>. Callers either take .next().unwrap() (root)
    // or pass directly to with_children (children).
    quote! {
        {
            #(#stmts)*
            vec![#(#parts),*]
        }
    }
}

#[proc_macro]
pub fn component(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as ComponentInput);

    let comp_name_str = input
        .states
        .first()
        .map(|s| {
            let mut name = s.name.to_string();
            if let Some(first) = name.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            name
        })
        .unwrap_or_else(|| "Counter".to_string());
    let comp_ident = Ident::new(&comp_name_str, proc_macro2::Span::call_site());

    let state_decls: Vec<_> = gen_state_decls(&input.states);

    let holes_var = Ident::new("__rs_holes", proc_macro2::Span::call_site());
    let mut hole_idx: usize = 0;
    let view_code = gen_view(
        &input.view,
        &input
            .states
            .iter()
            .map(|s| s.name.clone())
            .collect::<Vec<_>>(),
        &holes_var,
        &mut hole_idx,
    );

    let style_code = input
        .style
        .map(|StyleBlock(s)| quote! { Some(#s) })
        .unwrap_or_else(|| quote! { None });

    let expanded = quote! {
        /// Component generated by the M8.2 `component!` spike.
        pub struct #comp_ident;

        impl rs::prelude::Component for #comp_ident {
            const NAME: &'static str = #comp_name_str;
        }

        impl #comp_ident {
            /// Build all declared state signals. Called once at mount.
            pub fn states() {
                #(#state_decls)*
                let _ = ();
            }

            /// Build the view tree as a `Template` + `HoleSet` consumed by
            /// `Pipeline::mount_component`. Event closures are wrapped with
            /// per-call `let mut` rebinding for every declared state, turning
            /// `FnMut` user closures (like `|| count += 1`) into `Fn(&mut Event)`.
            #[allow(unused_variables, unused_mut)]
            pub fn view() -> (&'static rs::runtime::template::Template, rs::runtime::template::HoleSet) {
                use rs::runtime::template::{ElementTpl, HoleSet, Template, TemplateNode, TextTpl};
                use std::rc::Rc;

                #(#state_decls)*
                let mut #holes_var = HoleSet::default();

                // Build the template root (hole pushes happen inside).
                // gen_view returns a Vec<TemplateNode>; take the single root.
                let root = #view_code
                    .into_iter()
                    .next()
                    .expect("component! view requires exactly one root node");

                let tpl = Template {
                    root,
                    style: #style_code.unwrap_or(""),
                    scope_id: concat!("rs-", #comp_name_str, "-0001"),
                };
                let tpl: &'static Template = Box::leak(Box::new(tpl));

                (tpl, #holes_var)
            }

            /// Scoped CSS text (verbatim from the `style { ... }` block).
            pub const STYLE: Option<&'static str> = #style_code;
        }
    };

    expanded.into()
}
