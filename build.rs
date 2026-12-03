// The self-contained MinGW shipped with the windows-gnu Rust toolchain lacks
// some import libraries (e.g. libshlwapi.a) that dependencies request with
// #[link]. The symbols themselves come from windows-targets' import library,
// so an empty archive is enough to satisfy the linker.
fn main() {
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.ends_with("windows-gnu") {
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
        for lib in ["shlwapi"] {
            let p = out.join(format!("lib{lib}.a"));
            if !p.exists() {
                std::fs::write(&p, b"!<arch>\n").unwrap();
            }
        }
        println!("cargo:rustc-link-search=native={}", out.display());
    }
    println!("cargo:rerun-if-changed=build.rs");
}
