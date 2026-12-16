// Embeds the app icon and the version information into the Windows executable.
fn main() {
    println!("cargo:rerun-if-changed=assets/icon/SquirrelDisk.ico");
    println!("cargo:rerun-if-changed=packaging/windows/squirreldisk.rc");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // the version comes from Cargo.toml, so it never falls behind a release
        let var = |k: &str| std::env::var(k).unwrap_or_default();
        let root = std::path::PathBuf::from(var("CARGO_MANIFEST_DIR"));
        let icon = root.join("assets/icon/SquirrelDisk.ico").to_string_lossy().replace('\\', "\\\\");
        let rc = std::fs::read_to_string(root.join("packaging/windows/squirreldisk.rc"))
            .expect("packaging/windows/squirreldisk.rc")
            .replace("@ICON@", &icon)
            .replace("@MAJOR@", &var("CARGO_PKG_VERSION_MAJOR"))
            .replace("@MINOR@", &var("CARGO_PKG_VERSION_MINOR"))
            .replace("@PATCH@", &var("CARGO_PKG_VERSION_PATCH"))
            .replace("@VERSION@", &var("CARGO_PKG_VERSION"));
        let out = std::path::PathBuf::from(var("OUT_DIR")).join("squirreldisk.rc");
        std::fs::write(&out, rc).expect("write squirreldisk.rc");
        embed_resource::compile(&out, embed_resource::NONE).manifest_optional().ok();
    }
}
