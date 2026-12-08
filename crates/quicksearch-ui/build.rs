//! Embeds `app.manifest` (common controls v6, per-monitor DPI, asInvoker) with the linker, so
//! no resource compiler is needed. Also reads `assets/update-key.pub` if present so the built-in
//! updater can verify signed GitHub releases.

use std::path::Path;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let dir = Path::new(&manifest_dir);
    println!("cargo:rerun-if-changed=app.manifest");

    let key_path = dir.join("..").join("..").join("assets").join("update-key.pub");
    println!("cargo:rerun-if-changed={}", key_path.display());
    let key = std::fs::read_to_string(&key_path).map(|s| s.trim().to_owned()).unwrap_or_default();
    println!("cargo:rustc-env=QUICKSEARCH_UPDATE_KEY={key}");

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let manifest = dir.join("app.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    }
}
