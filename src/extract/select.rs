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
    select_sorted(formats, spec, can_merge, None)
}

/// [`select`] with the formats ranked by a `-S` sort order ([`FormatSort`]) instead of dx's default ranking.
pub fn select_sorted(formats: &[Format], spec: &str, can_merge: bool, sort: Option<&FormatSort>) -> Result<Pick, String> {
    let spec = spec.trim();
    let spec = if spec.is_empty() { DEFAULT } else { spec };
    for alt in split_top(spec, '/') {
        let parts = split_top(&alt, '+');
        match parts.len() {
            1 => {
                if let Some(i) = pick_one(formats, &parts[0], sort)? {
                    return Ok(Pick::One(i));
                }
            }
            2 => {
                if !can_merge {
                    continue;
                }
                let v = pick_one(formats, &parts[0], sort)?;
                let a = pick_one(formats, &parts[1], sort)?;
                match (v, a) {
                    // `bv*+ba` where the best "video" already has the audio: no join needed only if it is the same.
                    (Some(v), Some(a)) if v == a => return Ok(Pick::One(v)),
                    // The sound half of a join must be sound only: `ba` falling back to "anything with sound" on a
                    // site without audio-only formats would otherwise name a second video (a DASH variant whose sound
                    // comes from its own track), and two videos can't be joined. The next `/` alternative goes on. A
                    // format named by its id (`137+140`) is taken as asked.
                    (Some(_), Some(a)) if !formats[a].is_audio_only() && formats[a].format_id != parts[1].trim() => {}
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
fn pick_one(formats: &[Format], item: &str, sort: Option<&FormatSort>) -> Result<Option<usize>, String> {
    let rank = |x: &usize, y: &usize, audio: bool| match sort {
        Some(s) => s.compare(&formats[*x], &formats[*y]),
        None => compare(&formats[*x], &formats[*y], audio),
    };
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
            cands.sort_by(|x, y| rank(x, y, audio));
            return Ok(if best { cands.last().copied() } else { cands.first().copied() });
        }
    }
    cands.sort_by(|x, y| rank(x, y, audio_first));
    Ok(if best { cands.last().copied() } else { cands.first().copied() })
}

// ---- `-S` / `--format-sort`: yt-dlp's FormatSorter ----------------------------------------------------------------

/// How a sort field reads a format.
#[derive(Clone, Copy, PartialEq, Debug)]
enum FieldKind {
    /// A number (or the field's default when missing).
    Num,
    /// The position of the value in an ordered list (regexes).
    Ordered,
    /// 0 when the value is not `none`, else -1.
    Bool,
    /// The extractor's preference (`max`: values at or above it count as -1).
    Extractor(Option<f64>),
    /// Compared as text.
    Text,
}

/// The fields `-S` takes, with yt-dlp's names. `combined` ones (`ext`, `codec`) stand for two fields.
const FIELDS: &[(&str, FieldKind)] = &[
    ("hidden", FieldKind::Extractor(Some(-1000.0))),
    ("aud_or_vid", FieldKind::Num),
    ("hasvid", FieldKind::Bool),
    ("hasaud", FieldKind::Bool),
    ("ie_pref", FieldKind::Extractor(None)),
    ("lang", FieldKind::Num),
    ("quality", FieldKind::Num),
    ("res", FieldKind::Num),
    ("height", FieldKind::Num),
    ("width", FieldKind::Num),
    ("fps", FieldKind::Num),
    ("hdr", FieldKind::Ordered),
    ("vcodec", FieldKind::Ordered),
    ("acodec", FieldKind::Ordered),
    ("channels", FieldKind::Num),
    ("size", FieldKind::Num),
    ("filesize", FieldKind::Num),
    ("fs_approx", FieldKind::Num),
    ("br", FieldKind::Num),
    ("tbr", FieldKind::Num),
    ("vbr", FieldKind::Num),
    ("abr", FieldKind::Num),
    ("asr", FieldKind::Num),
    ("proto", FieldKind::Ordered),
    ("vext", FieldKind::Ordered),
    ("aext", FieldKind::Ordered),
    ("source", FieldKind::Num),
    ("id", FieldKind::Text),
];

/// yt-dlp's default order: the forced fields, the priority ones (dropped by `--format-sort-force`), then the rest.
const SORT_DEFAULT: &[&str] = &[
    "hidden", "aud_or_vid", "hasvid", "ie_pref", "lang", "quality", "res", "fps", "hdr:12", "vcodec", "channels", "acodec",
    "size", "br", "asr", "proto", "ext", "hasaud", "source", "id",
];
const SORT_FORCED: &[&str] = &["hidden", "aud_or_vid"];
const SORT_PRIORITY: &[&str] = &["hasvid", "ie_pref"];

/// Other names yt-dlp takes for a field.
fn sort_alias(f: &str) -> &str {
    match f {
        "format_id" => "id",
        "preference" | "extractor" | "extractor_preference" => "ie_pref",
        "language_preference" => "lang",
        "source_preference" => "source",
        "protocol" => "proto",
        "filesize_approx" => "fs_approx",
        "audio_channels" => "channels",
        "dimension" | "resolution" => "res",
        "extension" => "ext",
        "bitrate" => "br",
        "total_bitrate" => "tbr",
        "video_bitrate" => "vbr",
        "audio_bitrate" => "abr",
        "framerate" => "fps",
        "filesize_estimate" => "size",
        "samplerate" => "asr",
        "video_ext" => "vext",
        "audio_ext" => "aext",
        "video_codec" => "vcodec",
        "audio_codec" => "acodec",
        "video" | "has_video" => "hasvid",
        "audio" | "has_audio" => "hasaud",
        other => other,
    }
}

/// The ordered lists, best first (`''` stands for "anything else"; `None` sits after it in yt-dlp's lists).
fn sort_order(field: &str, free: bool) -> (&'static [&'static str], bool, bool) {
    // (list, regex?, has a None entry at the end)
    match field {
        "vcodec" => (&["av0?1", r"vp0?9\.0?2", "vp0?9", "[hx]265|he?vc?", "[hx]264|avc", "vp0?8", "mp4v|h263", "theora", "", "\u{0}none\u{0}", "none"], true, true),
        "acodec" => (&["[af]lac", "wav|aiff", "opus", "vorbis|ogg", "aac", "mp?4a?", "mp3", "ac-?4", "e-?a?c-?3", "ac-?3", "dts", "", "\u{0}none\u{0}", "none"], true, true),
        "hdr" => (&["dv", "(hdr)?12", r"(hdr)?10\+", "(hdr)?10", "hlg", "", "sdr", "\u{0}none\u{0}"], true, true),
        "proto" => (&["(ht|f)tps", "(ht|f)tp$", "m3u8.*", ".*dash", "websocket_frag", "rtmpe?", "", "ws|websocket", "f4"], true, false),
        "vext" if free => (&["webm", "mp4", "mov", "flv", "", "none"], false, false),
        "vext" => (&["mp4", "mov", "webm", "flv", "", "none"], false, false),
        "aext" if free => (&["ogg", "opus", "web[am]", "mp3", "m4a", "aac", "", "none"], true, false),
        "aext" => (&["m4a", "aac", "mp3", "ogg", "opus", "web[am]", "", "none"], true, false),
        _ => (&[], false, false),
    }
}

/// A value's place in its field's ordered list: list length minus its index (higher is better), as yt-dlp scores it.
fn order_value(field: &str, value: Option<&str>, free: bool) -> f64 {
    let (list, regex, _) = sort_order(field, free);
    let n = list.len() as f64;
    let empty = list.iter().position(|x| x.is_empty()).map(|i| i as f64).unwrap_or(n + 1.0);
    match value {
        // yt-dlp's lists end in `None`: an unknown value scores just above the bottom.
        None => match list.iter().position(|x| *x == "\u{0}none\u{0}") {
            Some(i) => n - i as f64,
            None => n - empty,
        },
        Some(v) => {
            let v = v.to_ascii_lowercase();
            for (i, pat) in list.iter().enumerate() {
                if pat.is_empty() || pat.starts_with('\u{0}') {
                    continue;
                }
                let hit = if regex {
                    regex::Regex::new(&format!("^(?:{pat})")).map(|r| r.is_match(&v)).unwrap_or(false)
                } else {
                    *pat == v
                };
                if hit {
                    return n - i as f64;
                }
            }
            n - empty
        }
    }
}

/// One field of a sort order: `+` prefers the smallest, `:limit` prefers the largest up to the limit, `~limit` the
/// closest to it.
#[derive(Clone, Debug)]
struct SortItem {
    field: &'static str,
    kind: FieldKind,
    reverse: bool,
    closest: bool,
    limit: Option<f64>,
}

/// A field's score for one format, compared like yt-dlp's tuples: missing < under a limit < plain < text.
#[derive(Clone, Debug, PartialEq, PartialOrd)]
enum Score {
    Missing,
    Num(i8, f64, f64),
    Text(String),
}

/// yt-dlp's `-S` sort order (`res:720,+size,vcodec:h264`). Built on its default order the way yt-dlp builds it:
/// the forced fields, the priority ones unless `--format-sort-force`, the user's, then the default.
#[derive(Clone, Debug)]
pub struct FormatSort {
    items: Vec<SortItem>,
    free: bool,
}

/// `100M`, `1.5k`, `720` as a number (sizes in 1024s, like yt-dlp's `parse_bytes`).
fn parse_bytes(s: &str) -> Option<f64> {
    let s = s.trim();
    let (num, mult) = match s.chars().last()?.to_ascii_lowercase() {
        c @ ('b' | 'k' | 'm' | 'g' | 't' | 'p' | 'e' | 'z' | 'y') => {
            let p = "bkmgtpezy".find(c).unwrap_or(0) as i32;
            (&s[..s.len() - 1], 1024f64.powi(p))
        }
        _ => (s, 1.0),
    };
    num.trim().parse::<f64>().ok().map(|n| n * mult)
}

impl FormatSort {
    /// Builds the order from `-S` fields (each list item may hold several, comma-separated).
    pub fn new(user: &[String], force: bool, prefer_free: bool) -> Result<FormatSort, String> {
        let mut s = FormatSort { items: Vec::new(), free: prefer_free };
        let user: Vec<String> = user.iter().flat_map(|u| u.split(',').map(|x| x.trim().to_string()).collect::<Vec<_>>()).filter(|x| !x.is_empty()).collect();
        let mut list: Vec<String> = SORT_FORCED.iter().map(|x| x.to_string()).collect();
        if !force {
            list.extend(SORT_PRIORITY.iter().map(|x| x.to_string()));
        }
        let n_builtin = list.len();
        list.extend(user.iter().cloned());
        let n_user_end = list.len();
        list.extend(SORT_DEFAULT.iter().map(|x| x.to_string()));
        let re = regex::Regex::new(r"^ *(\+)?([a-zA-Z0-9_]+)(?:([~:])(.*?))? *$").expect("valid regex");
        for (k, item) in list.iter().enumerate() {
            let c = re.captures(item).ok_or_else(|| format!("-S: bad sort field `{item}`"))?;
            let reverse = c.get(1).is_some();
            let name = c[2].to_ascii_lowercase();
            let closest = c.get(3).is_some_and(|m| m.as_str() == "~");
            let limit_text = c.get(4).map(|m| m.as_str().to_string());
            let field = sort_alias(&name).to_string();
            // `ext` and `codec` stand for two fields, each with its own limit (`ext:mp4:m4a`).
            let parts: Vec<&str> = match field.as_str() {
                "ext" => vec!["vext", "aext"],
                "codec" => vec!["vcodec", "acodec"],
                f => vec![f],
            };
            let limits: Vec<Option<String>> = match &limit_text {
                Some(l) if parts.len() > 1 && l.contains(':') => l.split(':').map(|x| Some(x.to_string())).collect(),
                l => vec![l.clone(); parts.len()],
            };
            for (i, p) in parts.iter().enumerate() {
                let Some(&(fname, kind)) = FIELDS.iter().find(|(n, _)| n == p) else {
                    if (n_builtin..n_user_end).contains(&k) {
                        return Err(format!("-S: unknown sort field `{name}` (res, fps, hdr, vcodec, acodec, channels, br, tbr, vbr, abr, size, filesize, fs_approx, asr, proto, ext, vext, aext, lang, quality, source, hasvid, hasaud, ie_pref, id)"));
                    }
                    continue;
                };
                if s.items.iter().any(|x| x.field == fname) {
                    continue;
                }
                let lt = limits.get(i).cloned().flatten().filter(|l| !l.is_empty());
                let limit = lt.as_deref().and_then(|l| match kind {
                    FieldKind::Ordered => Some(order_value(fname, Some(l), s.free)),
                    FieldKind::Text => None,
                    _ if matches!(fname, "size" | "filesize" | "fs_approx") => parse_bytes(l),
                    _ => l.trim().parse::<f64>().ok(),
                });
                s.items.push(SortItem { field: fname, kind, reverse, closest: closest && limit.is_some(), limit });
            }
        }
        Ok(s)
    }

    /// The raw value of a field for `f` (before limits and direction).
    fn value(&self, f: &Format, field: &str, kind: FieldKind) -> Option<Score> {
        let num = |x: Option<f64>| x.map(|v| Score::Num(0, v, 0.0));
        let vbr = || if f.vcodec.as_deref() == Some("none") { Some(0.0) } else { f.tbr.zip(f.abr).map(|(t, a)| t - a).filter(|v| *v != 0.0) };
        let abr = || if f.acodec.as_deref() == Some("none") { Some(0.0) } else { f.abr.or_else(|| f.tbr.zip(vbr()).map(|(t, v)| t - v)).filter(|v| *v != 0.0) };
        let proto = || match f.protocol {
            super::Protocol::Https => "https",
            super::Protocol::M3u8 => "m3u8_native",
            super::Protocol::Dash => "http_dash_segments",
        };
        let vext = || if f.vcodec.as_deref() == Some("none") { "none".to_string() } else { f.ext.to_ascii_lowercase() };
        let aext = || {
            if f.vcodec.as_deref() == Some("none") && f.acodec.as_deref() != Some("none") {
                f.ext.to_ascii_lowercase()
            } else {
                "none".to_string()
            }
        };
        match kind {
            FieldKind::Extractor(max) => {
                let p = f.preference.map(f64::from);
                Some(Score::Num(0, match (p, max) {
                    (None, _) => -1.0,
                    (Some(v), Some(m)) if v >= m => -1.0,
                    (Some(v), _) => v,
                }, 0.0))
            }
            FieldKind::Bool => {
                let v = if field == "hasvid" { f.vcodec.as_deref() } else { f.acodec.as_deref() };
                Some(Score::Num(0, if v == Some("none") { -1.0 } else { 0.0 }, 0.0))
            }
            FieldKind::Ordered => {
                let v: Option<String> = match field {
                    "vcodec" => f.vcodec.clone(),
                    "acodec" => f.acodec.clone(),
                    "hdr" => f.dynamic_range.clone(),
                    "proto" => Some(proto().to_string()),
                    "vext" => Some(vext()),
                    "aext" => Some(aext()),
                    _ => None,
                };
                Some(Score::Num(0, order_value(field, v.as_deref(), self.free), 0.0))
            }
            FieldKind::Text => Some(Score::Text(f.format_id.to_ascii_lowercase())),
            FieldKind::Num => match field {
                "aud_or_vid" => num(Some(if f.vcodec.as_deref() != Some("none") || f.acodec.as_deref() != Some("none") { 1.0 } else { 0.0 })),
                // No language or quality preference in dx's formats: yt-dlp's default, -1.
                "lang" | "quality" | "source" => num(Some(-1.0)),
                "res" => num(Some([f.height, f.width].iter().flatten().copied().min().map(f64::from).unwrap_or(0.0))),
                "height" => num(f.height.map(f64::from)),
                "width" => num(f.width.map(f64::from)),
                "fps" => num(f.fps),
                "channels" => None,
                "size" => num(f.filesize.or(f.filesize_approx).filter(|s| *s > 0).map(|s| s as f64)),
                "filesize" => num(f.filesize.map(|s| s as f64)),
                "fs_approx" => num(f.filesize_approx.map(|s| s as f64)),
                "br" => num(f.tbr.filter(|v| *v != 0.0).or_else(vbr).or_else(abr)),
                "tbr" => num(f.tbr.or_else(|| vbr().zip(abr()).map(|(v, a)| v + a)).filter(|v| *v != 0.0)),
                "vbr" => num(vbr()),
                "abr" => num(abr()),
                "asr" => num(f.asr.map(f64::from)),
                _ => None,
            },
        }
    }

    fn score(&self, f: &Format, it: &SortItem) -> Score {
        let v = match self.value(f, it.field, it.kind) {
            None => return Score::Missing,
            Some(Score::Num(_, v, _)) => v,
            Some(other) => return other,
        };
        match it.limit {
            Some(l) if it.closest => Score::Num(0, -(v - l).abs(), if it.reverse { v - l } else { l - v }),
            l if !it.reverse && l.is_none_or(|l| v <= l) => Score::Num(0, v, 0.0),
            l if l.is_none_or(|l| (it.reverse && v == l) || v > l) => Score::Num(0, -v, 0.0),
            _ => Score::Num(-1, v, 0.0),
        }
    }

    /// Greater means `a` is better.
    pub fn compare(&self, a: &Format, b: &Format) -> Ordering {
        for it in &self.items {
            let (x, y) = (self.score(a, it), self.score(b, it));
            let ord = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    }

    /// The fields in order, as yt-dlp's verbose output lists them.
    pub fn describe(&self) -> String {
        self.items
            .iter()
            .filter(|i| !matches!(i.field, "hidden" | "aud_or_vid"))
            .map(|i| format!("{}{}{}", if i.reverse { "+" } else { "" }, i.field, i.limit.map(|l| format!("{}{l}", if i.closest { "~" } else { ":" })).unwrap_or_default()))
            .collect::<Vec<_>>()
            .join(",")
    }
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

#[cfg(test)]
mod sort_tests {
    use super::*;

    fn f(id: &str, ext: &str, v: &str, a: Option<&str>, h: u32, tbr: f64) -> Format {
        Format { format_id: id.into(), ext: ext.into(), vcodec: Some(v.into()), acodec: a.map(str::to_string), height: (h > 0).then_some(h), tbr: Some(tbr), ..Default::default() }
    }

    fn fixture() -> Vec<Format> {
        vec![
            f("18", "mp4", "avc1", Some("mp4a"), 360, 500.0),
            f("137", "mp4", "avc1.640028", Some("none"), 1080, 4000.0),
            f("248", "webm", "vp9", Some("none"), 1080, 3000.0),
            f("136", "mp4", "avc1.4d401f", Some("none"), 720, 2000.0),
            f("140", "m4a", "none", Some("mp4a.40.2"), 0, 128.0),
            f("251", "webm", "none", Some("opus"), 0, 130.0),
        ]
    }

    fn sort(fields: &[&str], force: bool, free: bool) -> FormatSort {
        FormatSort::new(&fields.iter().map(|s| s.to_string()).collect::<Vec<_>>(), force, free).unwrap()
    }

    #[test]
    fn audio_half_of_a_join_must_be_audio_only() {
        // A DASH manifest's video variants (sound in its own track, codec unknown) and no audio-only format: `ba`
        // falls back to "anything with sound", which is a second video. The join is refused and the next `/`
        // alternative is taken (Dzen with `-f 'bv*[height<=360]+ba'`).
        let fs = vec![f("dash-360", "mp4", "avc1.4d401e", None, 360, 600.0), f("dash-720", "mp4", "avc1.4d401f", None, 720, 1800.0)];
        assert!(select(&fs, "bv*[height<=360]+ba", true).is_err());
        assert_eq!(select(&fs, "bv*[height<=360]+ba/b[height<=360]", true).unwrap(), Pick::One(0));
        // With a real audio-only format the join happens.
        let mut with_audio = fs.clone();
        with_audio.push(f("dash-audio", "m4a", "none", Some("mp4a.40.2"), 0, 128.0));
        assert_eq!(select(&with_audio, "bv*[height<=360]+ba", true).unwrap(), Pick::Merge { video: 0, audio: 2 });
        // Formats named by id are joined as asked.
        assert_eq!(select(&fs, "dash-360+dash-720", true).unwrap(), Pick::Merge { video: 0, audio: 1 });
    }

    #[test]
    fn format_sort_like_yt_dlp() {
        let fs = fixture();
        // `-S res:720`: the largest up to 720p.
        assert_eq!(select_sorted(&fs, "", true, Some(&sort(&["res:720"], false, false))).unwrap(), Pick::Merge { video: 3, audio: 5 });
        // `-S vcodec:h264`: avc preferred over vp9 at the same height.
        assert_eq!(select_sorted(&fs, "", true, Some(&sort(&["vcodec:h264"], false, false))).unwrap(), Pick::Merge { video: 1, audio: 5 });
        // `-S +res`: the smallest.
        assert_eq!(select_sorted(&fs, "bv", true, Some(&sort(&["+res"], false, false))).unwrap(), Pick::One(3));
        // `-S acodec:aac`: m4a audio.
        assert_eq!(select_sorted(&fs, "ba", true, Some(&sort(&["acodec:aac"], false, false))).unwrap(), Pick::One(4));
        // `-S +size,+br`: the cheapest (sizes unknown, so bit rate decides).
        assert_eq!(select_sorted(&fs, "bv", true, Some(&sort(&["+size", "+br"], false, false))).unwrap(), Pick::One(3));
        // yt-dlp's default order agrees with dx's own ranking here.
        assert_eq!(select_sorted(&fs, "", true, Some(&sort(&[], false, false))).unwrap(), Pick::Merge { video: 2, audio: 5 });
    }

    #[test]
    fn prefer_free_formats_and_force() {
        let fs = vec![f("a", "mp4", "avc1", Some("mp4a"), 720, 1000.0), f("b", "webm", "avc1", Some("mp4a"), 720, 1000.0)];
        assert_eq!(select_sorted(&fs, "b", true, Some(&sort(&[], false, false))).unwrap(), Pick::One(0));
        assert_eq!(select_sorted(&fs, "b", true, Some(&sort(&[], false, true))).unwrap(), Pick::One(1));
        assert!(sort(&["res:720"], false, false).describe().starts_with("hasvid,ie_pref,res:720,lang,"));
        // `--format-sort-force`: the user's fields come before `hasvid` and `ie_pref`.
        assert!(sort(&["res:720"], true, false).describe().starts_with("res:720,hasvid,ie_pref,lang,"));
        // `ext:mp4:m4a` sets both extension fields.
        assert!(sort(&["ext:mp4:m4a"], false, false).describe().contains("vext:"));
        assert!(FormatSort::new(&["bogus".into()], false, false).is_err());
        assert!(FormatSort::new(&["res:720,fps".into()], false, false).is_ok());
    }
}
