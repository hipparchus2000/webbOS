//! Build-profile cfg for security gating.
//!
//! `debug_assertions` cannot distinguish dev from release here
//! (the workspace dev profile sets `debug-assertions = false`),
//! so expose the Cargo profile as `cfg(lenaos_release)` instead.
//! Used to refuse the `test-ca` feature in release builds: the
//! TEST-ONLY TLS trust anchor must never ship in one.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(lenaos_release)");
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo:rustc-cfg=lenaos_release");
    }
    println!("cargo:rerun-if-env-changed=PROFILE");
}
