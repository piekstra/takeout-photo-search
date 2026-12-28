fn main() {
    // Bake in the target triple for self-update asset selection.
    println!(
        "cargo:rustc-env=BUILD_TARGET={}",
        std::env::var("TARGET").unwrap()
    );
    link_clang_runtime();
}

/// ONNX Runtime asks for the version of macOS through a function of clang's
/// runtime library, which rustc does not link by itself.
fn link_clang_runtime() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let found = std::process::Command::new("clang")
        .arg("--print-file-name=libclang_rt.osx.a")
        .output();
    let path = found.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    // Only the name comes back when there is none.
    let folder = path.ok().and_then(|p| {
        let folder = std::path::Path::new(&p).parent()?.to_path_buf();
        folder.is_absolute().then_some(folder)
    });
    let Some(folder) = folder else {
        println!(
            "cargo:warning=clang and its runtime library are not found (xcode-select --install); \
             if linking fails on ___isPlatformVersionAtLeast, this is why"
        );
        return;
    };
    println!("cargo:rustc-link-search={}", folder.display());
    println!("cargo:rustc-link-lib=static:-bundle=clang_rt.osx");
}
