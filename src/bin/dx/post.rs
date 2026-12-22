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
    for k in ["cover", "info_json"] {
        if let Some(p) = plan[k].as_str() {
            let _ = std::fs::remove_file(p);
        }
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

/// Stands for the finished file's extension in the chapter file names `site::post_plan` renders.
pub const EXT_MARK: &str = "DXCHAPTEREXT";

/// The parts of a split: for each chapter (start, end) in the input's time (before `removed` was cut out), its
/// (start, end) in the file, or None when nothing of it is left.
fn split_spans(chapters: &[(f64, f64, String)], removed: &[(f64, f64)]) -> Vec<Option<(f64, f64)>> {
    chapters
        .iter()
        .map(|(a, b, _)| {
            let (x, y) = (moved(removed, *a), moved(removed, *b));
            (y - x >= 0.5).then_some((x, y))
        })
        .collect()
}

/// yt-dlp's `--split-chapters`: each chapter of `file` copied into its own file (no re-encoding; each cut moves to
/// the nearest keyframe), named by `sp.names` in `sp.folder`. Returns the files written.
fn split(file: &std::path::Path, sp: &Value, removed: &[(f64, f64)]) -> Result<Vec<String>, String> {
    let ext = file.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if !matches!(ext.as_str(), "mp4" | "m4a" | "m4v" | "mov" | "mkv" | "mka" | "webm") {
        return Err(format!(".{ext} files can't be split (mp4, m4a, mkv, mka, webm)"));
    }
    let chapters = spans(&sp["chapters"]);
    let names: Vec<String> = sp["names"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(String::from)).collect();
    let folder = sp["folder"].as_str().map(PathBuf::from).or_else(|| file.parent().map(|p| p.to_path_buf())).unwrap_or_default();
    let _ = std::fs::create_dir_all(&folder);
    let base: Vec<(PathBuf, dx_core::mux::media::TrackInfo)> =
        dx_core::mux::demux::read(file)?.into_iter().map(|t| (file.to_path_buf(), t)).collect();
    let mut out = Vec::new();
    let spans = split_spans(&chapters, removed);
    // The last chapter runs to the end of the file: nothing after it is cut (a cut there would snap back to the
    // last keyframe and lose the end).
    let last_end = spans.iter().flatten().map(|s| s.1).fold(0.0, f64::max);
    for (i, span) in spans.into_iter().enumerate() {
        let (Some((a, b)), Some(name)) = (span, names.get(i)) else { continue };
        let mut tracks = base.clone();
        let mut cut: Vec<(f64, f64)> = Vec::new();
        if a > 0.0 {
            cut.push((0.0, a));
        }
        if b < last_end - 0.5 {
            cut.push((b, f64::MAX / 4.0));
        }
        dx_core::mux::remux::cut(&mut tracks, &cut);
        if tracks.iter().all(|(_, t)| t.samples.is_empty()) {
            continue;
        }
        let path = folder.join(name.replace(EXT_MARK, &ext));
        dx_core::mux::remux::write(&tracks, &path)?;
        out.push(path.to_string_lossy().into_owned());
    }
    Ok(out)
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
    // SponsorBlock and `--remove-chapters` first: the cut moves the chapters and subtitles.
    let mut cuts: Vec<(f64, f64)> = spans(&plan["sponsor"]["remove"]).into_iter().map(|(a, b, _)| (a, b)).collect();
    let chapter_cuts: Vec<(f64, f64)> = spans(&plan["remove"]).into_iter().map(|(a, b, _)| (a, b)).collect();
    cuts.extend(chapter_cuts.iter().copied());
    let mut removed: Vec<(f64, f64)> = Vec::new();
    if !cuts.is_empty() {
        match audio::cut_file(&file, &cuts) {
            Ok(r) => removed = r,
            Err(e) => warnings.push(json!(format!("{}: {e}", if chapter_cuts.is_empty() { "SponsorBlock" } else { "removing chapters" }))),
        }
        if !chapter_cuts.is_empty() {
            v["removed_chapters"] = json!(chapter_cuts.len());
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
    // `--embed-info-json`: the info JSON as an `info.json` attachment (Matroska only, as in yt-dlp).
    let info_path = plan["info_json"].as_str().map(PathBuf::from);
    let mut attachments = Vec::new();
    if let Some(p) = &info_path {
        let mkv = matches!(file.extension().and_then(|e| e.to_str()), Some("mkv" | "mka")) && plan.get("audio").is_none_or(|a| a.is_null());
        match std::fs::read(p) {
            Ok(data) if mkv => attachments.push(dx_core::mux::remux::Attachment { name: "info.json".into(), mime: "application/json".into(), data }),
            Ok(_) => warnings.push(json!("--embed-info-json: only MKV/MKA files take attachments; use --merge-output-format mkv or --remux-video mkv")),
            Err(e) => warnings.push(json!(format!("--embed-info-json: {e}"))),
        }
    }
    let mut tags = plan.get("tags").filter(|t| t.is_object()).map(|t| tags_from(t, cover.clone()));
    if tags.is_none() && (!cover.is_empty() || !chapters.is_empty() || !subs.is_empty() || !attachments.is_empty()) {
        tags = Some(Tags { cover: cover.clone(), ..Default::default() });
    }
    if let Some(t) = tags.as_mut() {
        t.chapters = chapters;
        t.subs = subs;
        t.attachments = attachments;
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
                if !t.attachments.is_empty() {
                    v["info_json_embedded"] = json!(true);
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
    if let Some(p) = &info_path {
        let _ = std::fs::remove_file(p);
    }
    // `--split-chapters` last, from the finished file: one file per chapter, the original kept (as yt-dlp does).
    if r.is_ok() {
        if let Some(sp) = plan.get("split").filter(|s| s.is_object()) {
            let main = v["files"][0].as_str().map(PathBuf::from).unwrap_or_else(|| file.clone());
            match split(&main, sp, &removed) {
                Ok(parts) if !parts.is_empty() => v["chapter_files"] = json!(parts),
                Ok(_) => {}
                Err(e) => warnings.push(json!(format!("--split-chapters: {e}"))),
            }
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_spans_after_removed_parts() {
        let ch = vec![(0.0, 10.0, "Intro".to_string()), (10.0, 70.0, "Song".to_string()), (70.0, 100.0, "Outro".to_string())];
        // Nothing removed: the chapters as they are.
        assert_eq!(split_spans(&ch, &[]), vec![Some((0.0, 10.0)), Some((10.0, 70.0)), Some((70.0, 100.0))]);
        // `--remove-chapters Intro`: the intro is gone and the rest moves 10 s earlier.
        assert_eq!(split_spans(&ch, &[(0.0, 10.0)]), vec![None, Some((0.0, 60.0)), Some((60.0, 90.0))]);
        // A cut inside a chapter shortens it.
        assert_eq!(split_spans(&ch, &[(20.0, 30.0)]), vec![Some((0.0, 10.0)), Some((10.0, 60.0)), Some((60.0, 90.0))]);
    }
}
