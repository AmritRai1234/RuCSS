rs::prelude::component! {
    Bad
    state n = 0;
    styles { .x { color: red; } }
    view { box { text { n } } }
}
fn main() {}
