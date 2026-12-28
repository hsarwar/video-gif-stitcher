fn main() {
    ffmpeg_the_third::init().expect("failed to initialize FFmpeg");
    println!(
        "video-gif-stitcher scaffold ready (avcodec {})",
        ffmpeg_the_third::codec::version()
    );
}
