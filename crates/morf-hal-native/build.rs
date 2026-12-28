#[path = "src/assembly.rs"]
mod assembly;

fn main() {
    println!("cargo:rerun-if-changed=src/assembly.rs");
    println!("cargo:rustc-check-cfg=cfg(native_gpu)");
    let feature = match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => "VULKAN",
        Ok("macos") => "METAL",
        Ok("windows") => "D3D11",
        _ => return,
    };
    if std::env::var_os(format!("CARGO_FEATURE_{feature}_FFI")).is_none() {
        return;
    }
    println!("cargo:rustc-cfg=native_gpu");
    if feature != "VULKAN" {
        return;
    }

    let mut modules = String::from("[");
    for name in [
        "quad.vert",
        "quad.frag",
        "post.vert",
        "post.frag",
        "stroke.vert",
        "stroke.frag",
    ] {
        let path = format!("shaders/{name}.spvasm");
        println!("cargo:rerun-if-changed={path}");
        let text = std::fs::read_to_string(&path).expect("read built-in shader");
        let words = assembly::assemble_spirv(&text).unwrap_or_else(|e| panic!("{path} {e}"));
        modules.push_str(&format!("&{words:?},"));
    }
    let out =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
    std::fs::write(out.join("modules.rs"), modules + "]").expect("write built-in shader modules");
}
