//! M8.3: the `rs-todo` example component driven headlessly —
//! type in the field, press Add, toggle a row done, delete a
//! row. Compiling `examples/rs_todo.rs` only proves it parses;
//! this proves the macro-built UI behaves (two-way `value`,
//! add handler, keyed `for` rows with per-row signals, `if`
//! empty-state).

use rs::prelude::*;
use rs::runtime::input::{InputEvent, MouseButton};
use rs::runtime::node::{NodeId, NodeKind};
use rs::runtime::pipeline::Pipeline;
use rs::style::parse::parse_stylesheet;

#[derive(Clone, PartialEq)]
pub struct Todo {
    pub id: i32,
    pub title: String,
    pub done: Signal<bool>,
}

// Mirror of examples/rs_todo.rs's TodoApp (same component text).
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
        .add { background: #4f46e5; color: #ffffff; padding: 8px 14px;
               cursor: pointer; flex-shrink: 0; }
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

fn empty_pipe() -> Pipeline {
    let (rules, w, _kf) = parse_stylesheet("", "empty.css");
    assert!(w.is_empty(), "{w:?}");
    Pipeline::new(rs::runtime::node::NodeArena::new(), rules)
}

fn children_of(pipe: &Pipeline, id: NodeId) -> Vec<NodeId> {
    pipe.arena_ref()
        .get(id)
        .map(|n| n.children.clone())
        .unwrap_or_default()
}

fn text_of(pipe: &Pipeline, id: NodeId) -> String {
    match &pipe.arena_ref().get(id).map(|n| n.kind.clone()) {
        Some(NodeKind::Text(t)) => t.clone(),
        _ => panic!("node {id:?} is not text"),
    }
}

fn all_text(pipe: &Pipeline, id: NodeId, out: &mut Vec<String>) {
    let arena = pipe.arena_ref();
    let node = arena.get(id).expect("node");
    if let NodeKind::Text(t) = &node.kind {
        out.push(t.clone());
    }
    let kids = node.children.clone();
    drop(arena);
    for k in kids {
        all_text(pipe, k, out);
    }
}

fn click_at(pipe: &mut Pipeline, id: NodeId) {
    let (x, y, w, h) = pipe.rect_of(id);
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    pipe.dispatch(InputEvent::PointerPress {
        x: cx,
        y: cy,
        button: MouseButton::Left,
    });
    pipe.dispatch(InputEvent::PointerRelease {
        x: cx,
        y: cy,
        button: MouseButton::Left,
    });
}

fn focus_at(pipe: &mut Pipeline, id: NodeId) {
    click_at(pipe, id);
}

#[test]
fn todo_app_end_to_end_headless() {
    let _guard = rs::reactive::install_runtime();
    rs::reactive::set_defer_flush(false);
    let mut pipe = empty_pipe();
    let mounted = {
        let mut ctx = pipe.mount_ctx(Default::default());
        TodoApp::mount(&mut ctx, None)
    };
    let root = mounted.root.expect("root");
    pipe.frame((500.0, 400.0));

    // card children: [title, row(input, add), empty-branch, draft-echo]
    let card_kids = children_of(&pipe, root);
    assert_eq!(
        card_kids.len(),
        4,
        "title/row/if-branch/draft: {card_kids:?}"
    );
    let row_kids = children_of(&pipe, card_kids[1]);
    let (input_id, add_id) = (row_kids[0], row_kids[1]);

    // Empty state visible initially.
    let mut texts = Vec::new();
    all_text(&pipe, root, &mut texts);
    assert!(
        texts.iter().any(|t| t.contains("Nothing here yet")),
        "empty state: {texts:?}"
    );

    // Type "buy milk" into the field (two-way value(draft) syncs
    // field -> signal; the echo text at the bottom shows it).
    focus_at(&mut pipe, input_id);
    pipe.dispatch(InputEvent::TextInput("buy milk".into()));
    pipe.frame((500.0, 400.0));
    assert_eq!(text_of(&pipe, card_kids[3]), "buy milk", "draft echo");

    // Press Add: row appears, draft clears, empty state goes away.
    click_at(&mut pipe, add_id);
    pipe.frame((500.0, 400.0));
    assert_eq!(text_of(&pipe, card_kids[3]), "", "draft cleared after add");
    let mut texts = Vec::new();
    all_text(&pipe, root, &mut texts);
    assert!(texts.iter().any(|t| t == "buy milk"), "row text: {texts:?}");
    assert!(
        !texts.iter().any(|t| t.contains("Nothing here yet")),
        "empty state gone: {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t == "✓"),
        "unchecked: no checkmark yet: {texts:?}"
    );

    // Toggle done via the row's check button.
    let after_add = children_of(&pipe, root);
    // The for fragment's row mounts as a direct card child;
    // find it by its title text.
    let item = after_add
        .iter()
        .copied()
        .find(|k| {
            let mut t = Vec::new();
            all_text(&pipe, *k, &mut t);
            t.iter().any(|x| x == "buy milk")
        })
        .expect("todo row mounted");
    let item_kids = children_of(&pipe, item);
    assert_eq!(item_kids.len(), 3, "check/title/del: {item_kids:?}");
    click_at(&mut pipe, item_kids[0]);
    pipe.frame((500.0, 400.0));
    let mut texts = Vec::new();
    all_text(&pipe, root, &mut texts);
    assert!(
        texts.iter().any(|t| t == "✓"),
        "checkmarked after toggle: {texts:?}"
    );

    // Delete via ×: row gone, empty state back.
    click_at(&mut pipe, item_kids[2]);
    pipe.frame((500.0, 400.0));
    let mut texts = Vec::new();
    all_text(&pipe, root, &mut texts);
    assert!(
        texts.iter().any(|t| t.contains("Nothing here yet")),
        "empty state back after delete: {texts:?}"
    );
    drop(mounted);
}

/// Regression: the field used to collapse to 18px (padding only)
/// because an empty input has zero intrinsic width and `.field`
/// had no grow/width. It must now fill the row beside Add.
#[test]
fn layout_input_fills_row_not_smoshed() {
    let _guard = rs::reactive::install_runtime();
    rs::reactive::set_defer_flush(false);
    let mut pipe = empty_pipe();
    let mounted = {
        let mut ctx = pipe.mount_ctx(Default::default());
        TodoApp::mount(&mut ctx, None)
    };
    let root = mounted.root.expect("root");
    pipe.frame((960.0, 600.0));

    let (_cx, _cy, card_w, _ch) = pipe.rect_of(root);
    assert!(card_w >= 500.0, "card width {card_w} (smoshed card?)");

    let card_kids = children_of(&pipe, root);
    let row_kids = children_of(&pipe, card_kids[1]);
    let (input_id, add_id) = (row_kids[0], row_kids[1]);
    let (ix, _iy, iw, ih) = pipe.rect_of(input_id);
    let (_ax, _ay, aw, _ah) = pipe.rect_of(add_id);
    assert!(iw > 180.0, "input width {iw} (was 18px collapsed)");
    assert!(ih >= 30.0, "input height {ih}");
    assert!(aw >= 40.0, "Add button width {aw}");

    assert!(
        ix + iw <= _cx + card_w,
        "input right edge {} past card right edge {}",
        ix + iw,
        _cx + card_w
    );

    // Add a todo through the UI, then measure the checkbox:
    // it must be a ~24x24 box, not a glyph sliver.
    focus_at(&mut pipe, input_id);
    pipe.dispatch(InputEvent::TextInput("measure me".into()));
    pipe.frame((960.0, 600.0));
    click_at(&mut pipe, add_id);
    pipe.frame((960.0, 600.0));
    let kids_now = children_of(&pipe, root);
    let item = kids_now
        .iter()
        .copied()
        .find(|k| {
            let mut t = Vec::new();
            all_text(&pipe, *k, &mut t);
            t.iter().any(|x| x == "measure me")
        })
        .expect("todo row mounted");
    let check_id = children_of(&pipe, item)[0];
    let (_kx, _ky, kw, kh) = pipe.rect_of(check_id);
    assert!(
        kw >= 20.0 && kh >= 20.0,
        "checkbox is {kw}x{kh} — not a box (was a text sliver)"
    );
    drop(mounted);
}
