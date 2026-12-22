//! Subtitle cues read from an SRT or WebVTT file, and laid out as the back-to-back samples an MP4 text track holds.
//!
//! The reader is lenient on purpose: sites and subtitle sources write both formats loosely (no numbers, a dot or a
//! comma before the milliseconds, hours left out, styling tags, YouTube's word timings). A cue is any block with a
//! `start --> end` line; everything else (the WEBVTT header, NOTE, STYLE and REGION blocks) is skipped. Tags are
//! dropped and the common character references decoded, so the text is plain, as a tx3g sample holds it.
//!
//! An MP4 text track shows one sample at a time, end to end from time zero, so overlapping cues are merged into one
//! sample with each line once, and gaps become empty samples. Pure: tested on any host.

/// A file larger than this is not read: a feature film's subtitles are well under 200 KB.
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// More cues than this are left out (a ten-hour stream's word-by-word captions stay under it).
const MAX_CUES: usize = 200_000;
/// A cue's text is cut to this many bytes at a character boundary; a tx3g sample holds at most 65535.
const MAX_CUE_TEXT: usize = 4096;
/// A track gets at most this many samples. The input caps (file size, cue count) don't bound the samples: a crafted
/// file of short overlapping cues makes one sample per millisecond, each with different text.
pub const MAX_SAMPLES: usize = 20_000;
/// At most this many cues share the screen; past it the one that started first gives way to the newest. Real
/// subtitles have two or three at once; this keeps each sample's work small however the cues overlap.
const MAX_ACTIVE: usize = 64;

/// One cue: shown from `start_ms` until `end_ms`, its lines joined with `\n`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// One sample of a text track: `text` (empty for nothing on screen) shown for `dur_ms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    pub dur_ms: u64,
    pub text: String,
}

/// The cues of the subtitle file at `path`. Empty when it can't be read, isn't a file, or is larger than
/// [`MAX_FILE_BYTES`]: a subtitle that can't be read is left out, never a failure.
pub fn read_file(path: &std::path::Path) -> Vec<Cue> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => std::fs::read(path).map(|b| parse(&b)).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Reads the cues of an SRT or WebVTT file. Unreadable blocks are skipped; a file with none gives an empty list.
pub fn parse(bytes: &[u8]) -> Vec<Cue> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() && out.len() < MAX_CUES {
        let Some((start_ms, end_ms)) = timing(lines[i]) else {
            i += 1;
            continue;
        };
        i += 1;
        let mut body: Vec<&str> = Vec::new();
        while i < lines.len() && timing(lines[i]).is_none() {
            if lines[i].trim().is_empty() {
                // A blank line ends the cue, but only once it has text: YouTube's captions put a line of one space
                // between the times and the words, which ended every cue there before its text.
                if lines[i].is_empty() || !body.is_empty() {
                    break;
                }
                i += 1;
                continue;
            }
            body.push(lines[i]);
            i += 1;
        }
        let text = clean(&body.join("\n"));
        if end_ms > start_ms && !text.is_empty() {
            out.push(Cue { start_ms, end_ms, text });
        }
    }
    out
}

/// The times of a `start --> end` line (WebVTT settings after the end are ignored), or None for any other line.
fn timing(line: &str) -> Option<(u64, u64)> {
    let (a, b) = line.split_once("-->")?;
    let start = time(a.trim())?;
    let end = time(b.split_whitespace().next()?)?;
    Some((start, end))
}

/// `HH:MM:SS,mmm`, `HH:MM:SS.mmm` or `MM:SS.mmm`, in milliseconds. The fraction may have one to three digits.
fn time(s: &str) -> Option<u64> {
    let (clock, frac) = match s.rfind([',', '.']) {
        Some(p) => (&s[..p], &s[p + 1..]),
        None => (s, ""),
    };
    if frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut ms: u64 = 0;
    for (k, d) in frac.bytes().enumerate() {
        ms += u64::from(d - b'0') * [100, 10, 1][k];
    }
    let parts: Vec<&str> = clock.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let mut secs: u64 = 0;
    for (k, p) in parts.iter().enumerate() {
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let v: u64 = p.parse().ok()?;
        // Every field after the first (minutes, seconds) stays under 60.
        if k > 0 && v >= 60 {
            return None;
        }
        secs = secs * 60 + v;
    }
    Some(secs * 1000 + ms)
}

/// Plain text: tags (`<i>`, `<c.color>`, `<00:00:01.000>`) and SRT's `{\\an8}` overrides dropped, character
/// references decoded, each line trimmed, empty lines left out. A huge block is cut first, so this stays quick.
fn clean(raw: &str) -> String {
    let raw = cut(raw.to_string(), MAX_CUE_TEXT * 4);
    let mut plain = String::with_capacity(raw.len());
    let mut i = 0;
    while let Some(c) = raw[i..].chars().next() {
        if let Some(n) = tag_len(&raw[i..]) {
            i += n;
            continue;
        }
        plain.push(c);
        i += c.len_utf8();
    }
    let decoded = decode_refs(&plain);
    let lines: Vec<&str> = decoded.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    cut(lines.join("\n"), MAX_CUE_TEXT)
}

/// The byte length of the tag `rest` starts with, or None when it starts with text. `<` opens a tag only when a letter,
/// a digit (WebVTT's `<00:00:01.000>`), `/` or `!` follows it, and `{\\` opens an SRT override; either is a tag only
/// when its closing mark comes before the next opening mark or line end. So "I <3 you" and "a < b and b > c" stay text.
fn tag_len(rest: &str) -> Option<usize> {
    let (open, close) = if let Some(after) = rest.strip_prefix('<') {
        let next = after.chars().next()?;
        if !(next == '/' || next == '!' || next.is_ascii_alphanumeric()) {
            return None;
        }
        ('<', '>')
    } else if rest.starts_with("{\\") {
        ('{', '}')
    } else {
        return None;
    };
    let end = rest[1..].find([close, open, '\n'])? + 1;
    rest[end..].starts_with(close).then_some(end + 1)
}

/// Decodes `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, `&nbsp;`, the direction marks and numeric references.
/// Anything else stays as written.
fn decode_refs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let after = &rest[p..];
        let end = after.find(';').filter(|&e| e <= 10);
        let decoded = end.and_then(|e| {
            let name = &after[1..e];
            let c = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "lrm" => Some('\u{200e}'),
                "rlm" => Some('\u{200f}'),
                _ => {
                    let n = if let Some(h) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                        u32::from_str_radix(h, 16).ok()
                    } else {
                        name.strip_prefix('#').and_then(|d| d.parse::<u32>().ok())
                    };
                    n.and_then(char::from_u32).filter(|c| *c != '\0')
                }
            };
            c.map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `s` cut to at most `max` bytes at a character boundary.
fn cut(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

/// The samples of a text track for `cues`, end to end from time zero. Cues overlapping in time share one sample, each
/// line once, in the order the cues start; a gap is an empty sample. With `limit_ms` (the video's length) nothing
/// runs past it. Empty when no cue is left.
///
/// The track stops early, keeping what came before, once its samples would take more than `budget` bytes as tx3g
/// samples (two length bytes and the text each) or number more than [`MAX_SAMPLES`]. The budget is checked while
/// laying out, before any sample data is made, so a hostile file never allocates past it.
pub fn layout(cues: &[Cue], limit_ms: Option<u64>, budget: usize) -> Vec<Sample> {
    let limit = limit_ms.unwrap_or(u64::MAX);
    let mut list: Vec<(usize, &Cue, u64)> = cues
        .iter()
        .enumerate()
        .filter(|(_, c)| c.start_ms < limit && c.end_ms > c.start_ms)
        .map(|(i, c)| (i, c, c.end_ms.min(limit)))
        .collect();
    if list.is_empty() {
        return Vec::new();
    }
    list.sort_by_key(|(i, c, _)| (c.start_ms, *i));
    let mut cuts: Vec<u64> = list.iter().flat_map(|(_, c, end)| [c.start_ms, *end]).collect();
    cuts.push(0);
    cuts.sort_unstable();
    cuts.dedup();

    let mut out: Vec<Sample> = Vec::new();
    let mut active: Vec<(usize, &Cue, u64)> = Vec::new();
    let mut next = 0;
    let mut used = 0usize;
    for w in cuts.windows(2) {
        let (from, to) = (w[0], w[1]);
        active.retain(|(_, _, end)| *end > from);
        while next < list.len() && list[next].1.start_ms <= from {
            if list[next].2 > from {
                if active.len() == MAX_ACTIVE {
                    active.remove(0);
                }
                active.push(list[next]);
            }
            next += 1;
        }
        let text = window_text(&active);
        match out.last_mut() {
            Some(last) if last.text == text => last.dur_ms += to - from,
            _ => {
                let size = 2 + text.len();
                if out.len() == MAX_SAMPLES || used + size > budget {
                    break;
                }
                used += size;
                out.push(Sample { dur_ms: to - from, text });
            }
        }
    }
    out
}

/// The text on screen while `active` show: each line once, in the order the cues started, cut to [`MAX_CUE_TEXT`].
/// It stops reading once the cut is reached, so a window costs at most about that many bytes of work.
fn window_text(active: &[(usize, &Cue, u64)]) -> String {
    let mut seen = std::collections::HashSet::new();
    let mut text = String::new();
    'cues: for (_, c, _) in active {
        for l in c.text.lines() {
            if seen.insert(l) {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(l);
                if text.len() >= MAX_CUE_TEXT {
                    break 'cues;
                }
            }
        }
    }
    cut(text, MAX_CUE_TEXT)
}

// ---- writers (`--convert-subs`) -----------------------------------------------------------------------------------

/// `HH:MM:SS<sep>mmm`.
fn clock(ms: u64, sep: char) -> String {
    format!("{:02}:{:02}:{:02}{sep}{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// Cues with text, in time order.
fn sorted(cues: &[Cue]) -> Vec<&Cue> {
    let mut v: Vec<&Cue> = cues.iter().filter(|c| !c.text.trim().is_empty()).collect();
    v.sort_by_key(|c| (c.start_ms, c.end_ms));
    v
}

/// SubRip: numbered blocks, `00:00:01,000 --> 00:00:02,500`.
pub fn to_srt(cues: &[Cue]) -> String {
    let mut s = String::new();
    for (i, c) in sorted(cues).into_iter().enumerate() {
        s += &format!("{}\n{} --> {}\n{}\n\n", i + 1, clock(c.start_ms, ','), clock(c.end_ms.max(c.start_ms), ','), c.text.trim_end());
    }
    s
}

/// WebVTT: the header, then `00:00:01.000 --> 00:00:02.500` blocks. `-->` in a cue's text is spelled `--&gt;`.
pub fn to_vtt(cues: &[Cue]) -> String {
    let mut s = String::from("WEBVTT\n\n");
    for c in sorted(cues) {
        let text = c.text.trim_end().replace('&', "&amp;").replace('<', "&lt;").replace("-->", "--&gt;");
        s += &format!("{} --> {}\n{}\n\n", clock(c.start_ms, '.'), clock(c.end_ms.max(c.start_ms), '.'), text);
    }
    s
}

/// Advanced SubStation Alpha with one default style, as ffmpeg writes a conversion: `Dialogue:` lines timed
/// `H:MM:SS.cc`, line breaks as `\N`.
pub fn to_ass(cues: &[Cue]) -> String {
    let t = |ms: u64| format!("{}:{:02}:{:02}.{:02}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000 / 10);
    let mut s = String::from(
        "[Script Info]\n; Script generated by dx\nScriptType: v4.00+\nPlayResX: 384\nPlayResY: 288\nScaledBorderAndShadow: yes\n\n\
         [V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Default,Arial,16,&Hffffff,&Hffffff,&H0,&H0,0,0,0,0,100,100,0,0,1,1,0,2,10,10,10,0\n\n\
         [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    );
    for c in sorted(cues) {
        let text = c.text.trim_end().replace('{', "\\{").replace('\n', "\\N");
        s += &format!("Dialogue: 0,{},{},Default,,0,0,0,,{}\n", t(c.start_ms), t(c.end_ms.max(c.start_ms)), text);
    }
    s
}

/// LRC lyrics: `[mm:ss.xx]text`, one line per cue (its lines joined with a space).
pub fn to_lrc(cues: &[Cue]) -> String {
    let mut s = String::new();
    for c in sorted(cues) {
        let ms = c.start_ms;
        s += &format!("[{:02}:{:02}.{:02}]{}\n", ms / 60_000, ms / 1000 % 60, ms % 1000 / 10, c.text.trim().replace('\n', " "));
    }
    s
}

/// The cues written as `format` (`srt`, `vtt`, `ass` or `lrc`).
pub fn write_as(cues: &[Cue], format: &str) -> Option<String> {
    Some(match format {
        "srt" => to_srt(cues),
        "vtt" => to_vtt(cues),
        "ass" | "ssa" => to_ass(cues),
        "lrc" => to_lrc(cues),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_srt_vtt_ass_and_lrc_that_read_back() {
        let cues = vec![cue(61_250, 63_000, "Second <one>"), cue(1_000, 2_500, "Hello\nworld"), cue(3_000, 3_000, "  ")];
        let srt = to_srt(&cues);
        assert_eq!(srt, "1\n00:00:01,000 --> 00:00:02,500\nHello\nworld\n\n2\n00:01:01,250 --> 00:01:03,000\nSecond <one>\n\n");
        let vtt = to_vtt(&cues);
        assert!(vtt.starts_with("WEBVTT\n\n00:00:01.000 --> 00:00:02.500\nHello\nworld\n\n"));
        assert!(vtt.contains("Second &lt;one>"));
        // Both read back to the same cues.
        let back = parse(vtt.as_bytes());
        assert_eq!(back, vec![cue(1_000, 2_500, "Hello\nworld"), cue(61_250, 63_000, "Second <one>")]);
        assert_eq!(parse(srt.as_bytes()).len(), 2);
        let ass = to_ass(&cues);
        assert!(ass.contains("Dialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,Hello\\Nworld\n"));
        assert!(ass.contains("[V4+ Styles]"));
        assert_eq!(to_lrc(&cues), "[00:01.00]Hello world\n[01:01.25]Second <one>\n");
        assert!(write_as(&cues, "ttml").is_none());
    }

    fn cue(a: u64, b: u64, t: &str) -> Cue {
        Cue { start_ms: a, end_ms: b, text: t.into() }
    }

    fn s(d: u64, t: &str) -> Sample {
        Sample { dur_ms: d, text: t.into() }
    }

    #[test]
    fn reads_youtube_captions_with_a_space_line_before_the_words() {
        let vtt = "WEBVTT\nKind: captions\n\n00:03:15.192 --> 00:03:59.722 align:start position:0%\n \n[music]\n\n00:03:59.722 --> 00:03:59.732 align:start position:0%\n \n \n\n00:04:14.959 --> 00:04:18.229 align:start position:0%\n \nHeat.<00:04:16.107><c> [music]</c>\n";
        assert_eq!(parse(vtt.as_bytes()), vec![cue(195_192, 239_722, "[music]"), cue(254_959, 258_229, "Heat. [music]")]);
        // A spaced separator line after text still ends the cue (loose SRT files).
        let srt = "1\n00:00:01,000 --> 00:00:02,000\nOne\n  \n2\n00:00:03,000 --> 00:00:04,000\nTwo\n";
        assert_eq!(parse(srt.as_bytes()), vec![cue(1000, 2000, "One"), cue(3000, 4000, "Two")]);
    }

    #[test]
    fn reads_srt() {
        let srt = "1\r\n00:00:01,000 --> 00:00:02,500\r\nHello <i>there</i>\r\nsecond line\r\n\r\n2\r\n00:01:00,05 --> 00:01:01,000\r\n{\\an8}Top &amp; more\r\n";
        assert_eq!(
            parse(srt.as_bytes()),
            vec![cue(1000, 2500, "Hello there\nsecond line"), cue(60_050, 61_000, "Top & more")]
        );
    }

    #[test]
    fn reads_webvtt_with_settings_notes_and_word_timings() {
        let vtt = "\u{feff}WEBVTT\nKind: captions\nLanguage: en\n\nNOTE a note\nover two lines\n\nSTYLE\n::cue { color: red }\n\n00:00.500 --> 00:02.000 align:start position:0%\nhello<00:00:00.640><c> world</c>\n\nintro\n01:02:03.004 --> 01:02:04.000\n&lt;b&gt; isn't a tag&nbsp;here\n";
        assert_eq!(
            parse(vtt.as_bytes()),
            vec![cue(500, 2000, "hello world"), cue(3_723_004, 3_724_000, "<b> isn't a tag here")]
        );
    }

    #[test]
    fn skips_broken_and_empty_cues() {
        let srt = "00:00:01,000 --> 00:00:00,500\nbackwards\n\n00:00:02,000 --> 00:00:03,000\n<i></i>\n\n00:00:xx,000 --> 00:00:04,000\nbad time\n\nnot a cue at all\n\n00:00:05,000 --> 00:00:06,000\nkept\n";
        assert_eq!(parse(srt.as_bytes()), vec![cue(5000, 6000, "kept")]);
        assert!(parse(b"").is_empty());
        assert!(parse(&[0xFF, 0xFE, 0x00]).is_empty());
    }

    #[test]
    fn a_cue_line_right_after_text_starts_a_new_cue() {
        // No blank line between two cues, as some files have.
        let srt = "00:00:01,000 --> 00:00:02,000\nOne\n00:00:02,000 --> 00:00:03,000\nTwo\n";
        assert_eq!(parse(srt.as_bytes()), vec![cue(1000, 2000, "One"), cue(2000, 3000, "Two")]);
    }

    #[test]
    fn times_take_every_written_form() {
        assert_eq!(time("00:00:01,5"), Some(1500));
        assert_eq!(time("00:00:01.50"), Some(1500));
        assert_eq!(time("1:02.003"), Some(62_003));
        assert_eq!(time("100:00:00.000"), Some(360_000_000));
        assert_eq!(time("00:61.000"), None);
        assert_eq!(time("00:00:00.0001"), None);
        assert_eq!(time("12"), None);
    }

    #[test]
    fn layout_fills_gaps_and_starts_at_zero() {
        let out = layout(&[cue(1000, 2000, "a"), cue(3000, 4000, "b")], None, usize::MAX);
        assert_eq!(out, vec![s(1000, ""), s(1000, "a"), s(1000, ""), s(1000, "b")]);
    }

    #[test]
    fn layout_merges_overlaps_each_line_once() {
        // YouTube's rolling captions: the next cue repeats the line before it.
        let cues = [cue(0, 2000, "hello world"), cue(1000, 3000, "hello world\nthis is"), cue(2500, 3500, "more")];
        let out = layout(&cues, None, usize::MAX);
        assert_eq!(
            out,
            vec![s(1000, "hello world"), s(1500, "hello world\nthis is"), s(500, "hello world\nthis is\nmore"), s(500, "more")]
        );
        let total: u64 = out.iter().map(|x| x.dur_ms).sum();
        assert_eq!(total, 3500);
    }

    #[test]
    fn layout_joins_back_to_back_samples_with_the_same_text() {
        assert_eq!(layout(&[cue(0, 1000, "x"), cue(1000, 2000, "x")], None, usize::MAX), vec![s(2000, "x")]);
    }

    #[test]
    fn layout_stops_at_the_video_end() {
        let out = layout(&[cue(500, 5000, "long"), cue(6000, 7000, "after")], Some(3000), usize::MAX);
        assert_eq!(out, vec![s(500, ""), s(2500, "long")]);
        assert!(layout(&[cue(4000, 5000, "late")], Some(3000), usize::MAX).is_empty());
        assert!(layout(&[], None, usize::MAX).is_empty());
    }

    #[test]
    fn long_text_is_cut_at_a_character_boundary() {
        let long = "é".repeat(MAX_CUE_TEXT);
        let c = clean(&long);
        assert!(c.len() <= MAX_CUE_TEXT);
        assert!(c.chars().all(|ch| ch == 'é'));
    }

    #[test]
    fn a_lone_angle_or_brace_is_text_not_a_tag() {
        assert_eq!(clean("I <3 you"), "I <3 you");
        assert_eq!(clean("I <3 you\nit's > fine"), "I <3 you\nit's > fine");
        assert_eq!(clean("a < b and b > c"), "a < b and b > c");
        assert_eq!(clean("<b>bold</b> and 1 < 2"), "bold and 1 < 2");
        assert_eq!(clean("x <y < z> w"), "x <y < z> w");
        assert_eq!(clean("{\\an8}Top {not a tag}"), "Top {not a tag}");
        assert_eq!(clean("a {\\b1 b\nc} d"), "a {\\b1 b\nc} d");
    }

    /// An SRT time for `ms`.
    fn srt_time(ms: u64) -> String {
        format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    }

    fn bytes_of(samples: &[Sample]) -> usize {
        samples.iter().map(|s| 2 + s.text.len()).sum()
    }

    #[test]
    fn a_hostile_file_stays_under_the_budget_and_finishes_fast() {
        // 186,000 cues a millisecond apart, each half a second long with its own line: about 500 on screen at once, so
        // every millisecond would be a new sample of 4 KB (about 760 MB) without the caps. It fits the 8 MiB file cap.
        let mut srt = String::new();
        for i in 0..186_000u64 {
            srt.push_str(&format!("{} --> {}\n{i:x}\n\n", srt_time(i + 1), srt_time(i + 501)));
        }
        assert!(srt.len() as u64 <= MAX_FILE_BYTES, "{} bytes", srt.len());
        let cues = parse(srt.as_bytes());
        assert_eq!(cues.len(), 186_000);
        let budget = 64 * 1024 * 1024;
        let started = std::time::Instant::now();
        let out = layout(&cues, None, budget);
        assert!(started.elapsed().as_secs() < 10, "took {:?}", started.elapsed());
        assert!(!out.is_empty() && out.len() <= MAX_SAMPLES);
        assert!(bytes_of(&out) <= budget);
        assert!(out.iter().all(|s| s.text.len() <= MAX_CUE_TEXT && s.text.lines().count() <= MAX_ACTIVE));
        // A small budget stops the track early and keeps what fits.
        let small = layout(&cues, None, 10_000);
        assert!(!small.is_empty() && bytes_of(&small) <= 10_000);
        // The same samples as the full track up to the stop (the last may be shorter: it would have grown after it).
        assert_eq!(small[..small.len() - 1], out[..small.len() - 1]);
        assert!(layout(&cues, None, 0).is_empty());
    }

    #[test]
    fn cues_that_never_end_stay_quick() {
        // Every cue runs to hour 999 and they start a millisecond apart: each window adds one to the screen.
        let cues: Vec<Cue> = (0..200_000u64).map(|i| cue(i, 999 * 3_600_000, &format!("line {i}"))).collect();
        let started = std::time::Instant::now();
        let out = layout(&cues, None, usize::MAX);
        assert!(started.elapsed().as_secs() < 10, "took {:?}", started.elapsed());
        assert_eq!(out.len(), MAX_SAMPLES);
        // The newest cues stay on screen, the oldest give way.
        let last = &out[out.len() - 1];
        assert_eq!(last.text.lines().count(), MAX_ACTIVE);
        assert!(!last.text.lines().any(|l| l == "line 0"));
    }

    #[test]
    fn numeric_references_decode_and_unknown_ones_stay() {
        assert_eq!(decode_refs("a&#233;b&#x41;c&bogus;d&e"), "aébAc&bogus;d&e");
        assert_eq!(decode_refs("&#0;"), "&#0;");
    }
}
