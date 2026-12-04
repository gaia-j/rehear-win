fn main() {
    println!("cargo:rerun-if-changed=resources");
    let target_windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let host_windows = std::env::var("HOST").map(|h| h.contains("windows")).unwrap_or(false);
    if !target_windows {
        return;
    }
    let target_gnu = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu");
    if !host_windows && target_gnu {
        // Cross-compiling with MinGW from Linux/macOS: embed-resource uses
        // x86_64-w64-mingw32-windres.
        embed_resource::compile("resources/rehear.rc", embed_resource::NONE)
            .manifest_required()
            .expect("could not compile resources/rehear.rc with windres");
        return;
    }
    if !host_windows {
        // Type-checking from another OS (`cargo check --target ...-windows-msvc`):
        // there is no RC.EXE, and resources are not needed to check the code.
        println!("cargo:warning=cross-checking: Windows resources (icons, manifest) not compiled");
        return;
    }
    // Icons, manifest (Common Controls v6, per-monitor DPI v2) and version info are
    // mandatory for a real build.
    embed_resource::compile("resources/rehear.rc", embed_resource::NONE)
        .manifest_required()
        .expect("could not compile resources/rehear.rc (is the Windows SDK installed?)");
}
