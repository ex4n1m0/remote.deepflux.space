//! What the core's integration tests share (not a test of its own).
//!
//! `mod common;` in a test file pulls this in; cargo does not compile
//! `tests/common/mod.rs` as a test binary. Each binary that does takes the
//! whole of it and uses a part, so what one never names is dead code to it
//! and live to another — hence the allow, and nothing wider.
#[allow(dead_code)]
pub mod stub_hub;
