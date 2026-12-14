//! `rs-todo`: the first real UI built entirely with the
//! `component!` macro (M8.3). `cargo run --example rs-todo`.
//!
//! Type in the field, press **Add** (or Enter is not wired yet —
//! the button is the way in), rows appear, click a row's checkbox
//! button to toggle it done (strikethrough class), click × to
//! remove. Empty state shows through the `if` branch.

use rs::prelude::*;

/// One todo row's data. `done` is a per-row signal so toggling a
/// row re-renders only that row's cond-class hole.
#[derive(Clone, PartialEq)]
pub struct Todo {
    pub id: i32,
    pub title: String,
    pub done: Signal<bool>,
}

component! {
    TodoApp
    state draft = String::new();
    state todos: Vec<Todo> = Vec::new();
    state next_id = 1;
    view {
        box.card {
            box.title { text { "RuSS Todos" } }
            box.row {
                input.field value(draft) placeholder("What needs doing?") {}
                button.add on_click(|| {
                    let t = draft.get();
                    if !t.trim().is_empty() {
                        let mut list = todos.get();
                        list.push(Todo {
                            id: next_id.get(),
                            title: t.trim().to_string(),
                            done: Signal::new(false),
                        });
                        next_id.set(next_id.get() + 1);
                        todos.set(list);
                        draft.set(String::new());
                    }
                }) { "Add" }
            }
            if todos.get().is_empty() {
                box.empty { text { "Nothing here yet — add your first todo." } }
            } else {
                for todo in todos key todo.id {
                    box.item.done(todo.done.get()) {
                        button.check on_click(|| {
                            todo.done.set(!todo.done.get());
                        }) { box.mark { if todo.done.get() { "✓" } else { "" } } }
                        text { todo.title.clone() }
                        button.del on_click(|| {
                            let mut list = todos.get();
                            list.retain(|t| t.id != todo.id);
                            todos.set(list);
                        }) { "×" }
                    }
                }
            }
            text { draft }
        }
    }
    style {
        .card { display: flex; flex-direction: column; gap: 12px; padding: 20px;
                width: 560px; background: #14151f; color: #e5e7eb; }
        .title { font-size: 22px; color: #ffffff; }
        .row { display: flex; flex-direction: row; gap: 8px; }
        .field { background: #1e1f2e; color: #ffffff; padding: 8px;
                 cursor: text; border-color: #2e2f45; border-width: 1px;
                 flex-grow: 1; flex-shrink: 1; min-width: 0px; }
        .field:focus { border-color: #f59e0b; border-width: 2px; }
        .add { background: #4f46e5; color: #ffffff; padding: 8px 14px;
               cursor: pointer; flex-shrink: 0; }
        .add:hover { background: #6366f1; }
        .add:active { background: #3730a3; }
        .empty { color: #8b8fa3; font-size: 13px; padding: 8px; }
        .item { display: flex; flex-direction: row; gap: 8px; padding: 8px;
                background: #1e1f2e; }
        .item.done { color: #71717a; }
        .check { display: flex; align-items: center; justify-content: center;
                 width: 24px; height: 24px; flex-shrink: 0; cursor: pointer;
                 background: #2a2b40; border-color: #4f46e5; border-width: 2px;
                 border-radius: 6px; }
        .mark { color: #ffffff; font-size: 16px; }
        .del { background: transparent; color: #f87171; padding: 2px 8px;
               cursor: pointer; flex-shrink: 0; }
    }
}

fn main() {
    let _guard = rs::reactive::install_runtime();
    rs::reactive::set_defer_flush(true);

    let (rules, warnings, _kf) = rs::style::parse_stylesheet("", "rs-todo.css");
    for w in &warnings {
        eprintln!("rs-todo css warning: {w}");
    }
    let pipe = rs::runtime::Pipeline::new(rs::runtime::node::NodeArena::new(), rules);
    let mut ctx = pipe.mount_ctx(Default::default());
    let _mounted = TodoApp::mount(&mut ctx, None);
    drop(ctx);

    eprintln!("RuSS: rs-todo — type, press Add, click the checkbox/× on rows.");
    rs::run_interactive(TodoApp, rs::platform::Session::new(pipe));
}
