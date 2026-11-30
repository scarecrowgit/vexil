//! The UI is embedded from `crates/vexil-ui/dist` (built by Trunk). Make sure the directory
//! exists so a server-only build works before the UI has been built.
fn main() {
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../vexil-ui/dist");
    if !dist.exists() {
        let _ = std::fs::create_dir_all(&dist);
    }
    println!("cargo:rerun-if-changed=../vexil-ui/dist");
    println!("cargo:rerun-if-changed=build.rs");
}
