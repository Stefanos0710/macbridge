// Explorer and pinned taskbar shortcuts read the icon from the exe's resources, not from the window icon.
fn main() {
    println!("cargo:rerun-if-changed=assets/macbridge.res");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bins={dir}/assets/macbridge.res");
    }
}
