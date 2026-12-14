rs::prelude::component! {
    Bad
    state s = String::new();
    view { box id(s) { text { "x" } } }
}
fn main() {}
