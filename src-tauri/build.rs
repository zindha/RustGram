fn main() {
    // Slint 1.19 is pinned in Cargo.toml; the styled-text type and the StyledText
    // element (used for native, webview-free message formatting) require it.
    // @tr() strings live in translations/ar/LC_MESSAGES/rustgram.po. Keeping the
    // Arabic catalog out of Slint functions avoids inlining a ~470-branch lookup
    // into every call site, which pushed the build script past 5 GB of RAM.
    let config = slint_build::CompilerConfiguration::new()
        .with_edition((1, 19))
        .with_bundled_translations("translations")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/app.slint", config)
        .expect("Failed to compile the RustGram interface");
    #[cfg(target_os = "windows")]
    if let Ok(lib_dir) = std::env::var("NTGCALLS_LIB_DIR") {
        let dll = std::path::Path::new(&lib_dir).join("ntgcalls.dll");
        if dll.is_file() {
            let mut destinations =
                vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ntgcalls.dll")];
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
