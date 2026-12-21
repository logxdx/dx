//! yt-dlp's `-f` format selection, the parts people use: `bv*+ba/b`, `best`, `worst`, `bestvideo`, `bestaudio`,
//! format ids, extensions, `/` fallbacks, `+` merges and filters such as `[height<=?720][ext=mp4][vcodec^=avc]`.
//! Sorting follows yt-dlp's default order: resolution, fps, codec, bitrate, size.

use super::Format;
use std::cmp::Ordering;

/// What a selector picked: one format, or a video and an audio to join.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    One(usize),
    Merge { video: usize, audio: usize },
}

/// yt-dlp's default: the best video joined with the best audio, else the best single file.
pub const DEFAULT: &str = "bv*+ba/b";

/// Picks formats from `formats` for `spec`. `can_merge` false makes `+` alternatives fail over to the next `/` one,
/// the way yt-dlp behaves without ffmpeg.
pub fn select(formats: &[Format], spec: &str, can_merge: bool) -> Result<Pick, String> {
    let spec = spec.trim();
    let spec = if spec.is_empty() { DEFAULT } else { spec };
    for alt in split_top(spec, '/') {
        let parts = split_top(&alt, '+');
        match parts.len() {
            1 => {
                if let Some(i) = pick_one(formats, &parts[0])? {
                    return Ok(Pick::One(i));
                }
            }
            2 => {
                if !can_merge {
                    continue;
                }
                let v = pick_one(formats, &parts[0])?;
                let a = pick_one(formats, &parts[1])?;
                match (v, a) {
                    // `bv*+ba` where the best "video" already has the audio: no join needed only if it is the same.
                    (Some(v), Some(a)) if v == a => return Ok(Pick::One(v)),
                    (Some(v), Some(a)) => return Ok(Pick::Merge { video: v, audio: a }),
                    _ => {}
                }
            }
            _ => return Err(format!("only two formats can be joined, got `{alt}`")),
        }
    }
    Err(format!("requested format not available: {spec}"))
}

/// Splits on `sep` outside `[...]` and `(...)`.
fn split_top(s: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            _ => {}
        }
        if c == sep && depth == 0 {
            out.push(std::mem::take(&mut cur).trim().to_string());
        } else {
            cur.push(c);
        }
    }
    out.push(cur.trim().to_string());
    out.into_iter().filter(|s| !s.is_empty()).collect()
}

#[derive(Debug)]
struct Filter {
    key: String,
    op: String,
    value: String,
    or_unknown: bool,
}

fn parse_item(item: &str) -> Result<(String, Vec<Filter>), String> {
    let name_end = item.find('[').unwrap_or(item.len());
    let name = item[..name_end].trim().to_string();
    let mut filters = Vec::new();
    let mut rest = &item[name_end..];
    while let Some(open) = rest.find('[') {
        let close = rest[open..].find(']').ok_or_else(|| format!("unclosed `[` in `{item}`"))? + open;
        let body = rest[open + 1..close].trim();
        filters.push(parse_filter(body)?);
        rest = &rest[close + 1..];
    }
    Ok((name, filters))
}

fn parse_filter(body: &str) -> Result<Filter, String> {
    const OPS: [&str; 9] = ["<=", ">=", "!=", "^=", "$=", "*=", "~=", "<", ">"];
    let key_end = body
        .find(|c: char| matches!(c, '<' | '>' | '=' | '!' | '^' | '$' | '*' | '~'))
        .ok_or_else(|| format!("bad filter `[{body}]`"))?;
    let key = body[..key_end].trim().to_string();
    let after = &body[key_end..];
    let op = OPS.iter().find(|o| after.starts_with(**o)).map(|o| o.to_string()).unwrap_or_else(|| "=".to_string());
    let mut value = after[op.len()..].to_string();
    let mut or_unknown = false;
    if let Some(v) = value.strip_prefix('?') {
        or_unknown = true;
        value = v.to_string();
    }
    Ok(Filter { key, op, value: value.trim().trim_matches(|c| c == '\'' || c == '"').to_string(), or_unknown })
}

/// Parses `100M`, `1.5G`, `720`, `64k` into a number (sizes use 1024).
fn parse_num(s: &str) -> Option<f64> {
    // `10M`, `10MB`, `10MiB` all mean 10 × 1024².
    let s = s.trim().trim_end_matches(['B', 'b']);
    let s = s.strip_suffix(['i', 'I']).unwrap_or(s);
    let (num, mult) = match s.chars().last()? {
        'k' | 'K' => (&s[..s.len() - 1], 1024.0),
        'm' | 'M' => (&s[..s.len() - 1], 1024.0 * 1024.0),
        'g' | 'G' => (&s[..s.len() - 1], 1024.0 * 1024.0 * 1024.0),
        _ => (s, 1.0),
    };
    num.parse::<f64>().ok().map(|n| n * mult)
}

fn num_field(f: &Format, key: &str) -> Option<f64> {
    match key {
        "height" | "res" => f.height.map(f64::from),
        "width" => f.width.map(f64::from),
        "fps" => f.fps,
        "tbr" | "br" => f.tbr,
        "abr" => f.abr,
        "asr" => f.asr.map(f64::from),
        "filesize" | "size" => f.filesize.map(|n| n as f64),
        "filesize_approx" => f.filesize.or(f.filesize_approx).map(|n| n as f64),
        _ => None,
    }
}

fn str_field(f: &Format, key: &str) -> Option<String> {
    match key {
        "ext" => Some(f.ext.clone()),
        "vcodec" => f.vcodec.clone(),
        "acodec" => f.acodec.clone(),
        "format_id" | "id" => Some(f.format_id.clone()),
        "language" | "lang" => f.language.clone(),
        "protocol" | "proto" => Some(
            match f.protocol {
                super::Protocol::Https => "https",
                super::Protocol::M3u8 => "m3u8",
                super::Protocol::Dash => "dash",
            }
            .to_string(),
        ),
        "dynamic_range" => f.dynamic_range.clone(),
        "format_note" => f.format_note.clone(),
        _ => None,
    }
}

fn passes(f: &Format, flt: &Filter) -> bool {
    if let Some(want) = parse_num(&flt.value).filter(|_| num_field_known(&flt.key)) {
        return match num_field(f, &flt.key) {
            None => flt.or_unknown,
            Some(have) => match flt.op.as_str() {
                "<" => have < want,
                "<=" => have <= want,
                ">" => have > want,
                ">=" => have >= want,
                "!=" => (have - want).abs() > f64::EPSILON,
                _ => (have - want).abs() < 0.5,
            },
        };
    }
    let Some(have) = str_field(f, &flt.key) else { return flt.or_unknown };
    let (have, want) = (have.to_ascii_lowercase(), flt.value.to_ascii_lowercase());
    match flt.op.as_str() {
        "!=" => have != want,
        "^=" => have.starts_with(&want),
        "$=" => have.ends_with(&want),
        "*=" => have.contains(&want),
        "~=" => regex::Regex::new(&want).map(|r| r.is_match(&have)).unwrap_or(false),
        _ => have == want,
    }
}

fn num_field_known(key: &str) -> bool {
    matches!(
        key,
        "height" | "res" | "width" | "fps" | "tbr" | "br" | "abr" | "asr" | "filesize" | "size" | "filesize_approx"
    )
}

/// yt-dlp's default video codec order, best first.
fn vcodec_rank(c: Option<&str>) -> i32 {
    let c = c.unwrap_or("").to_ascii_lowercase();
    if c.starts_with("av01") || c.starts_with("av1") {
        6
    } else if c.starts_with("vp09.02") || c.starts_with("vp9.2") {
        5
    } else if c.starts_with("vp9") || c.starts_with("vp09") {
        4
    } else if c.starts_with("hev") || c.starts_with("hvc") || c.starts_with("h265") {
        3
    } else if c.starts_with("avc") || c.starts_with("h264") {
        2
    } else if c.starts_with("vp8") {
        1
    } else {
        0
    }
}

/// yt-dlp's default audio codec order, best first.
fn acodec_rank(c: Option<&str>) -> i32 {
    let c = c.unwrap_or("").to_ascii_lowercase();
    match () {
        _ if c.starts_with("flac") || c.starts_with("alac") => 7,
        _ if c.starts_with("opus") => 6,
        _ if c.starts_with("vorbis") => 5,
        _ if c.starts_with("mp4a") || c.starts_with("aac") => 4,
        _ if c.starts_with("mp3") => 3,
        _ if c.starts_with("ec-3") || c.starts_with("eac3") => 2,
        _ if c.starts_with("ac-3") || c.starts_with("ac3") => 1,
        _ => 0,
    }
}

/// Compares two formats; Greater means `a` is better. `audio_first` ranks by sound before picture (bestaudio).
pub fn compare(a: &Format, b: &Format, audio_first: bool) -> Ordering {
    let pref = |f: &Format| f.preference.unwrap_or(0);
    let res = |f: &Format| f.height.unwrap_or(0).max(f.width.map(|w| w * 9 / 16).unwrap_or(0));
    let fps = |f: &Format| (f.fps.unwrap_or(0.0) * 100.0) as i64;
    let hdr = |f: &Format| matches!(f.dynamic_range.as_deref(), Some(d) if d != "SDR") as i32;
    let abr = |f: &Format| (f.abr.or(if f.is_audio_only() { f.tbr } else { None }).unwrap_or(0.0) * 100.0) as i64;
    let tbr = |f: &Format| (f.tbr.unwrap_or(0.0) * 100.0) as i64;
    let size = |f: &Format| f.filesize.or(f.filesize_approx).unwrap_or(0);
    let proto = |f: &Format| match f.protocol {
        super::Protocol::Https => 2,
        super::Protocol::Dash => 1,
        super::Protocol::M3u8 => 0,
    };
    let mut ord = pref(a).cmp(&pref(b));
    if audio_first {
        ord = ord
            .then(acodec_rank(a.acodec.as_deref()).cmp(&acodec_rank(b.acodec.as_deref())))
            .then(abr(a).cmp(&abr(b)))
            .then(res(a).cmp(&res(b)));
    } else {
        ord = ord
            .then(res(a).cmp(&res(b)))
            .then(fps(a).cmp(&fps(b)))
            .then(hdr(a).cmp(&hdr(b)))
            .then(vcodec_rank(a.vcodec.as_deref()).cmp(&vcodec_rank(b.vcodec.as_deref())))
            .then(acodec_rank(a.acodec.as_deref()).cmp(&acodec_rank(b.acodec.as_deref())));
    }
    ord.then(size(a).cmp(&size(b)))
        .then(tbr(a).cmp(&tbr(b)))
        .then(abr(a).cmp(&abr(b)))
        .then(proto(a).cmp(&proto(b)))
}

/// The index of the format `item` names, or None when none matches.
fn pick_one(formats: &[Format], item: &str) -> Result<Option<usize>, String> {
    let (name, filters) = parse_item(item)?;
    let ok = |f: &Format| filters.iter().all(|flt| passes(f, flt)) && f.preference.unwrap_or(0) > -100;
    let name_l = name.to_ascii_lowercase();
    // (keep this format?, rank by audio?, best rather than worst?)
    let (keep, audio_first, best): (Box<dyn Fn(&Format) -> bool>, bool, bool) = match name_l.as_str() {
        "" | "b" | "best" => (Box::new(|f: &Format| f.has_video() && f.has_audio()), false, true),
        "w" | "worst" => (Box::new(|f: &Format| f.has_video() && f.has_audio()), false, false),
        "b*" | "best*" => (Box::new(|_: &Format| true), false, true),
        "w*" | "worst*" => (Box::new(|_: &Format| true), false, false),
        "bv" | "bestvideo" => (Box::new(|f: &Format| f.is_video_only()), false, true),
        "wv" | "worstvideo" => (Box::new(|f: &Format| f.is_video_only()), false, false),
        "bv*" | "bestvideo*" => (Box::new(|f: &Format| f.has_video()), false, true),
        "wv*" | "worstvideo*" => (Box::new(|f: &Format| f.has_video()), false, false),
        "ba" | "bestaudio" => (Box::new(|f: &Format| f.is_audio_only()), true, true),
        "wa" | "worstaudio" => (Box::new(|f: &Format| f.is_audio_only()), true, false),
        "ba*" | "bestaudio*" => (Box::new(|f: &Format| f.has_audio()), true, true),
        "wa*" | "worstaudio*" => (Box::new(|f: &Format| f.has_audio()), true, false),
        "mp4" | "webm" | "m4a" | "mp3" | "flv" | "3gp" | "ogg" | "wav" | "mkv" | "mov" | "aac" | "opus" | "flac" => {
            let ext = name_l.clone();
            (Box::new(move |f: &Format| f.ext == ext), false, true)
        }
        _ => {
            // A format id, exact.
            return Ok(formats.iter().position(|f| f.format_id == name && ok(f)));
        }
    };
    let mut cands: Vec<usize> = (0..formats.len()).filter(|&i| keep(&formats[i]) && ok(&formats[i])).collect();
    // `bestaudio` on a site with no audio-only format falls back to anything with sound, like yt-dlp.
    if cands.is_empty() && (name_l == "ba" || name_l == "bestaudio") {
        cands = (0..formats.len()).filter(|&i| formats[i].has_audio() && ok(&formats[i])).collect();
    }
    // `best`/`worst` on a site whose formats are all audio-only (or all video-only) picks among them, like yt-dlp's
    // "incomplete formats" case: a music site's best is its best audio.
    if cands.is_empty() && matches!(name_l.as_str(), "" | "b" | "best" | "w" | "worst") {
        let all: Vec<usize> = (0..formats.len()).filter(|&i| ok(&formats[i])).collect();
        let incomplete = all.iter().all(|&i| formats[i].is_audio_only()) || all.iter().all(|&i| formats[i].is_video_only());
        if incomplete {
            let audio = all.first().is_some_and(|&i| formats[i].is_audio_only());
            cands = all;
            cands.sort_by(|&x, &y| compare(&formats[x], &formats[y], audio));
            return Ok(if best { cands.last().copied() } else { cands.first().copied() });
        }
    }
    cands.sort_by(|&x, &y| compare(&formats[x], &formats[y], audio_first));
    Ok(if best { cands.last().copied() } else { cands.first().copied() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(id: &str, ext: &str, v: &str, a: &str, h: u32, tbr: f64) -> Format {
        Format {
            format_id: id.into(),
            ext: ext.into(),
            vcodec: Some(v.into()),
            acodec: Some(a.into()),
            height: (h > 0).then_some(h),
            tbr: Some(tbr),
            ..Default::default()
        }
    }

    fn fixture() -> Vec<Format> {
        vec![
            f("18", "mp4", "avc1", "mp4a", 360, 500.0),
            f("137", "mp4", "avc1.640028", "none", 1080, 4000.0),
            f("248", "webm", "vp9", "none", 1080, 3000.0),
            f("136", "mp4", "avc1.4d401f", "none", 720, 2000.0),
            f("140", "m4a", "none", "mp4a.40.2", 0, 128.0),
            f("251", "webm", "none", "opus", 0, 130.0),
        ]
    }

    #[test]
    fn best_on_an_audio_only_site_is_the_best_audio() {
        let fs = vec![f("mp3-128", "mp3", "none", "mp3", 0, 128.0), f("mp3-v0", "mp3", "none", "mp3", 0, 245.0)];
        assert_eq!(select(&fs, "bv*+ba/b", true).unwrap(), Pick::One(1));
        assert_eq!(select(&fs, "w", true).unwrap(), Pick::One(0));
    }

    #[test]
    fn default_joins_best_video_and_audio() {
        let fs = fixture();
        // vp9 beats avc at the same height; opus beats aac.
        assert_eq!(select(&fs, "", true).unwrap(), Pick::Merge { video: 2, audio: 5 });
        // Without a muxer the single file wins.
        assert_eq!(select(&fs, "", false).unwrap(), Pick::One(0));
    }

    #[test]
    fn filters_ids_and_fallbacks() {
        let fs = fixture();
        assert_eq!(select(&fs, "bv[height<=720]+ba[ext=m4a]", true).unwrap(), Pick::Merge { video: 3, audio: 4 });
        assert_eq!(select(&fs, "bv*[vcodec^=avc]+ba", true).unwrap(), Pick::Merge { video: 1, audio: 5 });
        assert_eq!(select(&fs, "137+140", true).unwrap(), Pick::Merge { video: 1, audio: 4 });
        assert_eq!(select(&fs, "999/18", true).unwrap(), Pick::One(0));
        assert_eq!(select(&fs, "ba", true).unwrap(), Pick::One(5));
        assert_eq!(select(&fs, "wa", true).unwrap(), Pick::One(4));
        assert_eq!(select(&fs, "mp4", true).unwrap(), Pick::One(1));
        assert_eq!(select(&fs, "bv[height>2000]/b", true).unwrap(), Pick::One(0));
        assert!(select(&fs, "bv[height>2000]", true).is_err());
        assert_eq!(select(&fs, "b[filesize<?10M]", true).unwrap(), Pick::One(0));
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_num("10M"), Some(10.0 * 1024.0 * 1024.0));
        assert_eq!(parse_num("1.5GiB"), Some(1.5 * 1024.0 * 1024.0 * 1024.0));
        assert_eq!(parse_num("64k"), Some(64.0 * 1024.0));
        assert_eq!(parse_num("720"), Some(720.0));
    }
}
