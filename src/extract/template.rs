//! yt-dlp output templates: `%(title)s [%(id)s].%(ext)s`, `%(playlist_index)03d - %(title)s.%(ext)s`,
//! `%(uploader|Unknown)s/%(title)s.%(ext)s`. Values are made safe as file names; a `/` in the template itself makes
//! folders. A missing field reads `NA`, as in yt-dlp.

use super::util::{sanitize_filename, sanitize_filename_restricted};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub const DEFAULT: &str = "%(title)s [%(id)s].%(ext)s";

/// Fills `tpl` from the fields of `info` (a media's JSON with `ext` and the chosen format's fields merged in).
pub fn render(tpl: &str, info: &Value) -> String {
    render_with(tpl, info, false)
}

/// [`render`], with each field made safe the `--restrict-filenames` way when `restricted`.
pub fn render_with(tpl: &str, info: &Value, restricted: bool) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"%%|%\(([^)]+)\)([-0-9.#+ ]*)([sdfrj])").expect("valid regex"));
    let out = re.replace_all(tpl, |c: &regex::Captures| {
        if &c[0] == "%%" {
            return "%".to_string();
        }
        let (keys, default) = match c[1].split_once('|') {
            Some((k, d)) => (k, Some(d)),
            None => (&c[1], None),
        };
        // `a,b` tries each field in turn.
        let value = keys.split(',').map(str::trim).find_map(|k| lookup(info, k));
        let flags = &c[2];
        let conv = &c[3];
        let text = match value {
            None => default.unwrap_or("NA").to_string(),
            Some(v) => format_value(&v, flags, conv),
        };
        if restricted {
            sanitize_filename_restricted(&text)
        } else {
            sanitize_filename(&text)
        }
    });
    out.into_owned()
}

/// A field by name; `a.b` reaches into objects, and a few computed fields exist (`resolution`, `epoch`).
fn lookup(info: &Value, key: &str) -> Option<Value> {
    match key {
        "resolution" => {
            let w = info.get("width").and_then(Value::as_u64);
            let h = info.get("height").and_then(Value::as_u64);
            return match (w, h) {
                (Some(w), Some(h)) => Some(Value::String(format!("{w}x{h}"))),
                (None, Some(h)) => Some(Value::String(format!("{h}p"))),
                _ if info.get("vcodec").and_then(Value::as_str) == Some("none") => Some(Value::String("audio only".into())),
                _ => None,
            };
        }
        "epoch" => {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
            return Some(Value::from(now));
        }
        _ => {}
    }
    let mut cur = info;
    for part in key.split('.') {
        cur = match cur {
            Value::Object(m) => m.get(part)?,
            Value::Array(a) => a.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    match cur {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        v => Some(v.clone()),
    }
}

fn format_value(v: &Value, flags: &str, conv: &str) -> String {
    let zero = flags.starts_with('0');
    let width: usize = flags.trim_start_matches(['0', '-', '+', ' ', '#']).split('.').next().unwrap_or("").parse().unwrap_or(0);
    let s = match conv {
        "d" => match v {
            Value::Number(n) => n.as_i64().map(|i| i.to_string()).unwrap_or_else(|| n.to_string()),
            Value::String(s) => s.parse::<f64>().map(|f| (f as i64).to_string()).unwrap_or_else(|_| s.clone()),
            other => other.to_string(),
        },
        "f" => {
            let prec: usize = flags.split('.').nth(1).and_then(|p| p.parse().ok()).unwrap_or(6);
            let f = v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0);
            format!("{f:.prec$}")
        }
        "j" => v.to_string(),
        _ => match v {
            Value::String(s) => s.clone(),
            // 635.0 reads 635, as yt-dlp's integer fields do.
            Value::Number(n) if n.as_f64().is_some_and(|f| f.fract() == 0.0 && f.abs() < 1e15) => format!("{}", n.as_f64().unwrap_or(0.0) as i64),
            // Sums of segment lengths come out as 29.733999999999998; to the millisecond is what was meant.
            Value::Number(n) if n.is_f64() => format!("{}", (n.as_f64().unwrap_or(0.0) * 1000.0).round() / 1000.0),
            other => other.to_string(),
        },
    };
    if s.chars().count() >= width {
        return s;
    }
    let pad = width - s.chars().count();
    if flags.starts_with('-') {
        format!("{s}{}", " ".repeat(pad))
    } else if zero && conv == "d" {
        format!("{}{s}", "0".repeat(pad))
    } else {
        format!("{}{s}", " ".repeat(pad))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_templates() {
        let info = json!({"title":"A/B: c?","id":"xyz","ext":"mp4","playlist_index":7,"height":720,"uploader":null});
        assert_eq!(render(DEFAULT, &info), "A_B_ c_ [xyz].mp4");
        assert_eq!(render("%(playlist_index)03d - %(title)s.%(ext)s", &info), "007 - A_B_ c_.mp4");
        assert_eq!(render("%(uploader|Unknown)s/%(id)s.%(ext)s", &info), "Unknown/xyz.mp4");
        assert_eq!(render("%(uploader)s %(resolution)s 100%%", &info), "NA 720p 100%");
        assert_eq!(render("%(channel,uploader,id)s", &info), "xyz");
    }

    #[test]
    fn restricted_names_like_yt_dlp() {
        let info = json!({"title":"Café: Ünïcode & spaces (live) 12:30!","id":"a b","ext":"mp4"});
        assert_eq!(render_with(DEFAULT, &info, true), "Cafe_-_Unicode_spaces_live_12_30 [a_b].mp4");
        use crate::extract::util::{sanitize_filename_restricted as r, trim_filename, windows_path};
        assert_eq!(r("-Foo bar-"), "_Foo_bar-");
        assert_eq!(r("日本語"), "_");
        assert_eq!(r("Ærø"), "AEro");
        assert_eq!(windows_path("a:b/c?d./e "), "a#b/c#d#/e#");
        assert_eq!(trim_filename("A very long title [id].mp4", 6), "A very.mp4");
    }
}
