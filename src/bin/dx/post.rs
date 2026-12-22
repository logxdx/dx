//! What happens to a finished site download before it is reported, on a worker thread: the audio taken out (`-x`,
//! `--audio-format`, `--audio-quality`, `-k`), tags (`--embed-metadata`) and cover art (`--embed-thumbnail`). The
//! plan rides in the job's result as `_post` (see `site::post_plan`) and is removed from it here.

use dx_core::mux::audio::{self, Tags};
use serde_json::{json, Value};
use std::path::PathBuf;

/// The key a job's extra fields carry the plan under.
pub const KEY: &str = "_post";

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

fn tags_from(t: &Value, cover: Vec<u8>) -> Tags {
    Tags {
        title: s(t, "title"),
        artist: s(t, "artist"),
        album: s(t, "album"),
        date: s(t, "date"),
        description: s(t, "description"),
        url: s(t, "url"),
        track: t["track"].as_u64().unwrap_or(0) as u32,
        track_total: 0,
        cover,
    }
}

/// Runs the plan on the result of a finished download and returns the result to report.
pub fn run(mut v: Value) -> Value {
    let plan = v.as_object_mut().and_then(|m| m.remove(KEY)).unwrap_or(Value::Null);
    let Some(file) = v["files"][0].as_str().map(PathBuf::from) else { return v };
    let cover_path = plan["cover"].as_str().map(PathBuf::from);
    let cover = cover_path.as_ref().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
    let tags = plan.get("tags").filter(|t| t.is_object()).map(|t| tags_from(t, cover.clone())).or_else(|| {
        (!cover.is_empty()).then(|| Tags { cover: cover.clone(), ..Default::default() })
    });
    let started = std::time::Instant::now();
    let r: Result<(), String> = (|| {
        if let Some(a) = plan.get("audio").filter(|a| a.is_object()) {
            let fmt = a["format"].as_str().unwrap_or("best");
            let q = a["quality"].as_str().map(audio::parse_quality).transpose()?;
            let x = audio::extract(&file, fmt, q, tags.as_ref())?;
            let mut files = vec![json!(x.path.to_string_lossy())];
            if x.path != file {
                if plan["keep"].as_bool() == Some(true) {
                    files.push(json!(file.to_string_lossy()));
                } else {
                    let _ = std::fs::remove_file(&file);
                }
            }
            v["files"] = json!(files);
            v["name"] = json!(x.path.file_name().map(|n| n.to_string_lossy().into_owned()));
            v["bytes"] = json!(std::fs::metadata(&x.path).map(|m| m.len()).ok());
            v["audio"] = json!({"codec": x.codec, "converted": x.encoded, "secs": started.elapsed().as_secs_f64()});
        } else if let Some(t) = &tags {
            if audio::embed(&file, t)? {
                v["bytes"] = json!(std::fs::metadata(&file).map(|m| m.len()).ok());
            } else {
                v["warnings"] = json!([format!("tags can't be written into .{} files", file.extension().map(|e| e.to_string_lossy()).unwrap_or_default())]);
            }
        }
        Ok(())
    })();
    if let Some(p) = cover_path {
        let _ = std::fs::remove_file(p);
    }
    if let Err(e) = r {
        v["ok"] = json!(false);
        v["code"] = json!("POSTPROCESS_FAILED");
        v["message"] = json!(e);
    }
    v
}
