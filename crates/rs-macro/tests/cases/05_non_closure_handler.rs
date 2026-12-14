fn f() {}
rs::prelude::component! {
    Bad
    view { box { button on_click(f) { "x" } } }
}
fn main() {}
