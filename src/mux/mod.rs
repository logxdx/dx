//! Joining downloaded media without re-encoding, in Rust: a video and an audio file into one, and a single MPEG-TS
//! stream into an MP4. Used by the `dx` command line after the engine has the pieces.

use std::path::Path;

/// Joins `video` and `audio` into `out`.
pub fn join_av(_video: &Path, _audio: &Path, _out: &Path) -> Result<(), String> {
    Err("the Rust muxer doesn't handle this pair yet".into())
}

/// Rewraps a single MPEG-TS stream into an MP4 at `out`.
pub fn remux_single(_input: &Path, _out: &Path) -> Result<(), String> {
    Err("the Rust muxer doesn't rewrap MPEG-TS yet".into())
}
