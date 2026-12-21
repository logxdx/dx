//! Joins what the engine downloaded in pieces: `<name>.video.part` + `<name>.audio.part` into `<name>`, or one
//! MPEG-TS stream `<name>.part` rewrapped into `<name>` (an MP4). The engine waits in `verifying` until this is done.

use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};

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
        dx_core::mux::join_av(&video, &audio, &target).or_else(|rust_err| ffmpeg(&[&video, &audio], &target).map_err(|e| format!("{rust_err}; {e}")))
    } else if single.is_file() {
        dx_core::mux::remux_single(&single, &target).or_else(|rust_err| ffmpeg(&[&single], &target).map_err(|e| format!("{rust_err}; {e}")))
    } else {
        Err("A downloaded part is missing".into())
    }
}

/// The fallback when the Rust muxer can't handle a stream (a codec or container it doesn't know).
fn ffmpeg(inputs: &[&Path], target: &Path) -> Result<(), String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]);
    for i in inputs {
        cmd.arg("-i").arg(i);
    }
    if inputs.len() == 2 {
        cmd.args(["-map", "0:v:0", "-map", "1:a:0"]);
    } else {
        cmd.args(["-map", "0"]);
    }
    cmd.args(["-c", "copy"]).arg(target).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    match cmd.output() {
        Ok(r) if r.status.success() && target.is_file() => Ok(()),
        Ok(r) => {
            let _ = std::fs::remove_file(target);
            Err(String::from_utf8_lossy(&r.stderr).lines().last().unwrap_or("ffmpeg failed").to_string())
        }
        Err(_) => Err("ffmpeg isn't installed either".into()),
    }
}
