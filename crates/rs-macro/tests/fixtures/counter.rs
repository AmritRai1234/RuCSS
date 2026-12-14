rs::prelude::component! {
    Counter
    state count = 0;
    view {
        box.card {
            text { count }
            button.primary on_click(|| count += 1) { "Add" }
        }
    }
    style {
        .card { display: flex; gap: 12px; padding: 16px; }
        .primary { background: #4f46e5; }
    }
}
fn main() {}
