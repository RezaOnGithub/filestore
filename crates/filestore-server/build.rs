//! A release build embeds the web UI from `web/dist` (see `src/web.rs`), so
//! the UI must be built first. Debug builds read `web/dist` at run time and
//! need nothing from here.

use std::path::Path;

fn main() {
    // rust-embed embeds the files exactly when debug assertions are off.
    if std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some() {
        println!("cargo::rerun-if-changed=build.rs");
        return;
    }
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    // A rebuilt UI is embedded again.
    println!("cargo::rerun-if-changed={}", dist.display());
    if !dist.join("index.html").is_file() {
        println!(
            "cargo::error=a release build embeds the web UI, but web/dist/index.html is missing; \
             run `npm install && npm run build` in web/ first"
        );
    }
}
