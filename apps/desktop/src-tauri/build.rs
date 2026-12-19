fn main() {
    // Found 2026-12-12: on Windows this crate's own unit-test binary needs
    // the resource file `tauri_build` makes in OUT_DIR (why: the `extern`
    // block under `cfg(test)` in `lib.rs`), and takes it by name — this is
    // where it is looked up. The binaries take it by its full path already.
    // (At the top on purpose: a kit-only commit adds its lines at the end.)
    if let Ok(out) = std::env::var("OUT_DIR")
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
    {
        println!("cargo:rustc-link-search=native={out}");
    }

    // ADR-020: the embedded assistant key (DEEPFLUX_AGENT_KEY) went with the
    // user-key machinery — the account server holds the one model key now and
    // the app never sees it. The embedded circle key (DEEPFLUX_CIRCLE_KEY /
    // DEEPFLUX_FAMILY_BUILD) went with src/directory.rs earlier.

    tauri_build::build()
}
