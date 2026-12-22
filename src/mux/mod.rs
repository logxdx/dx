//! Muxing downloaded media without re-encoding, in Rust only: joining a video and an audio file, rewrapping an
//! MPEG-TS stream into MP4, and moving tracks between MP4 and Matroska/WebM (what `ffmpeg -c copy` does for them).
//!
//! - `mp4` / `mkv`: fast joins for the common pairs (fragmented MP4 + fragmented MP4, WebM + WebM) that copy whole
//!   fragments and clusters.
//! - `ts`: MPEG-TS to MP4 (H.264/HEVC, AAC/MP3/AC-3/E-AC-3).
//! - `demux` + `remux`: the general path for everything else: any MP4 (progressive or fragmented) or Matroska/WebM
//!   in, MP4 or Matroska/WebM out, sample by sample.

pub mod audio;
pub mod demux;
pub mod media;
pub mod mkv;
pub mod mp4;
pub mod ogg;
pub mod remux;
pub mod ts;

use media::TrackInfo;
use std::path::{Path, PathBuf};

fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// The first video and the first audio track found across `inputs` (in that order), each with its file.
fn pick(inputs: &[&Path]) -> Result<Vec<(PathBuf, TrackInfo)>, String> {
    let mut video: Option<(PathBuf, TrackInfo)> = None;
    let mut audio: Option<(PathBuf, TrackInfo)> = None;
    for p in inputs {
        for t in demux::read(p)? {
            if t.samples.is_empty() {
                continue;
            }
            let slot = if t.is_video() { &mut video } else { &mut audio };
            if slot.is_none() {
                *slot = Some((p.to_path_buf(), t));
            }
        }
    }
    let out: Vec<_> = video.into_iter().chain(audio).collect();
    if out.is_empty() {
        return Err("no audio or video tracks in the input".into());
    }
    Ok(out)
}

/// Whether every track in `inputs` can go into a file named `out` (MP4 can't hold VP8 or Vorbis; WebM holds only
/// VP8/VP9/AV1 with Opus/Vorbis). Err names what doesn't fit.
pub fn fits(inputs: &[&Path], out: &Path) -> Result<(), String> {
    let ext = ext_of(out);
    for (_, t) in pick(inputs)? {
        let ok = match ext.as_str() {
            "mp4" | "m4a" | "m4v" | "mov" => t.codec.in_mp4(),
            "webm" => t.codec.in_webm(),
            _ => true,
        };
        if !ok {
            return Err(format!("{} can't go in a .{ext}", t.codec.name()));
        }
    }
    Ok(())
}

/// Joins `video` and `audio` into `out` (the container by its extension: mp4/m4v/mov, mkv, webm).
pub fn join_av(video: &Path, audio: &Path, out: &Path) -> Result<(), String> {
    let out_ext = ext_of(out);
    let (vm, am) = (mp4::is_mp4(video), mp4::is_mp4(audio));
    let (vk, ak) = (mkv::is_mkv(video), mkv::is_mkv(audio));
    // The fast paths first; a pair they can't take (a progressive MP4, a live WebM) goes the general way.
    let fast = if vm && am && matches!(out_ext.as_str(), "mp4" | "m4v" | "mov") {
        Some(mp4::join(video, audio, out))
    } else if vk && ak && matches!(out_ext.as_str(), "webm" | "mkv") {
        Some(mkv::join(video, audio, out))
    } else {
        None
    };
    match fast {
        Some(Ok(())) => Ok(()),
        Some(Err(fast_err)) => remux_files(&[video, audio], out).map_err(|e| format!("{e} (fast join: {fast_err})")),
        None => remux_files(&[video, audio], out),
    }
}

/// Copies the first video and first audio track of `inputs` into `out`.
pub fn remux_files(inputs: &[&Path], out: &Path) -> Result<(), String> {
    // An MPEG-TS input (an HLS video rendition) is rewrapped into a scratch MP4 first: its frames are spread over
    // 188-byte packets, so they can't be copied from it in place. Raw AAC (HLS packed audio) is read where it is.
    let mut scratch: Vec<PathBuf> = Vec::new();
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut r = Ok(());
    for (i, p) in inputs.iter().enumerate() {
        if ts::is_ts(p) {
            let mid = out.with_extension(format!("ts{i}.mux.mp4"));
            if let Err(e) = ts::remux(p, &mid) {
                r = Err(format!("{}: {e}", p.display()));
                break;
            }
            scratch.push(mid.clone());
            paths.push(mid);
        } else {
            paths.push(p.to_path_buf());
        }
    }
    let r = r.and_then(|_| {
        let refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        remux::write(&pick(&refs)?, out)
    });
    for s in scratch {
        let _ = std::fs::remove_file(s);
    }
    r
}

/// Rewraps one downloaded stream into `out`: an MPEG-TS into MP4, or an MP4/Matroska file into another container.
pub fn remux_single(input: &Path, out: &Path) -> Result<(), String> {
    if ts::is_ts(input) {
        let ext = ext_of(out);
        if matches!(ext.as_str(), "mp4" | "m4a" | "m4v" | "mov") {
            return ts::remux(input, out);
        }
        // TS into Matroska: by way of MP4.
        let mid = out.with_extension("ts-mux.mp4");
        let r = ts::remux(input, &mid).and_then(|_| remux_files(&[&mid], out));
        let _ = std::fs::remove_file(&mid);
        return r;
    }
    remux_files(&[input], out)
}
