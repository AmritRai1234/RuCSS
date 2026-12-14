rs::prelude::component! {
    Label
    props { text: String }
    view { box { text { text } } }
    style { .x { color: red; } }
}
rs::prelude::component! {
    Demo
    state flag = true;
    state items: Vec<(i32, &str)> = vec![(1, "one")];
    view {
        box {
            Label(text: "hi") {}
            if flag { text { "on" } } else { text { "off" } }
            for it in items key it.0 { text { it.1 } }
        }
    }
    style { .x { color: blue; } }
}
fn main() {}
