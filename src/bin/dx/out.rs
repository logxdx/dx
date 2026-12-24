//! How dx prints. Plain text lines by default, for people and agents alike; JSON only when asked for with `--json`
//! (then stdout carries one JSON object per call and stderr one JSON line per event, as before). The rest of the
//! program builds `serde_json::Value`s either way; this module only decides how they are written.
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};

static JSON: AtomicBool = AtomicBool::new(false);

pub fn set_json(on: bool) {
    JSON.store(on, Ordering::Relaxed);
}

/// `--json` was given.
pub fn json() -> bool {
    JSON.load(Ordering::Relaxed)
}

/// A stderr event: progress, a wait, a notice.
pub fn event(v: &Value) {
    if json() {
        eprintln!("{v}");
    } else if let Some(line) = event_text(v) {
        eprintln!("{line}");
    }
}

/// The call's result for stdout: the JSON object, or its text. Empty when there is nothing to say.
pub fn result(v: &Value) -> String {
    if json() {
        return if v.is_null() { String::new() } else { v.to_string() };
    }
    result_text(v)
}

// ---- text --------------------------------------------------------------------------------------------------------

/// `70431589` → `67.2 MiB`.
pub fn size(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// `65` → `1m 05s`.
pub fn secs(s: u64) -> String {
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str().filter(|x| !x.is_empty())
}

fn event_text(v: &Value) -> Option<String> {
    match v["event"].as_str() {
        Some("progress") => Some(progress_text(v)),
        Some("sleep") => Some(format!("Sleeping {}s before the next download", v["secs"])),
        Some("wait_for_video") => Some(format!(
            "Waiting {} for the video to start: {}",
            secs(v["secs"].as_f64().unwrap_or(0.0) as u64),
            s(v, "reason").unwrap_or("not live yet")
        )),
        Some("format_unavailable") => {
            Some(format!("Format {} is unavailable; trying the next one", s(v, "format_id").unwrap_or("?")))
        }
        _ if v["live"].as_bool() == Some(true) => Some(format!(
            "Recording live: {} in {}",
            size(v["recorded_bytes"].as_u64().unwrap_or(0)),
            secs(v["secs"].as_u64().unwrap_or(0))
        )),
        _ => Some(inline(v)),
    }
}

/// `name  45%  31.7 MiB of 70.5 MiB  12.3 MiB/s  3s left`.
fn progress_text(v: &Value) -> String {
    let name = s(v, "name").unwrap_or("download");
    let state = s(v, "state").unwrap_or("");
    let done = v["done_bytes"].as_u64().unwrap_or(0);
    let mut parts = vec![name.to_string()];
    if !matches!(state, "downloading" | "running" | "active" | "") {
        parts.push(state.to_string());
    }
    // A site download counts its bytes once its parts are joined; until then its parts say how far it is.
    let parts_done = v["segments"].as_array().and_then(|a| Some((a.first()?.as_u64()?, a.get(1)?.as_u64()?)));
    match v["total_bytes"].as_u64().filter(|t| *t > 0) {
        _ if done == 0 && parts_done.is_some_and(|(_, t)| t > 0) => {
            let (d, t) = parts_done.unwrap_or((0, 1));
            parts.push(format!("{:.0}%", d as f64 * 100.0 / t as f64));
            parts.push(format!("{d} of {t} parts"));
            if let Some(total) = v["total_bytes"].as_u64().filter(|t| *t > 0) {
                parts.push(format!("about {}", size(total)));
            }
        }
        Some(t) => {
            parts.push(format!("{:.0}%", done as f64 * 100.0 / t as f64));
            parts.push(format!("{} of {}", size(done), size(t)));
        }
        None => parts.push(size(done)),
    }
    if let Some(b) = v["bps"].as_u64().filter(|b| *b > 0) {
        parts.push(format!("{}/s", size(b)));
    }
    if let Some(e) = v["eta_secs"].as_u64() {
        parts.push(format!("{} left", secs(e)));
    }
    if let Some(p) = v["peers"].as_u64() {
        parts.push(format!("{p} peers"));
    }
    parts.join("  ")
}

fn result_text(v: &Value) -> String {
    if v.is_null() {
        return String::new();
    }
    if v.get("results").is_some_and(Value::is_array) && v.get("count").is_some() {
        return summary_text(v);
    }
    if let (Some(ver), Some(eng)) = (s(v, "version"), v.get("engine").filter(|e| e.is_object())) {
        return format!("dx {ver} (torrent engine {} {})", s(eng, "engine").unwrap_or("?"), s(eng, "version").unwrap_or("?"));
    }
    if v.get("ok").is_some() && (v.get("files").is_some() || v.get("input").is_some() || v["ok"] == false) {
        return job_text(v);
    }
    generic(v, 0).trim_end().to_string()
}

/// One download's result.
fn job_text(v: &Value) -> String {
    let what = s(v, "title").or(s(v, "name")).or(s(v, "input")).unwrap_or("download");
    if v["ok"].as_bool() != Some(true) {
        let mut out = format!("Failed: {what}\n  {}", s(v, "message").unwrap_or("unknown error"));
        if let Some(c) = s(v, "code") {
            out.push_str(&format!(" [{c}]"));
        }
        if let Some(i) = s(v, "input").filter(|i| *i != what) {
            out.push_str(&format!("\n  link: {i}"));
        }
        return out;
    }
    if let Some(r) = s(v, "skipped") {
        return format!("Skipped: {what} ({r})");
    }
    let mut facts = Vec::new();
    if let Some(b) = v["bytes"].as_u64() {
        facts.push(size(b));
    }
    if let Some(f) = s(v, "format_id") {
        facts.push(format!("format {f}"));
    }
    if let Some(t) = v["secs"].as_u64() {
        facts.push(format!("in {}", secs(t)));
    }
    let mut out = format!("Downloaded: {what}");
    if !facts.is_empty() {
        out.push_str(&format!(" ({})", facts.join(", ")));
    }
    for f in v["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        out.push_str(&format!("\n  {f}"));
    }
    if v["files"].as_array().is_none_or(|f| f.is_empty()) {
        // A call that only answers (no file): show what it said.
        let rest = generic(v, 1);
        if !rest.trim().is_empty() {
            out = format!("Done: {what}\n{}", rest.trim_end());
        }
    }
    out
}

/// Several downloads: a count line, then each one.
fn summary_text(v: &Value) -> String {
    let count = v["count"].as_u64().unwrap_or(0);
    let failed = v["failed"].as_u64().unwrap_or(0);
    let mut out = format!("{count} downloads: {} done, {failed} failed", count.saturating_sub(failed));
    if let Some(b) = v["bytes"].as_u64().filter(|b| *b > 0) {
        out.push_str(&format!(", {}", size(b)));
    }
    for r in v["results"].as_array().into_iter().flatten() {
        out.push('\n');
        out.push_str(&job_text(r));
    }
    out
}

/// Any other answer (`version`, `extractors`, `info`, ...) as `key: value` lines, nested values indented.
fn generic(v: &Value, depth: usize) -> String {
    let pad = "  ".repeat(depth);
    let mut out = String::new();
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if k == "ok" && x == &Value::Bool(true) || x.is_null() {
                    continue;
                }
                let key = k.replace('_', " ");
                match x {
                    Value::Object(_) => out.push_str(&format!("{pad}{key}:\n{}", generic(x, depth + 1))),
                    Value::Array(a) if a.iter().all(|e| !e.is_object() && !e.is_array()) && a.len() <= 8 => {
                        let items: Vec<String> = a.iter().map(scalar).collect();
                        out.push_str(&format!("{pad}{key}: {}\n", items.join(", ")));
                    }
                    Value::Array(_) => out.push_str(&format!("{pad}{key}:\n{}", generic(x, depth + 1))),
                    _ => out.push_str(&format!("{pad}{key}: {}\n", scalar(x))),
                }
            }
        }
        Value::Array(a) => {
            for x in a {
                if x.is_object() || x.is_array() {
                    let inner = generic(x, depth + 1);
                    // The first line of each item gets a dash in place of its indent.
                    let inner = inner.strip_prefix(&"  ".repeat(depth + 1)).unwrap_or(&inner).to_string();
                    out.push_str(&format!("{pad}- {inner}"));
                } else {
                    out.push_str(&format!("{pad}{}\n", scalar(x)));
                }
            }
        }
        x => out.push_str(&format!("{pad}{}\n", scalar(x))),
    }
    out
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "-".into(),
        x => x.to_string(),
    }
}

/// An event this module has no sentence for: `key=value` pairs on one line.
fn inline(v: &Value) -> String {
    match v.as_object() {
        Some(m) => m.iter().filter(|(_, x)| !x.is_null()).map(|(k, x)| format!("{k}={}", scalar(x))).collect::<Vec<_>>().join(" "),
        None => scalar(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_finished_video_reads_as_a_sentence_and_its_path() {
        let v = json!({"ok": true, "title": "Haikyu!!", "bytes": 70431589, "format_id": "399+251", "secs": 5,
            "files": ["/tmp/Haikyu!! [2j84O33hnts].mkv"], "input": "https://www.youtube.com/watch?v=2j84O33hnts"});
        assert_eq!(result_text(&v), "Downloaded: Haikyu!! (67.2 MiB, format 399+251, in 5s)\n  /tmp/Haikyu!! [2j84O33hnts].mkv");
    }

    #[test]
    fn a_failure_names_the_reason_and_code() {
        let v = json!({"ok": false, "code": "UNSUPPORTED_URL", "message": "no extractor for this link", "input": "https://x.test/a"});
        assert_eq!(result_text(&v), "Failed: https://x.test/a\n  no extractor for this link [UNSUPPORTED_URL]");
    }

    #[test]
    fn several_downloads_get_a_count_line() {
        let v = json!({"ok": false, "count": 2, "failed": 1, "bytes": 2048, "files": ["/a"], "results": [
            {"ok": true, "name": "a", "bytes": 2048, "files": ["/a"]},
            {"ok": false, "code": "HTTP_404", "message": "not found", "input": "http://x/b"}]});
        let t = result_text(&v);
        assert!(t.starts_with("2 downloads: 1 done, 1 failed, 2.0 KiB\nDownloaded: a (2.0 KiB)\n  /a\nFailed: http://x/b"), "{t}");
    }

    #[test]
    fn the_version_is_one_line() {
        let v = json!({"ok": true, "version": "0.1.0", "engine": {"engine": "librqbit", "version": "9.1.0"}});
        assert_eq!(result_text(&v), "dx 0.1.0 (torrent engine librqbit 9.1.0)");
    }

    #[test]
    fn other_answers_are_key_value_lines() {
        let v = json!({"ok": true, "name": "a.torrent", "files": [], "size": 10, "tracker": {"url": "udp://t"}});
        assert_eq!(generic(&v, 0), "files: \nname: a.torrent\nsize: 10\ntracker:\n  url: udp://t\n");
    }

    #[test]
    fn a_site_download_counts_parts_until_its_bytes_are_known() {
        let v = json!({"event": "progress", "name": "v.mkv", "state": "downloading", "done_bytes": 0,
            "total_bytes": 70462599, "segments": [3, 10]});
        assert_eq!(progress_text(&v), "v.mkv  30%  3 of 10 parts  about 67.2 MiB");
    }

    #[test]
    fn progress_is_one_readable_line() {
        let v = json!({"event": "progress", "name": "a.mkv", "state": "downloading", "done_bytes": 1048576,
            "total_bytes": 4194304, "bps": 524288, "eta_secs": 6});
        assert_eq!(progress_text(&v), "a.mkv  25%  1.0 MiB of 4.0 MiB  512.0 KiB/s  6s left");
    }

    #[test]
    fn nothing_to_say_prints_nothing() {
        assert_eq!(result_text(&Value::Null), "");
    }
}
