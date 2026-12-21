//! Joining downloaded media without re-encoding, in Rust: a video and an audio file into one file. Used by the `dx`
//! command line after the engine has the pieces; ffmpeg is only a fallback for pairs these can't join.

pub mod mkv;
pub mod mp4;
pub mod ts;

use std::path::Path;

/// Joins `video` and `audio` into `out`, by what the files are (not their names):
/// fragmented MP4 + fragmented MP4 into an MP4, WebM/Matroska + WebM/Matroska into a WebM/MKV.
pub fn join_av(video: &Path, audio: &Path, out: &Path) -> Result<(), String> {
    let out_ext = out.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let (vm, am) = (mp4::is_mp4(video), mp4::is_mp4(audio));
    let (vk, ak) = (mkv::is_mkv(video), mkv::is_mkv(audio));
    if vm && am && matches!(out_ext.as_str(), "mp4" | "m4v" | "mov" | "m4a") {
        return mp4::join(video, audio, out);
    }
    if vk && ak && matches!(out_ext.as_str(), "webm" | "mkv" | "mka") {
        return mkv::join(video, audio, out);
    }
    Err(format!(
        "the Rust muxer joins mp4+mp4 into .mp4 and webm+webm into .webm/.mkv, not {}+{} into .{out_ext}",
        if vm { "mp4" } else if vk { "webm" } else { "unknown" },
        if am { "mp4" } else if ak { "webm" } else { "unknown" },
    ))
}

/// Rewraps a single MPEG-TS stream (H.264 and/or AAC) into an MP4 at `out`, without re-encoding. Other codecs give
/// an error: the caller falls back to ffmpeg, or keeps the stream as a `.ts` file, which every player reads.
pub fn remux_single(input: &Path, out: &Path) -> Result<(), String> {
    if !ts::is_ts(input) {
        return Err(format!("{} is not an MPEG-TS file", input.display()));
    }
    ts::remux(input, out)
}
