//! Joins what the engine downloaded in pieces: `<name>.video.part` + `<name>.audio.part` into `<name>`, or one
//! stream `<name>.part` (an MPEG-TS from HLS) rewrapped into `<name>`. All in Rust (`dx_core::mux`): no ffmpeg. The
//! engine waits in `verifying` until this is done; when a TS stream can't be rewrapped (a codec the muxer doesn't
//! carry) the engine keeps it as a `.ts` file, which every player reads.

use serde_json::Value;
use std::path::Path;

/// Joins the parts of the download snapshot `item`. Ok means `<folder>/<name>` now exists.
pub fn join_download(item: &Value) -> Result<(), String> {
    let (Some(folder), Some(name)) = (item["folder"].as_str(), item["name"].as_str()) else {
        return Err("the download has no folder or name".into());
    };
    let dir = Path::new(folder);
    let target = dir.join(name);
    let video = dir.join(format!("{name}.video.part"));
    let audio = dir.join(format!("{name}.audio.part"));
    let single = dir.join(format!("{name}.part"));
    if target.is_file() && std::fs::metadata(&target).map(|m| m.len() > 0).unwrap_or(false) {
        return Ok(());
    }
    if video.is_file() && audio.is_file() {
        dx_core::mux::join_av(&video, &audio, &target)
    } else if single.is_file() {
        dx_core::mux::remux_single(&single, &target)
    } else {
        Err("A downloaded part is missing".into())
    }
}
