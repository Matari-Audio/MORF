fn main() {
    println!("cargo:rustc-check-cfg=cfg(studio_font_override)");
    println!("cargo:rerun-if-env-changed=MORF_STUDIO_FONT_DIR");
    if std::env::var_os("MORF_STUDIO_FONT_DIR").is_some() {
        println!("cargo:rustc-cfg=studio_font_override");
    }
}
