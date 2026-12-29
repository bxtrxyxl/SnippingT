fn main() {
    slint_build::compile("ui/app.slint").expect("Slint build failed");
    #[cfg(windows)]
    {
        // The release binary always requests administrator rights; debug builds stay
        // launchable from a normal shell for local testing.
        if std::env::var("PROFILE").as_deref() == Ok("release") {
            println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
            println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'");
        }
    }
}
