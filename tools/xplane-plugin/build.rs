//! PROTOTYPE spike (bead-svv).
//!
//! X-Plane provides XPLM symbols at plugin load time; the build must not link
//! them. On macOS/Linux, allow undefined symbols in the cdylib (this also
//! keeps `cargo test` linkable). Windows links against the SDK import lib
//! instead (see README).

fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "macos" || os == "linux" {
        println!("cargo:rustc-link-arg=-Wl,-undefined,dynamic_lookup");
    }
    if os == "windows" {
        // Link the XPLM import stub from the X-Plane SDK 4.30 (XPLM_64.lib,
        // redistributed from the SDK zip); X-Plane's XPLM.dll satisfies the
        // imports at plugin load time.
        println!(
            "cargo:rustc-link-search=native={}",
            std::env::var("CARGO_MANIFEST_DIR").unwrap()
        );
        println!("cargo:rustc-link-lib=dylib=XPLM_64");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=XPLM_64.lib");
}
