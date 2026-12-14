// .get() sugar rule: only a BARE ident naming declared
// state/memo auto-gets. `count * 2` uses count as written
// (a Signal), which fails with a confusing arith error —
// the fix is `count.get() * 2`. Pinned so the message a
// user sees stays the one documented.
rs::prelude::component! {
    Bad
    state count = 0;
    view { box { text { count * 2 } } }
}
fn main() {}
