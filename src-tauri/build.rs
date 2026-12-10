fn main() {
    // Slint 1.19 is pinned in Cargo.toml; the styled-text type and the StyledText
    // element (used for native, webview-free message formatting) require it.
    let config = slint_build::CompilerConfiguration::new().with_edition((1, 19));
    slint_build::compile_with_config("ui/app.slint", config)
        .expect("Failed to compile the RustGram interface");
    #[cfg(target_os = "windows")]
    if let Ok(lib_dir) = std::env::var("NTGCALLS_LIB_DIR") {
        let dll = std::path::Path::new(&lib_dir).join("ntgcalls.dll");
        if dll.is_file() {
            let mut destinations = vec![
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ntgcalls.dll"),
            ];
            if let Ok(out_dir) = std::env::var("OUT_DIR") {
                if let Some(profile_dir) = std::path::Path::new(&out_dir).ancestors().nth(3) {
                    destinations.push(profile_dir.join("ntgcalls.dll"));
                    destinations.push(profile_dir.join("deps").join("ntgcalls.dll"));
                }
            }
            for destination in destinations {
                let _ = std::fs::copy(&dll, destination);
            }
        }
    }
}
