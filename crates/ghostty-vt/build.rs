use std::env;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let dir = env::var_os("GHOSTTY_VT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("../../third_party/ghostty-vt-out"));
    let include = dir.join("include");
    let lib = dir.join("lib");
    let header = include.join("ghostty/vt.h");

    println!("cargo:rerun-if-env-changed=GHOSTTY_VT_DIR");
    println!("cargo:rerun-if-changed={}", header.display());
    println!("cargo:rerun-if-changed={}", lib.join("libghostty-vt.a").display());

    if !header.exists() {
        panic!(
            "libghostty-vt not found at {}. Run scripts/build-ghostty-vt.sh, \
             or set GHOSTTY_VT_DIR to its install prefix.",
            dir.display()
        );
    }

    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");

    let bindings = bindgen::Builder::default()
        .header(header.to_string_lossy())
        .clang_arg(format!("-I{}", include.display()))
        .clang_arg("-DGHOSTTY_STATIC")
        // C23 gives GHOSTTY_ENUM_TYPED enums a fixed `int` representation.
        .clang_arg("-std=c23")
        .allowlist_function("ghostty_.*")
        .allowlist_type("Ghostty.*")
        .allowlist_var("GHOSTTY_.*")
        .prepend_enum_name(false)
        .layout_tests(false)
        .generate()
        .expect("generating libghostty-vt bindings");

    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    bindings
        .write_to_file(out.join("bindings.rs"))
        .expect("writing bindings");
}
