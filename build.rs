fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/splice.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/splice.ico")
            .set("ProductName", "GIF Stitcher")
            .set("FileDescription", "GIF Stitcher")
            .compile()
            .expect("Windows app icon");
    }
}
