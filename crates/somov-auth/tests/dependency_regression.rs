//! Dependency boundary regression tests.
//!
//! Production authentication code must depend on `somov-http`, not directly on
//! the native Reqwest adapter. Test-only helpers may use the native transport.

#[test]
fn production_sources_do_not_reference_reqwest() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let needle = concat!("req", "west");
    for file in [
        "src/lib.rs",
        "src/qobuz.rs",
        "src/tidal.rs",
        "src/token_manager.rs",
        "src/token_storage.rs",
    ] {
        let path = std::path::Path::new(manifest_dir).join(file);
        let source = std::fs::read_to_string(&path).expect("source file");
        let production = source
            .split("#[cfg(test)]")
            .next()
            .expect("production section");
        assert!(
            !production.contains(needle),
            "{file} must not depend on reqwest in production code"
        );
    }
}
