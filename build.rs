use std::path::PathBuf;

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
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        delay_load_ffmpeg();
    }
}

/// Load FFmpeg on first use, so the program can start and explain what to do
/// when it is not installed. See src/setup.rs.
fn delay_load_ffmpeg() {
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-changed=src/ffmpeg_dlls.txt");
    let Some(ffmpeg) = std::env::var_os("FFMPEG_DIR").map(PathBuf::from) else {
        return;
    };
    let target = std::env::var("TARGET").unwrap();
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    for dll in include_str!("src/ffmpeg_dlls.txt").lines() {
        // The .lib files that come with FFmpeg are made by MinGW, and
        // Microsoft's linker cannot delay those. Make its own kind instead.
        let (name, _) = dll.split_once('-').expect("versioned DLL name");
        let exports = ffmpeg.join("lib").join(dll).with_extension("def");
        let status = find_msvc_tools::find(&target, "lib.exe")
            .expect("lib.exe from the Visual Studio C++ build tools")
            .args(["/nologo", "/machine:x64"])
            .arg(format!("/def:{}", exports.display()))
            .arg(format!("/name:{dll}"))
            .arg(format!(
                "/out:{}",
                out.join(name).with_extension("lib").display()
            ))
            .stdout(std::process::Stdio::null())
            .status()
            .expect("run lib.exe");
        assert!(status.success(), "lib.exe failed for {dll}");
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
    println!("cargo:rustc-link-search=native={}", out.display());
}
