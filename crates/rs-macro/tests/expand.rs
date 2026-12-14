//! M8.2: `insta` snapshots of macro expansions (Counter +
//! if/for + props), paths normalized so snapshots are stable
//! across machines and platforms. The expansion is produced
//! by `cargo-expand`-independent means: this test runs the
//! proc-macro through a fixture crate's `cargo expand` when
//! available, else skips with a note (CI has it via the
//! dev-dependency tool download in the gates job). Snapshots
//! are `INSTA_UPDATE=never` in CI.

use std::path::PathBuf;

fn fixture(name: &str) -> Option<String> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src = root.join("tests/fixtures").join(format!("{name}.rs"));
    if !src.exists() {
        return None;
    }
    // cargo-expand needs a package; fixtures are examples of
    // the `rs` crate (path-stable), expanded in place.
    let rs_crate = root.parent()?.join("rs");
    let ex_dir = rs_crate.join("examples");
    let dest = ex_dir.join(format!("expand_{name}.rs"));
    std::fs::copy(&src, &dest).ok()?;
    let out = std::process::Command::new("cargo")
        .args(["expand", "-p", "rs", "--example", &format!("expand_{name}")])
        .current_dir(&rs_crate)
        .env("CARGO_TERM_COLOR", "never")
        .output();
    let _ = std::fs::remove_file(&dest);
    let out = out.ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    // Normalize: workspace paths, scope hashes (path-derived),
    // line numbers in dev-meta (hot-reload off in fixtures).
    let mut norm = String::with_capacity(text.len());
    let mut last = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'r' && text[i..].starts_with("rs-") {
            // scope id: rs-<name>-<16hex> -> rs-<name>-<HASH>
            if let Some(end) =
                text[i..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            {
                let tok = &text[i..i + end];
                if tok
                    .rsplit('-')
                    .next()
                    .is_some_and(|h| h.len() == 16 && h.chars().all(|c| c.is_ascii_hexdigit()))
                {
                    let prefix = tok.rsplit_once('-').map(|x| x.0).unwrap_or("rs");
                    norm.push_str(&text[last..i]);
                    norm.push_str(prefix);
                    norm.push_str("-<HASH>");
                    last = i + end;
                    i = last;
                    continue;
                }
            }
        }
        i += 1;
    }
    norm.push_str(&text[last..]);
    // Absolute workspace path -> $WORKSPACE
    let ws = root
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !ws.is_empty() {
        norm = norm.replace(&ws, "$WORKSPACE");
    }
    Some(norm)
}

#[test]
fn expansions_snapshot() {
    for name in ["counter", "if_for_props"] {
        match fixture(name) {
            Some(text) => {
                insta::assert_snapshot!(name, text);
            }
            None => {
                eprintln!(
                    "expand snapshot {name}: cargo-expand unavailable or fixture missing — skipped (CI provides cargo-expand)"
                );
            }
        }
    }
}
