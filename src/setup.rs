//! FFmpeg is installed separately, so check for it before anything needs it.

/// Explains how to install FFmpeg if Windows cannot load it.
#[cfg(windows)]
pub fn check_ffmpeg() -> Result<(), String> {
    use std::ffi::{CString, c_char, c_void};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(name: *const c_char) -> *mut c_void;
    }
    // Looks beside the program first, then in the folders on PATH.
    let missing = include_str!("ffmpeg_dlls.txt").lines().find(|dll| {
        let name = CString::new(*dll).expect("plain file name");
        // SAFETY: a valid C string. The library stays loaded for later use.
        unsafe { LoadLibraryA(name.as_ptr()) }.is_null()
    });
    match missing {
        None => Ok(()),
        Some(dll) => Err(format!(
            "GIF Stitcher needs FFmpeg 8 (shared build). {dll} was not found.\n\n\
             To install it, right-click setup.ps1 beside this program and choose \
             Run with PowerShell. Then open GIF Stitcher again."
        )),
    }
}

/// Elsewhere the system's package manager installs FFmpeg with the program.
#[cfg(not(windows))]
pub fn check_ffmpeg() -> Result<(), String> {
    Ok(())
}
