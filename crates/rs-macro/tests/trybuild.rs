//! M8.2: macro error cases, pinned on stable CI. trybuild
//! stderr snapshots include the local toolchain's diagnostic
//! wording, which differs between nightly (dev) and stable
//! (CI), so this test only runs on stable (`cfg(rs_stable)`
//! from build.rs). Cases: `tests/cases/*.rs` + blessed
//! `.stderr` siblings.

#[test]
fn macro_errors() {
    #[cfg(rs_stable)]
    {
        let t = trybuild::TestCases::new();
        t.compile_fail("tests/cases/*.rs");
    }
    #[cfg(not(rs_stable))]
    {
        // Nightly locally: bless with TRYBUILD=overwrite when
        // intentionally changing errors, then re-pin on stable.
    }
}
