//! Writing tracks read by `demux.rs` into a new MP4 or Matroska/WebM file, without re-encoding: what `ffmpeg -c copy`
//! does for these containers. Samples are copied from their source files in presentation order across tracks (so the
//! output interleaves), through a window of a few megabytes per source.

use super::media::{self, Codec, Table, TrackInfo, MOVIE_SCALE};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

type Res<T> = Result<T, String>;

const WINDOW: usize = 4 << 20;

/// The output file and where the next byte goes.
struct Out {
    w: BufWriter<File>,
    pos: u64,
}

impl Out {
    fn create(p: &Path) -> Res<Out> {
        Ok(Out { w: BufWriter::with_capacity(1 << 20, File::create(p).map_err(|e| format!("{}: {e}", p.display()))?), pos: 0 })
    }
    fn put(&mut self, b: &[u8]) -> Res<u64> {
        self.w.write_all(b).map_err(|e| e.to_string())?;
        let at = self.pos;
        self.pos += b.len() as u64;
        Ok(at)
    }
    fn into_file(mut self) -> Res<File> {
        self.w.flush().map_err(|e| e.to_string())?;
        self.w.into_inner().map_err(|e| e.to_string())
    }
}

/// A source file read through a window, for samples that come mostly in order.
struct Src {
    f: File,
    len: u64,
    start: u64,
    buf: Vec<u8>,
}

impl Src {
    fn open(p: &Path) -> Res<Src> {
        let f = File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let len = f.metadata().map_err(|e| e.to_string())?.len();
        Ok(Src { f, len, start: 0, buf: Vec::new() })
    }
    fn get(&mut self, pos: u64, size: u32) -> Res<&[u8]> {
        let end = pos + size as u64;
        if pos < self.start || end > self.start + self.buf.len() as u64 {
            let n = (size as usize).max(WINDOW).min((self.len - pos.min(self.len)) as usize);
            if n < size as usize {
                return Err("a sample runs past the end of its file".into());
            }
            self.buf.resize(n, 0);
            self.f.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
            self.f.read_exact(&mut self.buf).map_err(|e| e.to_string())?;
            self.start = pos;
        }
        let a = (pos - self.start) as usize;
        Ok(&self.buf[a..a + size as usize])
    }
}

/// Samples of all tracks in the order they go into the file: (track, sample) by time.
fn order(tracks: &[(PathBuf, TrackInfo)], start_of: impl Fn(&TrackInfo) -> i64) -> Vec<(usize, usize)> {
    let mut all: Vec<(f64, usize, usize)> = Vec::new();
    for (ti, (_, t)) in tracks.iter().enumerate() {
        let ts = t.timescale as f64;
        let s0 = start_of(t);
        for (si, s) in t.samples.iter().enumerate() {
            all.push(((s.dts - s0 + t.delay) as f64 / ts, ti, si));
        }
    }
    all.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    all.into_iter().map(|(_, t, s)| (t, s)).collect()
}

fn sources(tracks: &[(PathBuf, TrackInfo)]) -> Res<(Vec<Src>, Vec<usize>)> {
    let mut paths: Vec<&PathBuf> = Vec::new();
    let mut src_of = Vec::new();
    for (p, _) in tracks {
        let i = match paths.iter().position(|q| *q == p) {
            Some(i) => i,
            None => {
                paths.push(p);
                paths.len() - 1
            }
        };
        src_of.push(i);
    }
    Ok((paths.iter().map(|p| Src::open(p)).collect::<Res<Vec<_>>>()?, src_of))
}

/// Writes `tracks` (each with the file its samples are in) into `out`: MP4 for .mp4/.m4a/.m4v/.mov, Matroska for
/// .mkv/.mka, WebM for .webm.
pub fn write(tracks: &[(PathBuf, TrackInfo)], out: &Path) -> Res<()> {
    write_with(tracks, out, &Extras::default())
}

/// One subtitle track to add: its language as the site names it (`en`, `pt-BR`, `eng`), the name players show, and
/// its cues.
#[derive(Debug, Clone, Default)]
pub struct SubTrack {
    pub lang: String,
    pub name: String,
    pub cues: Vec<crate::subtitle_cues::Cue>,
}

/// What a Matroska or WebM file carries besides its tracks, as ffmpeg writes yt-dlp's metadata: the segment title,
/// global tags (`ARTIST`, `DATE`, `PURL` ...), chapters, a cover (an attachment named `cover.jpg`/`cover.png`, which
/// players show as the file's picture; WebM has no attachments) and subtitle tracks (`S_TEXT/UTF8`, in WebM
/// `D_WEBVTT/SUBTITLES`). An MP4 gets the same through `mp4_tags`; `write_with` leaves it out there.
#[derive(Debug, Clone, Default)]
pub struct Extras {
    pub title: String,
    /// (name, value): Matroska tag names, upper case.
    pub tags: Vec<(String, String)>,
    /// (start in milliseconds, title), sorted.
    pub chapters: Vec<(u64, String)>,
    pub cover: Vec<u8>,
    pub subs: Vec<SubTrack>,
    /// Other attached files (Matroska only; WebM has no attachments).
    pub attachments: Vec<Attachment>,
}

/// A file attached to a Matroska file: `info.json` for yt-dlp's `--embed-info-json`.
#[derive(Debug, Clone, Default)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

/// [`write`] with tags, chapters, a cover and subtitles in a Matroska or WebM file.
pub fn write_with(tracks: &[(PathBuf, TrackInfo)], out: &Path, extras: &Extras) -> Res<()> {
    if tracks.iter().all(|(_, t)| t.samples.is_empty()) {
        return Err("nothing to write: no samples".into());
    }
    let ext = out.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let tmp = out.with_extension(format!("{ext}.mux.tmp"));
    let subs_file = out.with_extension(format!("{ext}.subs.tmp"));
    let r = match ext.as_str() {
        "mp4" | "m4a" | "m4v" | "mov" => write_mp4(tracks, &tmp),
        "mkv" | "mka" | "webm" => with_sub_tracks(tracks, &extras.subs, &subs_file).and_then(|all| write_mkv(&all, &tmp, ext == "webm", extras)),
        e => Err(format!("can't write .{e} (mp4, m4a, mkv, mka or webm)")),
    };
    let _ = std::fs::remove_file(&subs_file);
    match r {
        Ok(()) => std::fs::rename(&tmp, out).map_err(|e| format!("{}: {e}", out.display())),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// The end of the media in seconds: where the last frame of any track stops showing.
fn media_end(tracks: &[(PathBuf, TrackInfo)]) -> f64 {
    tracks
        .iter()
        .filter(|(_, t)| t.codec != Codec::Text)
        .map(|(_, t)| (t.end_comp() - t.start + t.delay) as f64 / t.timescale as f64)
        .fold(0.0, f64::max)
}

/// `tracks` plus one text track per subtitle, its cue texts written one after another into `file`. Cues that start
/// after the media ends are left out and the last ones end with it.
fn with_sub_tracks(tracks: &[(PathBuf, TrackInfo)], subs: &[SubTrack], file: &Path) -> Res<Vec<(PathBuf, TrackInfo)>> {
    let mut all = tracks.to_vec();
    if subs.is_empty() {
        return Ok(all);
    }
    let end_ms = (media_end(tracks) * 1000.0) as u64;
    let mut w = BufWriter::new(File::create(file).map_err(|e| format!("{}: {e}", file.display()))?);
    let mut pos = 0u64;
    for sub in subs {
        let mut t = TrackInfo::new(Codec::Text, 1000);
        t.lang = Some(lang_b(&sub.lang));
        let mut cues: Vec<&crate::subtitle_cues::Cue> = sub.cues.iter().filter(|c| c.start_ms < end_ms && !c.text.trim().is_empty()).collect();
        cues.sort_by_key(|c| c.start_ms);
        for c in cues {
            let end = c.end_ms.min(end_ms).max(c.start_ms + 1);
            w.write_all(c.text.as_bytes()).map_err(|e| e.to_string())?;
            t.samples.push(media::Sample { pos, size: c.text.len() as u32, dts: c.start_ms as i64, cts: 0, dur: (end - c.start_ms) as u32, key: true });
            pos += c.text.len() as u64;
        }
        if !t.samples.is_empty() {
            all.push((file.to_path_buf(), t));
        }
    }
    w.flush().map_err(|e| e.to_string())?;
    Ok(all)
}

/// ISO 639-1 codes and the ISO 639-2 ones they stand for: (639-1, 639-2/T, 639-2/B).
const LANGS: &[(&str, &str, &str)] = &[
    ("af", "afr", "afr"), ("am", "amh", "amh"), ("ar", "ara", "ara"), ("az", "aze", "aze"), ("be", "bel", "bel"),
    ("bg", "bul", "bul"), ("bn", "ben", "ben"), ("bs", "bos", "bos"), ("ca", "cat", "cat"), ("cs", "ces", "cze"),
    ("cy", "cym", "wel"), ("da", "dan", "dan"), ("de", "deu", "ger"), ("el", "ell", "gre"), ("en", "eng", "eng"),
    ("eo", "epo", "epo"), ("es", "spa", "spa"), ("et", "est", "est"), ("eu", "eus", "baq"), ("fa", "fas", "per"),
    ("fi", "fin", "fin"), ("fil", "fil", "fil"), ("fr", "fra", "fre"), ("ga", "gle", "gle"), ("gl", "glg", "glg"),
    ("gu", "guj", "guj"), ("he", "heb", "heb"), ("hi", "hin", "hin"), ("hr", "hrv", "hrv"), ("hu", "hun", "hun"),
    ("hy", "hye", "arm"), ("id", "ind", "ind"), ("is", "isl", "ice"), ("it", "ita", "ita"), ("ja", "jpn", "jpn"),
    ("ka", "kat", "geo"), ("kk", "kaz", "kaz"), ("km", "khm", "khm"), ("kn", "kan", "kan"), ("ko", "kor", "kor"),
    ("ky", "kir", "kir"), ("lo", "lao", "lao"), ("lt", "lit", "lit"), ("lv", "lav", "lav"), ("mk", "mkd", "mac"),
    ("ml", "mal", "mal"), ("mn", "mon", "mon"), ("mr", "mar", "mar"), ("ms", "msa", "may"), ("my", "mya", "bur"),
    ("nb", "nob", "nob"), ("ne", "nep", "nep"), ("nl", "nld", "dut"), ("nn", "nno", "nno"), ("no", "nor", "nor"),
    ("pa", "pan", "pan"), ("pl", "pol", "pol"), ("ps", "pus", "pus"), ("pt", "por", "por"), ("ro", "ron", "rum"),
    ("ru", "rus", "rus"), ("si", "sin", "sin"), ("sk", "slk", "slo"), ("sl", "slv", "slv"), ("sq", "sqi", "alb"),
    ("sr", "srp", "srp"), ("sv", "swe", "swe"), ("sw", "swa", "swa"), ("ta", "tam", "tam"), ("te", "tel", "tel"),
    ("th", "tha", "tha"), ("tl", "tgl", "tgl"), ("tr", "tur", "tur"), ("uk", "ukr", "ukr"), ("ur", "urd", "urd"),
    ("uz", "uzb", "uzb"), ("vi", "vie", "vie"), ("yue", "yue", "yue"), ("zh", "zho", "chi"), ("zu", "zul", "zul"),
];

fn lang_row(lang: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    let base = lang.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    LANGS.iter().find(|(a, t, b)| *a == base || *t == base || *b == base)
}

/// A site's language code (`en`, `en-US`, `pt-BR`, `deu`) as ISO 639-2/T (`eng`, `deu`), `und` when unknown: what
/// an MP4 holds.
pub fn lang_t(lang: &str) -> String {
    lang_row(lang).map(|r| r.1).unwrap_or("und").to_string()
}

/// The same as ISO 639-2/B (`ger`, `fre`), what Matroska's `Language` holds.
pub fn lang_b(lang: &str) -> String {
    lang_row(lang).map(|r| r.2).unwrap_or("und").to_string()
}

/// Presentation time of a sample in seconds.
fn pts_secs(t: &TrackInfo, s: &media::Sample) -> f64 {
    (s.dts + s.cts as i64 - t.start + t.delay) as f64 / t.timescale as f64
}

/// Sorts time ranges and joins the ones that overlap or touch.
fn merge_ranges(mut r: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    r.retain(|(a, b)| b > a);
    r.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (a, b) in r {
        match out.last_mut() {
            Some(l) if a <= l.1 => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// Takes the time ranges `ranges` (seconds of presentation) out of every track and moves what follows earlier, as
/// `ffmpeg -c copy` cutting and joining does, so nothing is re-encoded. With a video track each end of a range moves
/// to the nearest keyframe, since a frame can only go together with the frames that depend on it; a range reaching
/// within half a second of the end runs to the end. Audio frames go when their middle falls inside a range. Returns
/// the ranges taken out, sorted, in the input's time (empty when nothing changed).
pub fn cut(tracks: &mut [(PathBuf, TrackInfo)], ranges: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let end = media_end(tracks);
    let mut r = merge_ranges(ranges.iter().map(|(a, b)| (a.max(0.0), if *b >= end - 0.5 { end + 1.0 } else { *b })).collect());
    if let Some((_, v)) = tracks.iter().find(|(_, t)| t.is_video()) {
        let mut keys: Vec<f64> = v.samples.iter().filter(|s| s.key).map(|s| pts_secs(v, s)).collect();
        keys.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let snap = |x: f64| -> f64 {
            if x > end {
                return x;
            }
            keys.iter().cloned().min_by(|a, b| (a - x).abs().partial_cmp(&(b - x).abs()).unwrap_or(std::cmp::Ordering::Equal)).unwrap_or(x)
        };
        r = merge_ranges(r.into_iter().map(|(a, b)| (if a <= 0.0 { f64::NEG_INFINITY } else { snap(a) }, snap(b))).collect());
    }
    if r.is_empty() {
        return r;
    }
    let inside = |x: f64| r.iter().any(|(a, b)| x >= *a && x < *b);
    for (_, t) in tracks.iter_mut() {
        let n = t.samples.len();
        let mut removed: i64 = 0;
        let mut kept = Vec::with_capacity(n);
        for (i, s) in t.samples.iter().enumerate() {
            let p = pts_secs(t, s);
            let at = if t.is_video() { p } else { p + s.dur as f64 / t.timescale as f64 / 2.0 };
            if inside(at) {
                removed += s.dur as i64;
                if i + 1 == n {
                    t.end_trim = 0;
                }
                continue;
            }
            let mut s = *s;
            s.dts -= removed;
            kept.push(s);
        }
        if !t.is_video() && kept.first().map(|s| s.pos) != t.samples.first().map(|s| s.pos) {
            // The priming the edit skipped went with the first frames.
            t.start = 0;
        }
        t.samples = kept;
    }
    r.into_iter().map(|(a, b)| (a.max(0.0), b.min(end))).filter(|(a, b)| b > a).collect()
}

/// Where time `t` (seconds) of the input lands after [`cut`] took out `removed`: None inside a removed range.
pub fn after_cut(removed: &[(f64, f64)], t: f64) -> Option<f64> {
    let mut shift = 0.0;
    for (a, b) in removed {
        if t >= *a && t < *b {
            return None;
        }
        if t >= *b {
            shift += b - a;
        }
    }
    Some(t - shift)
}

/// Seconds at which each track's first shown frame appears, relative to the earliest of them.
fn offsets(tracks: &[(PathBuf, TrackInfo)]) -> Vec<f64> {
    let firsts: Vec<f64> = tracks.iter().map(|(_, t)| t.first_shown_secs()).collect();
    // Subtitles keep their own times: their first cue doesn't move the picture and sound.
    let min = firsts
        .iter()
        .zip(tracks)
        .filter(|(_, (_, t))| t.codec != Codec::Text)
        .map(|(f, _)| *f)
        .fold(f64::INFINITY, f64::min);
    let min = if min.is_finite() { min } else { 0.0 };
    firsts.iter().map(|f| f - min).collect()
}

fn write_mp4(tracks: &[(PathBuf, TrackInfo)], tmp: &Path) -> Res<()> {
    for (_, t) in tracks {
        if !t.codec.in_mp4() {
            return Err(format!("{} can't go in an MP4 (use .mkv or .webm)", t.codec.name()));
        }
    }
    let entries: Vec<Vec<u8>> = tracks.iter().map(|(_, t)| media::sample_entry(t)).collect::<Res<_>>()?;
    let (mut srcs, src_of) = sources(tracks)?;
    let mut o = Out::create(tmp)?;
    o.put(&media::ftyp())?;
    let mdat_at = o.put(&[0, 0, 0, 1, b'm', b'd', b'a', b't', 0, 0, 0, 0, 0, 0, 0, 0])?;
    let mut tables: Vec<Table> = tracks.iter().map(|_| Table::default()).collect();
    let mut durs: Vec<Vec<u32>> = tracks.iter().map(|_| Vec::new()).collect();
    let dts0: Vec<i64> = tracks.iter().map(|(_, t)| t.samples.first().map(|s| s.dts).unwrap_or(0)).collect();
    for (ti, si) in order(tracks, |t| t.start) {
        let s = tracks[ti].1.samples[si];
        let data = srcs[src_of[ti]].get(s.pos, s.size)?;
        let at = o.put(data)?;
        let t = &mut tables[ti];
        if s.key {
            t.sync.push(t.sizes.len() as u32 + 1);
        }
        t.offsets.push(at);
        t.sizes.push(s.size);
        t.dts.push((s.dts - dts0[ti]).max(0) as u64);
        t.cts.push(s.cts as i64);
        durs[ti].push(s.dur);
    }
    let mdat_end = o.pos;
    let offs = offsets(tracks);
    let mut traks = Vec::new();
    let mut movie_dur = 0u64;
    for (ti, (_, t)) in tracks.iter().enumerate() {
        let tab = &tables[ti];
        let media_dur: u64 = durs[ti].iter().map(|d| *d as u64).sum();
        let comp_min = tab.dts.iter().zip(&tab.cts).map(|(d, c)| *d as i64 + c).min().unwrap_or(0);
        let end = tab.dts.iter().zip(&tab.cts).zip(&durs[ti]).map(|((d, c), u)| *d as i64 + c + *u as i64).max().unwrap_or(0);
        let shown_start = comp_min.max(t.start - dts0[ti]).max(0);
        let shown = (end - shown_start - t.end_trim).max(0) as u64;
        let delay = (offs[ti] * MOVIE_SCALE as f64).round() as u64;
        let video = t.is_video();
        let head = if video { media::fullbox(b"vmhd", 0, 1, &[0u8; 8]) } else { media::fullbox(b"smhd", 0, 0, &[0u8; 4]) };
        let stbl = media::stbl(tab, &durs[ti], entries[ti].clone(), video);
        traks.push(media::trak(
            ti as u32 + 1,
            t.timescale,
            media_dur,
            shown,
            delay,
            shown_start as u64,
            if video { b"vide" } else { b"soun" },
            head,
            stbl,
            video.then_some((t.width, t.height)),
            t.lang.as_deref(),
        ));
        movie_dur = movie_dur.max(delay + media::to_movie(shown, t.timescale));
    }
    o.put(&media::moov(traks, movie_dur, tracks.len() as u32 + 1))?;
    let mut f = o.into_file()?;
    f.seek(SeekFrom::Start(mdat_at + 8)).map_err(|e| e.to_string())?;
    f.write_all(&(mdat_end - mdat_at).to_be_bytes()).map_err(|e| e.to_string())?;
    f.sync_all().ok();
    Ok(())
}

// ---- Matroska ----

fn enc_id(id: u32) -> Vec<u8> {
    let b = id.to_be_bytes();
    let skip = b.iter().take_while(|x| **x == 0).count();
    b[skip..].to_vec()
}

fn enc_size(n: u64) -> Vec<u8> {
    for len in 1..=8usize {
        if n < (1u64 << (7 * len)) - 1 {
            let mut v = n.to_be_bytes()[8 - len..].to_vec();
            v[0] |= 1 << (8 - len);
            return v;
        }
    }
    let mut v = n.to_be_bytes().to_vec();
    v[0] = 0x01;
    v
}

fn el(id: u32, body: &[u8]) -> Vec<u8> {
    let mut v = enc_id(id);
    v.extend(enc_size(body.len() as u64));
    v.extend_from_slice(body);
    v
}

fn el_uint(id: u32, n: u64) -> Vec<u8> {
    let b = n.to_be_bytes();
    let skip = b.iter().take_while(|x| **x == 0).count().min(7);
    el(id, &b[skip..])
}

fn el_float(id: u32, f: f64) -> Vec<u8> {
    el(id, &f.to_be_bytes())
}

fn codec_id(c: Codec) -> &'static str {
    match c {
        Codec::H264 => "V_MPEG4/ISO/AVC",
        Codec::Hevc => "V_MPEGH/ISO/HEVC",
        Codec::Av1 => "V_AV1",
        Codec::Vp8 => "V_VP8",
        Codec::Vp9 => "V_VP9",
        Codec::Aac => "A_AAC",
        Codec::Mp3 => "A_MPEG/L3",
        Codec::Opus => "A_OPUS",
        Codec::Vorbis => "A_VORBIS",
        Codec::Flac => "A_FLAC",
        Codec::Ac3 => "A_AC3",
        Codec::Eac3 => "A_EAC3",
        Codec::Alac => "A_ALAC",
        Codec::Text => "S_TEXT/UTF8",
    }
}

fn track_entry(n: u64, t: &TrackInfo, webm: bool, name: Option<&str>) -> Res<Vec<u8>> {
    let mut b = el_uint(0xD7, n);
    b.extend(el_uint(0x73C5, 0x6478_0000_0000 + n));
    b.extend(el_uint(0x83, if t.is_video() { 1 } else if t.codec == Codec::Text { 0x11 } else { 2 }));
    b.extend(el_uint(0x9C, 0));
    if t.codec == Codec::Text {
        // Shown only when picked, as yt-dlp's embedded subtitles are.
        b.extend(el_uint(0x88, 0));
    }
    if let Some(l) = &t.lang {
        b.extend(el(0x22B59C, l.as_bytes()));
    }
    if let Some(nm) = name.filter(|n| !n.is_empty()) {
        b.extend(el(0x536E, nm.as_bytes()));
    }
    let id = if t.codec == Codec::Text && webm { "D_WEBVTT/SUBTITLES" } else { codec_id(t.codec) };
    b.extend(el(0x86, id.as_bytes()));
    let private = match t.codec {
        Codec::H264 | Codec::Hevc | Codec::Av1 | Codec::Aac | Codec::Vorbis | Codec::Alac => t.config.clone(),
        Codec::Opus => media::dops_to_opus_head(&t.config)?,
        Codec::Flac => [&b"fLaC"[..], &t.config].concat(),
        _ => Vec::new(),
    };
    if !private.is_empty() {
        b.extend(el(0x63A2, &private));
    }
    if !t.is_video() && t.start > 0 {
        b.extend(el_uint(0x56AA, (t.start as u128 * 1_000_000_000 / t.timescale as u128) as u64));
    }
    if t.codec == Codec::Opus {
        b.extend(el_uint(0x56BB, 80_000_000));
    }
    if t.is_video() {
        b.extend(el(0xE0, &[el_uint(0xB0, t.width as u64), el_uint(0xBA, t.height as u64)].concat()));
    } else if t.codec != Codec::Text {
        b.extend(el(0xE1, &[el_float(0xB5, t.rate as f64), el_uint(0x9F, t.channels.max(1) as u64)].concat()));
    }
    Ok(el(0xAE, &b))
}

const RESERVED: usize = 192;

fn write_mkv(tracks: &[(PathBuf, TrackInfo)], tmp: &Path, webm: bool, extras: &Extras) -> Res<()> {
    if webm {
        if let Some((_, t)) = tracks.iter().find(|(_, t)| !t.codec.in_webm()) {
            return Err(format!("{} can't go in a WebM (use .mkv)", t.codec.name()));
        }
    }
    let first_text = tracks.iter().position(|(_, t)| t.codec == Codec::Text).unwrap_or(tracks.len());
    let entries: Vec<u8> = tracks
        .iter()
        .enumerate()
        .map(|(i, (_, t))| {
            let name = if i >= first_text { extras.subs.get(i - first_text).map(|s| s.name.as_str()) } else { None };
            track_entry(i as u64 + 1, t, webm, name)
        })
        .collect::<Res<Vec<_>>>()?
        .concat();
    let (mut srcs, src_of) = sources(tracks)?;
    let mut o = Out::create(tmp)?;
    let doc = if webm { "webm" } else { "matroska" };
    let header = [el_uint(0x4286, 1), el_uint(0x42F7, 1), el_uint(0x42F2, 4), el_uint(0x42F3, 8), el(0x4282, doc.as_bytes()), el_uint(0x4287, 4), el_uint(0x4285, 2)].concat();
    o.put(&el(0x1A45DFA3, &header))?;
    let seg_size_at = o.put(&[0x18, 0x53, 0x80, 0x67, 0x01, 0, 0, 0, 0, 0, 0, 0])? + 4;
    let seg = seg_size_at + 8;
    let seek_at = o.put(&vec![0u8; RESERVED])?;
    let mut info_body = [el_uint(0x2AD7B1, 1_000_000), el(0x4D80, b"dx"), el(0x5741, b"dx")].concat();
    if !extras.title.trim().is_empty() {
        info_body.extend(el(0x7BA9, extras.title.as_bytes()));
    }
    info_body.extend(el_float(0x4489, 0.0));
    let info_at = o.put(&el(0x1549A966, &info_body))?;
    // The Duration float is the last 8 bytes of Info.
    let duration_at = info_at + el(0x1549A966, &info_body).len() as u64 - 8;
    let tracks_at = o.put(&el(0x1654AE6B, &entries))?;
    let end_ms = (media_end(tracks) * 1000.0).round() as u64;
    let mut chapters: Vec<&(u64, String)> = extras.chapters.iter().filter(|(s, _)| *s < end_ms.max(1)).collect();
    chapters.sort_by_key(|c| c.0);
    let chapters_at = if chapters.is_empty() {
        None
    } else {
        let mut atoms = Vec::new();
        for (i, (start, title)) in chapters.iter().enumerate() {
            let stop = chapters.get(i + 1).map(|c| c.0).unwrap_or(end_ms).max(*start);
            let display = el(0x80, &[el(0x85, title.as_bytes()), el(0x437C, b"eng")].concat());
            let atom = [el_uint(0x73C4, i as u64 + 1), el_uint(0x91, start * 1_000_000), el_uint(0x92, stop * 1_000_000), display].concat();
            atoms.extend(el(0xB6, &atom));
        }
        let edition = [el_uint(0x45BC, 1), el_uint(0x45DB, 1), atoms].concat();
        Some(o.put(&el(0x1043A770, &el(0x45B9, &edition)))?)
    };
    let simple: Vec<u8> = extras
        .tags
        .iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| el(0x67C8, &[el(0x45A3, k.as_bytes()), el(0x4487, v.as_bytes())].concat()))
        .collect::<Vec<_>>()
        .concat();
    let tags_at = if simple.is_empty() {
        None
    } else {
        let tag = [el(0x63C0, &el_uint(0x68CA, 50)), simple].concat();
        Some(o.put(&el(0x1254C367, &el(0x7373, &tag)))?)
    };
    let cover_kind = if extras.cover.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("cover.jpg", "image/jpeg"))
    } else if extras.cover.starts_with(b"\x89PNG") {
        Some(("cover.png", "image/png"))
    } else {
        None
    };
    // The cover first (players show the first image attachment), then any other files (`--embed-info-json`).
    let mut files: Vec<Vec<u8>> = Vec::new();
    if let Some((name, mime)) = cover_kind {
        files.push([el(0x466E, name.as_bytes()), el(0x4660, mime.as_bytes()), el(0x465C, &extras.cover), el_uint(0x46AE, 1)].concat());
    }
    for (i, a) in extras.attachments.iter().enumerate() {
        files.push([el(0x466E, a.name.as_bytes()), el(0x4660, a.mime.as_bytes()), el(0x465C, &a.data), el_uint(0x46AE, 2 + i as u64)].concat());
    }
    let attachments_at = if files.is_empty() || webm {
        None
    } else {
        let all: Vec<u8> = files.iter().flat_map(|f| el(0x61A7, f)).collect();
        Some(o.put(&el(0x1941A469, &all))?)
    };

    // Block times in milliseconds. Audio keeps its codec delay in the stream (CodecDelay says to drop it), video
    // starts where its edit says; anything before zero moves every track later together.
    let offs = offsets(tracks);
    let is_text: Vec<bool> = tracks.iter().map(|(_, t)| t.codec == Codec::Text).collect();
    let start_adj = |t: &TrackInfo| if t.is_video() { t.start } else { 0 };
    let firsts: Vec<i64> = tracks.iter().map(|(_, t)| t.first_comp().max(t.start)).collect();
    let ms = |ti: usize, comp: i64| -> f64 {
        let t = &tracks[ti].1;
        offs[ti] * 1000.0 + (comp - start_adj(t) - (firsts[ti] - t.start)) as f64 * 1000.0 / t.timescale as f64
    };
    let mut shift = 0.0f64;
    for (ti, (_, t)) in tracks.iter().enumerate() {
        if let Some(s) = t.samples.first() {
            shift = shift.min(ms(ti, t.first_comp().min(s.dts + s.cts as i64)));
        }
    }
    let video_track = tracks.iter().position(|(_, t)| t.is_video());
    let mut cues: Vec<(u64, u64, u64)> = Vec::new(); // (time, track, cluster position)
    let mut cluster: Vec<u8> = Vec::new();
    let mut cluster_tc: i64 = 0;
    let mut cluster_open = false;
    let mut duration_ms = 0f64;
    let flush = |o: &mut Out, cluster: &mut Vec<u8>| -> Res<()> {
        if !cluster.is_empty() {
            let mut v = enc_id(0x1F43B675);
            v.extend(enc_size(cluster.len() as u64));
            o.put(&v)?;
            o.put(cluster)?;
            cluster.clear();
        }
        Ok(())
    };
    for (ti, si) in order(tracks, start_adj) {
        let t = &tracks[ti].1;
        let s = t.samples[si];
        let at_ms = ms(ti, s.dts + s.cts as i64) - shift;
        let tc = at_ms.round() as i64;
        duration_ms = duration_ms.max(at_ms + s.dur as f64 * 1000.0 / t.timescale as f64);
        let is_video = Some(ti) == video_track;
        let age = tc - cluster_tc;
        let new_cluster = !cluster_open
            || ((is_video || video_track.is_none()) && s.key && age >= 1000)
            || age > 5000
            || !(-32768..=32767).contains(&age);
        if new_cluster {
            flush(&mut o, &mut cluster)?;
            cluster_tc = tc;
            cluster_open = true;
            cluster.extend(el_uint(0xE7, tc.max(0) as u64));
            if is_video && s.key || video_track.is_none() {
                cues.push((tc.max(0) as u64, ti as u64 + 1, o.pos - seg));
            }
        }
        let data = srcs[src_of[ti]].get(s.pos, s.size)?;
        let rel = (tc - cluster_tc) as i16;
        let mut body = enc_size(ti as u64 + 1);
        body.extend_from_slice(&rel.to_be_bytes());
        if is_text[ti] {
            // A cue: a BlockGroup with how long it shows.
            let mut blk = body;
            blk.push(0);
            blk.extend_from_slice(data);
            cluster.extend(el(0xA0, &[el(0xA1, &blk), el_uint(0x9B, s.dur as u64)].concat()));
            continue;
        }
        if t.end_trim > 0 && si + 1 == t.samples.len() {
            // The last frame with its padding to drop: a BlockGroup with DiscardPadding.
            let mut blk = body;
            blk.push(0);
            blk.extend_from_slice(data);
            let ns = (t.end_trim as i128 * 1_000_000_000 / t.timescale as i128) as i64;
            cluster.extend(el(0xA0, &[el(0xA1, &blk), el(0x75A2, &ns.to_be_bytes())].concat()));
            continue;
        }
        body.push(if s.key { 0x80 } else { 0 });
        cluster.extend(enc_id(0xA3));
        cluster.extend(enc_size((body.len() + data.len()) as u64));
        cluster.extend(body);
        cluster.extend_from_slice(data);
    }
    flush(&mut o, &mut cluster)?;
    let mut cue_body = Vec::new();
    for (time, track, at) in &cues {
        let tp = el(0xB7, &[el_uint(0xF7, *track), el_uint(0xF1, *at)].concat());
        cue_body.extend(el(0xBB, &[el_uint(0xB3, *time), tp].concat()));
    }
    let cues_at = if cue_body.is_empty() { None } else { Some(o.put(&el(0x1C53BB6B, &cue_body))?) };
    let end = o.pos;
    let mut f = o.into_file()?;
    // SeekHead into the reserved space, the rest of it a Void.
    let seek = |id: u32, at: u64| el(0x4DBB, &[el(0x53AB, &enc_id(id)), el_uint(0x53AC, at - seg)].concat());
    let mut sh = [seek(0x1549A966, info_at), seek(0x1654AE6B, tracks_at)].concat();
    for (id, at) in [(0x1C53BB6B, cues_at), (0x1043A770, chapters_at), (0x1254C367, tags_at), (0x1941A469, attachments_at)] {
        if let Some(a) = at {
            sh.extend(seek(id, a));
        }
    }
    let mut sh = el(0x114D9B74, &sh);
    let rest = RESERVED - sh.len();
    // The rest is a Void element: its id, a 2-byte size and zeros.
    let void = (rest - 3) as u16;
    sh.extend_from_slice(&[0xEC, 0x40 | (void >> 8) as u8, void as u8]);
    sh.resize(RESERVED, 0);
    let patch = |f: &mut File, at: u64, b: &[u8]| -> Res<()> {
        f.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
        f.write_all(b).map_err(|e| e.to_string())
    };
    patch(&mut f, seek_at, &sh)?;
    patch(&mut f, duration_at, &duration_ms.to_be_bytes())?;
    let mut size = (end - seg).to_be_bytes();
    size[0] = 0x01;
    patch(&mut f, seg_size_at, &size)?;
    f.sync_all().ok();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A track of `n` frames of `dur` ticks at `timescale`, a keyframe every `gop` frames (every frame when 0).
    fn track(codec: Codec, timescale: u32, n: usize, dur: u32, gop: usize) -> TrackInfo {
        let mut t = TrackInfo::new(codec, timescale);
        t.samples = (0..n)
            .map(|i| media::Sample { pos: i as u64 * 10, size: 10, dts: i as i64 * dur as i64, cts: 0, dur, key: gop == 0 || i % gop == 0 })
            .collect();
        t
    }

    #[test]
    fn cut_snaps_to_keyframes_and_closes_the_gap() {
        // 20 s of 25 fps video with a keyframe every 2 s, and 20 s of 1024-sample AAC frames at 48 kHz.
        let v = track(Codec::H264, 25, 500, 1, 50);
        let a = track(Codec::Aac, 48_000, 937, 1024, 0);
        let mut tracks = vec![(PathBuf::from("v"), v), (PathBuf::from("a"), a)];
        // 4.9 s is nearer the keyframe at 4 s, 9.2 s nearer the one at 10 s.
        assert_eq!(cut(&mut tracks, &[(4.9, 9.2)]), vec![(4.0, 10.0)]);
        let v = &tracks[0].1;
        assert_eq!(v.samples.len(), 350);
        // Decode times run on without a gap, and the frame after the cut is a keyframe.
        assert!(v.samples.windows(2).all(|w| w[1].dts == w[0].dts + 1));
        assert!(v.samples[100].key);
        let a = &tracks[1].1;
        assert!(a.samples.windows(2).all(|w| w[1].dts == w[0].dts + 1024));
        assert!((281..=282).contains(&(937 - a.samples.len())), "{}", a.samples.len());

        // A range from 0 starts at 0; one reaching within half a second of the end runs to it.
        let mut t2 = vec![(PathBuf::from("v"), track(Codec::H264, 25, 500, 1, 50))];
        assert_eq!(cut(&mut t2, &[(0.0, 1.1), (19.7, 20.0)]), vec![(0.0, 2.0), (18.0, 20.0)]);
        assert_eq!(t2[0].1.samples.len(), 400);
        // Nothing asked: nothing changes.
        assert!(cut(&mut t2, &[]).is_empty());
    }

    #[test]
    fn times_after_a_cut() {
        let r = [(10.0, 20.0), (30.0, 35.0)];
        assert_eq!(after_cut(&r, 5.0), Some(5.0));
        assert_eq!(after_cut(&r, 15.0), None);
        assert_eq!(after_cut(&r, 25.0), Some(15.0));
        assert_eq!(after_cut(&r, 40.0), Some(25.0));
    }

    #[test]
    fn languages() {
        assert_eq!(lang_t("en"), "eng");
        assert_eq!(lang_t("de-DE"), "deu");
        assert_eq!(lang_b("de"), "ger");
        assert_eq!(lang_b("pt-BR"), "por");
        assert_eq!(lang_b("zh-Hans"), "chi");
        assert_eq!(lang_t("xx"), "und");
    }
}
