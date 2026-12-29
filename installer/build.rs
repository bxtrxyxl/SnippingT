fn main() {
    slint_build::compile("ui/installer.slint").expect("Slint build failed");
    #[cfg(windows)]
    {
        // Only release binaries require administrator rights, so debug `cargo test` can run
        // from an unelevated shell without triggering UAC (os error 740).
        if std::env::var("PROFILE").as_deref() == Ok("release") {
            println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
            println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'");
        }
    }
}
