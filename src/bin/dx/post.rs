//! What happens to a finished site download before it is reported, on a worker thread, in yt-dlp's order:
//! SponsorBlock segments cut out (`--sponsorblock-remove`), the audio taken out (`-x`, `--audio-format`,
//! `--audio-quality`, `-k`), then tags (`--embed-metadata`), chapters (`--embed-chapters`, `--sponsorblock-mark`),
//! subtitles (`--embed-subs`) and cover art (`--embed-thumbnail`). The plan rides in the job's result as `_post`
//! (see `site::post_plan`) and is removed from it here.

use dx_core::mux::audio::{self, Tags};
use dx_core::mux::remux::SubTrack;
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
        ..Default::default()
    }
}

/// Where time `t` of the input lands once `removed` is cut out; inside a cut, where the cut was.
fn moved(removed: &[(f64, f64)], t: f64) -> f64 {
    t - removed.iter().map(|(a, b)| (t.min(*b) - a).max(0.0)).sum::<f64>()
}

/// `[[a, b, ...], ...]` as (a, b, title).
fn spans(v: &Value) -> Vec<(f64, f64, String)> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| Some((x[0].as_f64()?, x[1].as_f64()?, x[2].as_str().unwrap_or("").to_string())))
        .collect()
}

/// The chapters to write: the site's, with SponsorBlock's marked segments laid over them (as yt-dlp's
/// ModifyChapters does: a segment splits the chapter it falls in, which resumes after it), then moved past what was
/// cut. Pieces shorter than half a second go. (start ms, title).
fn chapters(base: Vec<(f64, f64, String)>, marks: Vec<(f64, f64, String)>, removed: &[(f64, f64)], duration: f64) -> Vec<(u64, String)> {
    let marks: Vec<(f64, f64, String)> = marks.into_iter().map(|(a, b, t)| (a, if b > a { b } else { a + 1.0 }, t)).collect();
    let end = base.iter().chain(&marks).map(|c| c.1).fold(duration, f64::max);
    let mut points: Vec<f64> = vec![0.0, end];
    for c in base.iter().chain(&marks) {
        points.push(c.0.clamp(0.0, end));
        points.push(c.1.clamp(0.0, end));
    }
    points.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    points.dedup_by(|a, b| (*a - *b).abs() < 1e-3);
    let mut out: Vec<(f64, f64, String)> = Vec::new();
    for w in points.windows(2) {
        let mid = (w[0] + w[1]) / 2.0;
        // The mark that started last wins where marks overlap.
        let title = marks
            .iter()
            .filter(|m| m.0 <= mid && mid < m.1)
            .max_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal))
            .or_else(|| base.iter().find(|c| c.0 <= mid && mid < c.1))
            .map(|c| c.2.clone())
            .unwrap_or_default();
        let (a, b) = (moved(removed, w[0]), moved(removed, w[1]));
        if b - a < 0.5 {
            continue;
        }
        match out.last_mut() {
            Some(l) if l.2 == title && (l.1 - a).abs() < 1e-3 => l.1 = b,
            _ => out.push((a, b, title)),
        }
    }
    if out.len() < 2 && marks.is_empty() && base.is_empty() {
        return Vec::new();
    }
    out.into_iter().map(|(a, _, t)| ((a * 1000.0).round() as u64, t)).collect()
}

/// The subtitle files `--embed-subs` saved, read, moved past what was cut, and removed.
fn subs(v: &Value, removed: &[(f64, f64)]) -> Vec<SubTrack> {
    let mut out = Vec::new();
    for s in v.as_array().into_iter().flatten() {
        let Some(path) = s["path"].as_str().map(PathBuf::from) else { continue };
        let cues = dx_core::subtitle_cues::read_file(&path);
        let _ = std::fs::remove_file(&path);
        let cues: Vec<_> = cues
            .into_iter()
            .filter(|c| {
                let mid = (c.start_ms + c.end_ms) as f64 / 2000.0;
                !removed.iter().any(|(a, b)| mid >= *a && mid < *b)
            })
            .map(|mut c| {
                c.start_ms = (moved(removed, c.start_ms as f64 / 1000.0) * 1000.0).round() as u64;
                c.end_ms = (moved(removed, c.end_ms as f64 / 1000.0) * 1000.0).round() as u64;
                c
            })
            .collect();
        if !cues.is_empty() {
            out.push(SubTrack { lang: s["lang"].as_str().unwrap_or("und").to_string(), name: s["name"].as_str().unwrap_or("").to_string(), cues });
        }
    }
    out
}

/// Removes the files a plan saved for later (the cover, the subtitles) when its download didn't finish.
pub fn discard(plan: &Value) {
    if let Some(p) = plan["cover"].as_str() {
        let _ = std::fs::remove_file(p);
    }
    for s in plan["subs"].as_array().into_iter().flatten() {
        if let Some(p) = s["path"].as_str() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Decrypts the downloaded `file` into the plan's `to` (AES-128-CTR, `key` and `iv` in hex) and removes it.
fn decrypt(file: &std::path::Path, d: &Value) -> Result<PathBuf, String> {
    let bytes16 = |k: &str| -> Result<[u8; 16], String> {
        let h = d[k].as_str().unwrap_or("");
        let v: Vec<u8> = (0..h.len())
            .step_by(2)
            .filter_map(|i| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()))
            .collect();
        v.try_into().map_err(|_| format!("bad {k} in the decrypt plan"))
    };
    let cipher = dx_core::extract::Cipher { key: bytes16("key")?, iv: bytes16("iv")? };
    let to = PathBuf::from(d["to"].as_str().ok_or("no target in the decrypt plan")?);
    cipher.decrypt_file(file, &to).map_err(|e| format!("decrypting {}: {e}", file.display()))?;
    let _ = std::fs::remove_file(file);
    Ok(to)
}

/// Runs the plan on the result of a finished download and returns the result to report.
pub fn run(mut v: Value) -> Value {
    let plan = v.as_object_mut().and_then(|m| m.remove(KEY)).unwrap_or(Value::Null);
    let Some(mut file) = v["files"][0].as_str().map(PathBuf::from) else { return v };
    if let Some(d) = plan.get("decrypt").filter(|d| d.is_object()) {
        match decrypt(&file, d) {
            Ok(to) => {
                v["files"] = json!([to.to_string_lossy()]);
                v["name"] = json!(to.file_name().map(|n| n.to_string_lossy().into_owned()));
                v["bytes"] = json!(std::fs::metadata(&to).map(|m| m.len()).ok());
                file = to;
            }
            Err(e) => {
                v["ok"] = json!(false);
                v["code"] = json!("DECRYPT_FAILED");
                v["message"] = json!(e);
                return v;
            }
        }
    }
    let cover_path = plan["cover"].as_str().map(PathBuf::from);
    let cover = cover_path.as_ref().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
    let mut warnings: Vec<Value> = plan["warnings"].as_array().cloned().unwrap_or_default();
    // SponsorBlock first: the cut moves the chapters and subtitles.
    let cuts: Vec<(f64, f64)> = spans(&plan["sponsor"]["remove"]).into_iter().map(|(a, b, _)| (a, b)).collect();
    let mut removed: Vec<(f64, f64)> = Vec::new();
    if !cuts.is_empty() {
        match audio::cut_file(&file, &cuts) {
            Ok(r) => removed = r,
            Err(e) => warnings.push(json!(format!("SponsorBlock: {e}"))),
        }
    }
    if plan.get("sponsor").is_some_and(|s| s.is_object()) {
        v["sponsorblock"] = json!({
            "marked": plan["sponsor"]["mark"].as_array().map(|a| a.len()).unwrap_or(0),
            "removed": removed.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>(),
        });
    }
    // Then the container (`--remux-video`), before anything is written into it.
    let mut file = file;
    if let Some(m) = plan["remux"].as_str() {
        match audio::remux_file(&file, m) {
            Ok(Some(out)) => {
                v["files"] = json!([out.to_string_lossy()]);
                v["name"] = json!(out.file_name().map(|n| n.to_string_lossy().into_owned()));
                v["bytes"] = json!(std::fs::metadata(&out).map(|m| m.len()).ok());
                v["remuxed"] = json!(true);
                file = out;
            }
            Ok(None) => {}
            Err(e) => warnings.push(json!(format!("--remux-video: {e}"))),
        }
    }
    let duration = plan["duration"].as_f64().unwrap_or(0.0);
    let chapters = chapters(spans(&plan["chapters"]), spans(&plan["sponsor"]["mark"]), &removed, duration);
    let subs = subs(&plan["subs"], &removed);
    let mut tags = plan.get("tags").filter(|t| t.is_object()).map(|t| tags_from(t, cover.clone()));
    if tags.is_none() && (!cover.is_empty() || !chapters.is_empty() || !subs.is_empty()) {
        tags = Some(Tags { cover: cover.clone(), ..Default::default() });
    }
    if let Some(t) = tags.as_mut() {
        t.chapters = chapters;
        t.subs = subs;
    }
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
                if !t.chapters.is_empty() {
                    v["chapters"] = json!(t.chapters.len());
                }
                if !t.subs.is_empty() {
                    v["subtitles"] = json!(t.subs.iter().map(|s| s.lang.clone()).collect::<Vec<_>>());
                }
            } else {
                warnings.push(json!(format!("tags can't be written into .{} files", file.extension().map(|e| e.to_string_lossy()).unwrap_or_default())));
            }
        }
        if !removed.is_empty() || tags.is_some() {
            v["bytes"] = json!(v["files"][0].as_str().and_then(|f| std::fs::metadata(f).ok()).map(|m| m.len()));
        }
        Ok(())
    })();
    if !warnings.is_empty() {
        v["warnings"] = json!(warnings);
    }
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
