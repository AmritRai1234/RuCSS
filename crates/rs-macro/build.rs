//! Emits `cfg(rs_stable)` when the toolchain is not nightly,
//! so trybuild snapshots (whose stderr wording is
//! channel-specific) only run where they were blessed (CI
//! pins stable; local dev defaults to nightly).
fn main() {
    let out = std::process::Command::new("rustc")
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    println!("cargo::rustc-check-cfg=cfg(rs_stable)");
    if !out.contains("nightly") {
        println!("cargo::rustc-cfg=rs_stable");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
