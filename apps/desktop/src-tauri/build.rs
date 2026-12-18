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

    // ADR-005 (user decision 4, 2026-10-24): optionally embed a default
    // assistant API key at BUILD time (DEEPFLUX_AGENT_KEY env). Family
    // installers built with it are zero-config; the public landing
    // installer builds without it. The Credential Manager always wins.
    // The value is written whole to OUT_DIR — never echoed, never in
    // source control.
    let key = std::env::var("DEEPFLUX_AGENT_KEY").unwrap_or_default();
    let dest = std::env::var("OUT_DIR").expect("OUT_DIR");
    std::fs::write(format!("{dest}/agent_key.txt"), key.trim()).expect("write agent_key.txt");
    println!("cargo:rerun-if-env-changed=DEEPFLUX_AGENT_KEY");

    // ADR-020: the embedded circle key (DEEPFLUX_CIRCLE_KEY /
    // DEEPFLUX_FAMILY_BUILD) went with src/directory.rs — the sealed circle
    // directory was removed.

    tauri_build::build()
}
