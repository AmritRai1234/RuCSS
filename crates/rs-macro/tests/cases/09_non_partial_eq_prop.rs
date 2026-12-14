struct NoEq(i32);
rs::prelude::component! {
    Kid
    props { v: NoEq }
    view { box { text { "k" } } }
}
rs::prelude::component! {
    Bad
    state raw = NoEq(1);
    view { box { Kid(v: raw) {} } }
}
fn main() {}
