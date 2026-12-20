//! Embeds `app.manifest` (per-monitor DPI awareness and themed controls).
fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{dir}\\app.manifest");
}
