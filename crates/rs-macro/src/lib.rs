//! RuSS `component!` proc-macro (spec §7).
//!
//! **Milestone note:** the real macro is M8. This M0 stub parses nothing
//! and expands to a unit struct implementing `rs::prelude::Component`, so
//! the workspace, examples and `rs::run(..)` wiring all type-check today.
//! It is replaced wholesale at M8 — do not build on its behaviour.

use proc_macro::TokenStream;
use quote::quote;

/// Defines a RuSS component from `state` / `memo` / `fn` / `view` / `style`
/// blocks (spec §3, §7).
///
/// M0 stub: accepts any token stream and emits a placeholder type. Real
/// parsing (static template + numbered holes + verbatim scoped CSS,
/// spec §7) lands at M8.
#[proc_macro]
pub fn component(input: TokenStream) -> TokenStream {
    let _ = input;
    quote! {
        /// Placeholder component emitted by the M0 `component!` stub.
        /// Replaced by the real template/holes expansion at M8 (spec §7).
        pub struct Counter;
        impl ::rs::prelude::Component for Counter {
            const NAME: &'static str = "Counter";
        }
    }
    .into()
}
