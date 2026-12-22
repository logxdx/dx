//! Audio extraction and conversion: yt-dlp's `-x`, `--audio-format` and `--audio-quality`, without ffmpeg.
//!
//! The audio track is read with dx's own demuxer. When the wanted codec is the one already there (always with
//! `best`), its frames are copied into that codec's own file (M4A, MP3, Ogg Opus, Ogg Vorbis, FLAC, raw AC-3).
//! Otherwise it is decoded (symphonia; Opus with rusty-opus) and encoded in Rust: MP3 (sori-mp3), AAC
//! (ferrite-aac), Opus (rusty-opus), Vorbis (vorbis-enc), FLAC (flacenc), ALAC (alac-encoder) or WAV. Encoder
//! priming and the source's own priming and padding (edit lists, CodecDelay, pre-skip, DiscardPadding) are cut or
//! signalled, so the result is as long as the source to the sample.
//!
//! The choice of format, extension and quality follows yt-dlp's `FFmpegExtractAudioPP`.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::demux;
use super::media::{self, Codec, Sample, TrackInfo};
use super::ogg::{self, OggWriter};
use super::remux;

type Res<T> = Result<T, String>;

/// The names `--audio-format` takes (yt-dlp's list).
pub const FORMATS: &[&str] = &["best", "aac", "alac", "flac", "m4a", "mp3", "opus", "vorbis", "wav"];
/// Files `best` leaves alone (yt-dlp's `COMMON_AUDIO_EXTS`).
const COMMON_AUDIO: &[&str] = &["aiff", "alac", "flac", "m4a", "mka", "mp3", "ogg", "opus", "wav", "wma"];
/// Samples ferrite-aac's encoder delays its output by (its flush adds this many samples of delay frames).
const AAC_DELAY: i64 = 1600;
/// rusty-opus's lookahead at 48 kHz: the CELT overlap, 2.5 ms (it has no extra delay compensation, unlike libopus's
/// 312). Measured: with 120 the decoded output lines up with the input to the sample.
const OPUS_DELAY: usize = 120;

/// What goes into the file's tags. Empty fields are left out.
#[derive(Debug, Default, Clone)]
pub struct Tags {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// `YYYYMMDD` (yt-dlp's upload_date) or `YYYY-MM-DD`.
    pub date: String,
    pub description: String,
    /// The page the audio came from.
    pub url: String,
    pub track: u32,
    pub track_total: u32,
    /// JPEG or PNG bytes (anything else is left out).
    pub cover: Vec<u8>,
    /// (start in milliseconds, title), sorted. MP4/M4A chapters, Matroska Chapters, `CHAPTERnnn` comments in Ogg.
    pub chapters: Vec<(u64, String)>,
    /// Subtitle tracks, for a video (MP4, Matroska, WebM); left out of audio files.
    pub subs: Vec<remux::SubTrack>,
    /// Files attached to a Matroska file (`info.json` for `--embed-info-json`); other containers leave them out.
    pub attachments: Vec<remux::Attachment>,
}

impl Tags {
    fn date_iso(&self) -> String {
        let d = self.date.trim();
        if d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()) {
            format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..])
        } else {
            d.to_string()
        }
    }
    /// Vorbis-comment fields (Opus, Vorbis, FLAC), as ffmpeg writes yt-dlp's metadata.
    fn comments(&self) -> Vec<(String, String)> {
        let mut v = Vec::new();
        let mut put = |k: &str, x: String| {
            if !x.trim().is_empty() {
                v.push((k.to_string(), x));
            }
        };
        put("TITLE", self.title.clone());
        put("ARTIST", self.artist.clone());
        put("ALBUM", self.album.clone());
        put("DATE", self.date_iso());
        put("DESCRIPTION", self.description.clone());
        put("PURL", self.url.clone());
        if self.track > 0 {
            put("TRACKNUMBER", self.track.to_string());
        }
        if self.track_total > 0 && self.track > 0 {
            put("TRACKTOTAL", self.track_total.to_string());
        }
        for (i, (start, title)) in self.chapters.iter().enumerate() {
            let (h, m, sec, ms) = (start / 3_600_000, start / 60_000 % 60, start / 1000 % 60, start % 1000);
            put(&format!("CHAPTER{:03}", i + 1), format!("{h:02}:{m:02}:{sec:02}.{ms:03}"));
            put(&format!("CHAPTER{:03}NAME", i + 1), if title.is_empty() { format!("Chapter {}", i + 1) } else { title.clone() });
        }
        if let Some(p) = picture_block(&self.cover) {
            put("METADATA_BLOCK_PICTURE", base64(&p));
        }
        v
    }
    /// The same, as Matroska tags (ffmpeg's names for yt-dlp's metadata).
    fn matroska(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = Vec::new();
        let mut put = |k: &str, x: String| {
            if !x.trim().is_empty() {
                v.push((k.to_string(), x));
            }
        };
        put("ARTIST", self.artist.clone());
        put("ALBUM", self.album.clone());
        put("DATE", self.date_iso());
        put("DESCRIPTION", self.description.clone());
        put("PURL", self.url.clone());
        put("COMMENT", self.url.clone());
        if self.track > 0 {
            put("TRACK", self.track.to_string());
        }
        v
    }
}

/// Takes the time ranges `ranges` (seconds) out of the MP4, M4A, Matroska or WebM file at `path` without
/// re-encoding (`remux::cut`: the ends move to the nearest keyframes). Returns the ranges taken out, in the file's
/// old time; empty when nothing changed.
pub fn cut_file(path: &Path, ranges: &[(f64, f64)]) -> Res<Vec<(f64, f64)>> {
    let ext = ext_of(path);
    if !matches!(ext.as_str(), "mp4" | "m4a" | "m4v" | "mov" | "mkv" | "mka" | "webm") {
        return Err(format!("parts can't be cut out of .{ext} files"));
    }
    let mut tracks: Vec<(PathBuf, TrackInfo)> = demux::read(path)?.into_iter().map(|t| (path.to_path_buf(), t)).collect();
    let removed = remux::cut(&mut tracks, ranges);
    if removed.is_empty() {
        return Ok(removed);
    }
    let tmp = path.with_extension(format!("dx-cut.{ext}"));
    remux::write(&tracks, &tmp)?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(removed)
}

/// Tags, chapters, cover and subtitles into a Matroska or WebM file: its tracks written again with them.
fn tag_mkv(path: &Path, tags: &Tags) -> Res<()> {
    let ext = ext_of(path);
    let tracks: Vec<(PathBuf, TrackInfo)> = demux::read(path)?.into_iter().map(|t| (path.to_path_buf(), t)).collect();
    let extras = remux::Extras {
        title: tags.title.clone(),
        tags: tags.matroska(),
        chapters: tags.chapters.clone(),
        cover: tags.cover.clone(),
        subs: tags.subs.clone(),
        attachments: tags.attachments.clone(),
    };
    let tmp = path.with_extension(format!("dx-tags.{ext}"));
    remux::write_with(&tracks, &tmp, &extras)?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// `--audio-quality`: VBR 0 (best) to 10 (smallest), or a bit rate (`128K`, or a number over 10).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Quality {
    Vbr(f32),
    Kbps(u32),
}

pub fn parse_quality(s: &str) -> Res<Quality> {
    let t = s.trim().to_ascii_lowercase();
    let (num, k) = match t.strip_suffix('k') {
        Some(n) => (n, true),
        None => (t.as_str(), false),
    };
    let v: f32 = num.trim().parse().map_err(|_| format!("--audio-quality takes 0-10 or a bit rate like 128K, got `{s}`"))?;
    if !(v >= 0.0) {
        return Err(format!("--audio-quality takes 0-10 or a bit rate like 128K, got `{s}`"));
    }
    Ok(if k || v > 10.0 { Quality::Kbps(v.round() as u32) } else { Quality::Vbr(v) })
}

/// Checks an `--audio-format` value: `best`, a format, or yt-dlp's `SRC>FORMAT/...` rules.
pub fn check_format(mapping: &str) -> Res<()> {
    for part in mapping.split('/') {
        let target = part.rsplit('>').next().unwrap_or("").trim().to_ascii_lowercase();
        if !FORMATS.contains(&target.as_str()) {
            return Err(format!("--audio-format `{mapping}`: `{target}` is not one of {}", FORMATS.join(", ")));
        }
    }
    Ok(())
}

/// Containers `--remux-video` takes (the ones the stream-copy writer makes).
pub const REMUX_FORMATS: &[&str] = &["mp4", "m4a", "mov", "mkv", "mka", "webm"];

/// Checks a `--remux-video` value: a container, or yt-dlp's `SRC>FMT/...` rules.
pub fn check_remux(mapping: &str) -> Res<()> {
    for part in mapping.split('/') {
        let target = part.rsplit('>').next().unwrap_or("").trim().to_ascii_lowercase();
        if !REMUX_FORMATS.contains(&target.as_str()) {
            return Err(format!("--remux-video `{mapping}`: `{target}` is not one of {}", REMUX_FORMATS.join(", ")));
        }
    }
    Ok(())
}

/// yt-dlp's `--remux-video`: the file's streams copied into the container `mapping` picks for its extension (no
/// re-encoding), the original removed. None when the rule keeps it as it is.
pub fn remux_file(path: &Path, mapping: &str) -> Res<Option<PathBuf>> {
    let ext = ext_of(path);
    let Some(target) = resolve(mapping, &ext) else { return Ok(None) };
    if target == ext {
        return Ok(None);
    }
    let out = path.with_extension(&target);
    let tracks: Vec<(PathBuf, TrackInfo)> = demux::read(path)?.into_iter().map(|t| (path.to_path_buf(), t)).collect();
    remux::write(&tracks, &out)?;
    let _ = std::fs::remove_file(path);
    Ok(Some(out))
}

/// The target for a file with extension `src_ext`: the first rule that applies.
pub fn resolve(mapping: &str, src_ext: &str) -> Option<String> {
    for part in mapping.split('/') {
        match part.split_once('>') {
            Some((from, to)) if from.trim().eq_ignore_ascii_case(src_ext) => return Some(to.trim().to_ascii_lowercase()),
            Some(_) => {}
            None => return Some(part.trim().to_ascii_lowercase()),
        }
    }
    None
}

/// What [`extract`] made.
#[derive(Debug, Clone)]
pub struct Extracted {
    /// The audio file (the input itself when nothing had to change).
    pub path: PathBuf,
    /// The codec in it.
    pub codec: &'static str,
    /// Re-encoded (lossy for a lossy target), as opposed to copied.
    pub encoded: bool,
}

fn copy_ext(c: Codec) -> Option<&'static str> {
    Some(match c {
        // AC-3 and E-AC-3 too: an M4A keeps their edit list (priming) and tags, a raw stream keeps neither.
        Codec::Aac | Codec::Alac | Codec::Ac3 | Codec::Eac3 => "m4a",
        Codec::Mp3 => "mp3",
        Codec::Opus => "opus",
        Codec::Vorbis => "ogg",
        Codec::Flac => "flac",
        _ => return None,
    })
}

fn target_codec(fmt: &str) -> Option<Codec> {
    Some(match fmt {
        "mp3" => Codec::Mp3,
        "aac" | "m4a" => Codec::Aac,
        "opus" => Codec::Opus,
        "vorbis" => Codec::Vorbis,
        "flac" => Codec::Flac,
        "alac" => Codec::Alac,
        _ => return None,
    })
}

fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Turns the media file at `input` into an audio file next to it, as `--audio-format mapping` asks (`best` keeps
/// the codec), at `quality`, with `tags` when given. The input is left in place; the caller removes it (or keeps it
/// with `-k`) when the result is another file.
pub fn extract(input: &Path, mapping: &str, quality: Option<Quality>, tags: Option<&Tags>) -> Res<Extracted> {
    let src_ext = ext_of(input);
    let target = resolve(mapping, &src_ext);
    let nothing_to_do = match &target {
        None => true,
        Some(t) => *t == src_ext || (t == "best" && COMMON_AUDIO.contains(&src_ext.as_str())),
    };
    if nothing_to_do {
        if let Some(t) = tags {
            embed(input, t)?;
        }
        let codec = Source::open(input).map(|s| {
            s.cleanup();
            s.track.codec.name()
        });
        return Ok(Extracted { path: input.to_path_buf(), codec: codec.unwrap_or_else(|_| codec_by_ext(&src_ext)), encoded: false });
    }
    let target = target.unwrap_or_default();
    let src = Source::open(input)?;
    let r = extract_from(input, &src, &target, quality, tags);
    src.cleanup();
    r
}

fn extract_from(input: &Path, src: &Source, target: &str, quality: Option<Quality>, tags: Option<&Tags>) -> Res<Extracted> {
    let track = &src.track;
    let codec = track.codec;
    let (ext, copy, fmt): (&str, bool, String) = if codec == Codec::Aac && (target == "m4a" || target == "best") {
        ("m4a", true, "m4a".into())
    } else if target == "best" || target_codec(target) == Some(codec) {
        match copy_ext(codec) {
            Some(e) => (e, true, target.to_string()),
            None => ("mp3", false, "mp3".into()),
        }
    } else {
        let e = match target {
            "aac" | "m4a" | "alac" => "m4a",
            "vorbis" => "ogg",
            other => other,
        };
        (e, false, target.to_string())
    };
    let out = input.with_extension(ext);
    // Written beside the target first, so a failure never leaves half a file under the final name.
    let tmp = input.with_extension(format!("dx-audio.{ext}"));
    let _ = std::fs::remove_file(&tmp);
    let r = if copy { copy_audio(&src.path, track, &tmp, tags) } else { encode(&src.path, track, &fmt, quality, &tmp, tags) };
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, &out).map_err(|e| format!("{}: {e}", out.display()))?;
    let name = if copy { codec.name() } else { target_codec(&fmt).map(Codec::name).unwrap_or("pcm_s16le") };
    Ok(Extracted { path: out, codec: name, encoded: !copy })
}

fn codec_by_ext(ext: &str) -> &'static str {
    match ext {
        "mp3" => "mp3",
        "m4a" | "aac" => "aac",
        "opus" => "opus",
        "ogg" | "oga" => "vorbis",
        "flac" => "flac",
        "wav" => "pcm_s16le",
        _ => "unknown",
    }
}

/// Writes `tags` into the media file at `path`: MP4/M4A (the moov's metadata), MP3 (a new ID3v2 tag), Ogg Opus
/// and Vorbis (the comment header). False for a kind of file this can't tag (Matroska, FLAC, WAV).
pub fn embed(path: &Path, tags: &Tags) -> Res<bool> {
    let ext = ext_of(path);
    match ext.as_str() {
        "mp4" | "m4a" | "m4v" | "mov" => {
            tag_mp4(path, tags, ext == "m4a")?;
            Ok(true)
        }
        "mp3" => {
            let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let body = &data[id3_len(&data).min(data.len())..];
            let tmp = path.with_extension("dx-tags.mp3");
            let mut w = create(&tmp)?;
            w.write_all(&id3(tags)).and_then(|_| w.write_all(body)).and_then(|_| w.flush()).map_err(io)?;
            drop(w);
            std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(true)
        }
        "mkv" | "mka" | "webm" => {
            tag_mkv(path, tags)?;
            Ok(true)
        }
        "opus" | "ogg" | "oga" => {
            let src = Source::open(path)?;
            let tmp = path.with_extension(format!("dx-tags.{ext}"));
            let r = copy_audio(&src.path, &src.track, &tmp, Some(tags)).and_then(|_| std::fs::rename(&tmp, path).map_err(|e| e.to_string()));
            src.cleanup();
            if r.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            r.map(|_| true)
        }
        _ => Ok(false),
    }
}

/// The audio track to read: from an MP4 or Matroska file, a raw MP3, an Ogg Opus/Vorbis file (its packets copied
/// to a scratch file, since a packet may span pages), or an MPEG-TS (rewrapped into a scratch MP4 first).
struct Source {
    path: PathBuf,
    track: TrackInfo,
    scratch: Option<PathBuf>,
}

impl Source {
    fn open(input: &Path) -> Res<Source> {
        let head = {
            let mut b = [0u8; 4];
            File::open(input).and_then(|mut f| f.read_exact(&mut b)).map_err(|e| format!("{}: {e}", input.display()))?;
            b
        };
        if &head == b"OggS" {
            let scratch = input.with_extension("dx-packets");
            let track = read_ogg(input, &scratch).inspect_err(|_| {
                let _ = std::fs::remove_file(&scratch);
            })?;
            return Ok(Source { path: scratch.clone(), track, scratch: Some(scratch) });
        }
        if &head[..3] == b"ID3" || media::mpa_header(&head).is_some() {
            return Ok(Source { path: input.to_path_buf(), track: read_mp3(input)?, scratch: None });
        }
        if super::ts::is_ts(input) {
            let scratch = input.with_extension("dx-ts.mp4");
            super::ts::remux(input, &scratch)?;
            let track = audio_track(&scratch).inspect_err(|_| {
                let _ = std::fs::remove_file(&scratch);
            })?;
            return Ok(Source { path: scratch.clone(), track, scratch: Some(scratch) });
        }
        Ok(Source { path: input.to_path_buf(), track: audio_track(input)?, scratch: None })
    }
    fn cleanup(&self) {
        if let Some(s) = &self.scratch {
            let _ = std::fs::remove_file(s);
        }
    }
}

fn audio_track(p: &Path) -> Res<TrackInfo> {
    let t = demux::read(p)?.into_iter().find(|t| !t.is_video()).ok_or("the file has no audio track")?;
    if t.samples.is_empty() {
        return Err("the audio track is empty".into());
    }
    Ok(t)
}

/// The length of an ID3v2 tag at the start (0 when there is none).
fn id3_len(d: &[u8]) -> usize {
    if d.len() < 10 || &d[..3] != b"ID3" {
        return 0;
    }
    let size = d[6..10].iter().fold(0usize, |a, b| (a << 7) | (*b as usize & 0x7F));
    10 + size + if d[5] & 0x10 != 0 { 10 } else { 0 }
}

/// A raw MPEG audio file: its frames, with LAME's gapless numbers when its Xing/Info frame has them.
fn read_mp3(p: &Path) -> Res<TrackInfo> {
    let data = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let mut i = id3_len(&data);
    let mut t = TrackInfo::new(Codec::Mp3, 0);
    let mut dts = 0i64;
    let mut first = true;
    while i + 4 <= data.len() {
        let Some((len, n, rate, ch)) = media::mpa_header(&data[i..]).filter(|h| h.0 >= 4 && i + h.0 <= data.len()) else {
            i += 1;
            continue;
        };
        if first {
            first = false;
            t.timescale = rate;
            t.rate = rate;
            t.channels = ch;
            // A Xing/Info frame carries no sound; LAME's tag in it says the encoder delay and padding.
            let f = &data[i..i + len];
            if let Some(x) = f.windows(4).take(48).position(|w| w == b"Xing" || w == b"Info") {
                if let Some(l) = f.get(x + 120..x + 144).and_then(|w| w.windows(4).position(|w| w == b"LAME" || w == b"Lavc" || w == b"Lavf")).map(|o| x + 120 + o) {
                    if let Some(d) = f.get(l + 21..l + 24) {
                        let delay = ((d[0] as i64) << 4) | (d[1] as i64 >> 4);
                        let pad = (((d[1] & 0x0F) as i64) << 8) | d[2] as i64;
                        // 529: the decoder's own delay (the MDCT overlap plus the synthesis filter).
                        t.start = delay + 529;
                        t.end_trim = (pad - 529).max(0);
                    }
                }
                i += len;
                continue;
            }
        }
        t.samples.push(Sample { pos: i as u64, size: len as u32, dts, cts: 0, dur: n, key: true });
        dts += n as i64;
        i += len;
    }
    if t.samples.is_empty() {
        return Err("no MPEG audio frames in the file".into());
    }
    t.end_trim = t.end_trim.min(t.samples.last().map(|s| s.dur as i64).unwrap_or(0));
    Ok(t)
}

/// Matroska-style Xiph lacing of the three Vorbis headers.
fn xiph_lace(h: &[&[u8]]) -> Vec<u8> {
    let mut v = vec![(h.len() - 1) as u8];
    for x in &h[..h.len() - 1] {
        let mut n = x.len();
        while n >= 255 {
            v.push(255);
            n -= 255;
        }
        v.push(n as u8);
    }
    for x in h {
        v.extend_from_slice(x);
    }
    v
}

/// The first logical stream of an Ogg file (Opus or Vorbis): its packets go to `scratch`, one after another.
fn read_ogg(p: &Path, scratch: &Path) -> Res<TrackInfo> {
    let data = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut cur = Vec::new();
    let mut last_granule = -1i64;
    // (index of the last packet completed on a page, that page's granule)
    let mut marks: Vec<(usize, i64)> = Vec::new();
    let mut serial = None;
    let mut i = 0;
    while i + 27 <= data.len() {
        if &data[i..i + 4] != b"OggS" {
            i += 1;
            continue;
        }
        let granule = i64::from_le_bytes(data[i + 6..i + 14].try_into().unwrap());
        let sn = u32::from_le_bytes(data[i + 14..i + 18].try_into().unwrap());
        let nseg = data[i + 26] as usize;
        let lacing = data.get(i + 27..i + 27 + nseg).ok_or("a cut-off Ogg page")?;
        let mut at = i + 27 + nseg;
        let body_len: usize = lacing.iter().map(|l| *l as usize).sum();
        if at + body_len > data.len() {
            break;
        }
        if *serial.get_or_insert(sn) == sn {
            for l in lacing {
                cur.extend_from_slice(&data[at..at + *l as usize]);
                at += *l as usize;
                if *l < 255 {
                    packets.push(std::mem::take(&mut cur));
                }
            }
            if granule >= 0 && !packets.is_empty() {
                last_granule = granule;
                marks.push((packets.len() - 1, granule));
            }
        }
        i += 27 + nseg + body_len;
    }
    let head = packets.first().ok_or("an Ogg file with no packets")?;
    let (mut t, audio_from) = if head.starts_with(b"OpusHead") {
        let mut t = TrackInfo::new(Codec::Opus, 48_000);
        t.rate = 48_000;
        t.channels = *head.get(9).unwrap_or(&2) as u16;
        t.config = media::opus_head_to_dops(head)?;
        t.start = media::opus_pre_skip(&t.config) as i64;
        (t, 2)
    } else if head.starts_with(b"\x01vorbis") && packets.len() >= 3 {
        let rate = u32::from_le_bytes(head.get(12..16).ok_or("short Vorbis header")?.try_into().unwrap());
        let mut t = TrackInfo::new(Codec::Vorbis, rate.max(1));
        t.rate = rate;
        t.channels = head[11] as u16;
        t.config = xiph_lace(&[&packets[0], &packets[1], &packets[2]]);
        (t, 3)
    } else {
        return Err("an Ogg file that holds neither Opus nor Vorbis".into());
    };
    let mut w = create(scratch)?;
    let mut pos = 0u64;
    let mut dts = 0i64;
    // A Vorbis packet's length depends on its block size and the one before; the decoder counts them.
    let mut vdec = if t.codec == Codec::Vorbis { Some(sym_decoder(&t)?) } else { None };
    // Where each packet ends, in samples, by its index among all packets.
    let mut end_at: Vec<(usize, i64)> = Vec::new();
    for (idx, pk) in packets.iter().enumerate().skip(audio_from).filter(|(_, p)| !p.is_empty()) {
        w.write_all(pk).map_err(io)?;
        let dur = match &mut vdec {
            Some(d) => decode_count(d, pk)? as u32,
            None => media::opus_packet_samples(pk),
        };
        t.samples.push(Sample { pos, size: pk.len() as u32, dts, cts: 0, dur, key: true });
        pos += pk.len() as u64;
        dts += dur as i64;
        end_at.push((idx, dts));
    }
    w.flush().map_err(io)?;
    // Vorbis: the first page's granule is below the samples decoded through it by what isn't shown (the first
    // packet's half block, and any priming the encoder left).
    if t.codec == Codec::Vorbis {
        if let Some((idx, g)) = marks.iter().find(|(i, _)| *i >= audio_from) {
            if let Some((_, at)) = end_at.iter().rev().find(|(i, _)| i <= idx) {
                t.start = (at - g).max(0);
            }
        }
    }
    // The last granule is where the sound ends: for Opus counted with the pre-skip (as the sample times are), for
    // Vorbis from the first sample shown.
    if last_granule >= 0 {
        let end = if t.codec == Codec::Vorbis { last_granule + t.start } else { last_granule };
        t.end_trim = (dts - end).clamp(0, t.samples.last().map(|s| s.dur as i64).unwrap_or(0));
    }
    if t.samples.is_empty() {
        return Err("the Ogg file has no audio packets".into());
    }
    Ok(t)
}

// ---- reading frames ----

struct Frames {
    f: File,
    buf: Vec<u8>,
}

impl Frames {
    fn open(p: &Path) -> Res<Frames> {
        Ok(Frames { f: File::open(p).map_err(|e| format!("{}: {e}", p.display()))?, buf: Vec::new() })
    }
    fn read(&mut self, s: &Sample) -> Res<&[u8]> {
        self.buf.resize(s.size as usize, 0);
        self.f.seek(SeekFrom::Start(s.pos)).map_err(|e| e.to_string())?;
        self.f.read_exact(&mut self.buf).map_err(|e| format!("reading a frame: {e}"))?;
        Ok(&self.buf)
    }
}

fn create(p: &Path) -> Res<BufWriter<File>> {
    Ok(BufWriter::with_capacity(1 << 16, File::create(p).map_err(|e| format!("{}: {e}", p.display()))?))
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}

/// In 48 kHz units, from the track's timescale.
fn to48k(v: i64, t: &TrackInfo) -> i64 {
    if t.timescale == 48_000 {
        v
    } else {
        (v as i128 * 48_000 / t.timescale.max(1) as i128) as i64
    }
}

// ---- copying ----

fn copy_audio(input: &Path, t: &TrackInfo, out: &Path, tags: Option<&Tags>) -> Res<()> {
    match ext_of(out).as_str() {
        "m4a" => {
            remux::write(&[(input.to_path_buf(), t.clone())], out)?;
            match tags {
                Some(tags) => tag_m4a(out, tags),
                None => Ok(()),
            }
        }
        "mp3" | "ac3" | "eac3" => {
            let mut w = create(out)?;
            if ext_of(out) == "mp3" {
                if let Some(tags) = tags {
                    w.write_all(&id3(tags)).map_err(io)?;
                }
            }
            let mut fr = Frames::open(input)?;
            for s in &t.samples {
                // An ID3 or Xing/Info frame from an MP3 source passes too: players read them where they are.
                w.write_all(fr.read(s)?).map_err(io)?;
            }
            w.flush().map_err(io)
        }
        "flac" => {
            let mut w = create(out)?;
            w.write_all(b"fLaC").map_err(io)?;
            w.write_all(&flac_blocks(&t.config, tags)).map_err(io)?;
            let mut fr = Frames::open(input)?;
            for s in &t.samples {
                w.write_all(fr.read(s)?).map_err(io)?;
            }
            w.flush().map_err(io)
        }
        "opus" => copy_opus(input, t, out, tags),
        "ogg" => copy_vorbis(input, t, out, tags),
        other => Err(format!("can't copy {} into .{other}", t.codec.name())),
    }
}

fn copy_opus(input: &Path, t: &TrackInfo, out: &Path, tags: Option<&Tags>) -> Res<()> {
    let mut head = media::dops_to_opus_head(&t.config)?;
    // The pre-skip the source's container settled on (CodecDelay or the edit list), which may differ from the
    // header's own.
    let pre_skip = to48k(t.start, t).clamp(0, u16::MAX as i64) as u16;
    head[10..12].copy_from_slice(&pre_skip.to_le_bytes());
    let mut w = OggWriter::create(out, serial(out))?;
    w.packet(&head, 0, true)?;
    w.packet(&opus_tags(tags), 0, true)?;
    let total: i64 = t.samples.iter().map(|s| to48k(s.dur as i64, t)).sum();
    let end = total - to48k(t.end_trim, t);
    let mut fr = Frames::open(input)?;
    let mut g = 0i64;
    for (i, s) in t.samples.iter().enumerate() {
        let data = fr.read(s)?;
        g += media::opus_packet_samples(data) as i64;
        let last = i + 1 == t.samples.len();
        w.packet(data, if last { end.min(g) } else { g }, false)?;
    }
    w.finish()
}

fn copy_vorbis(input: &Path, t: &TrackInfo, out: &Path, tags: Option<&Tags>) -> Res<()> {
    let headers = ogg::xiph_unlace(&t.config).filter(|h| h.len() == 3).ok_or("Vorbis track without its three headers")?;
    // Each packet's sample count depends on its block size and the one before it, so the decoder counts them.
    let mut dec = sym_decoder(t)?;
    let mut w = OggWriter::create(out, serial(out))?;
    w.packet(headers[0], 0, true)?;
    let mut comment = b"\x03vorbis".to_vec();
    comment.extend(ogg::comment_body("dx", &tags.map(Tags::comments).unwrap_or_default()));
    comment.push(1);
    w.packet(&comment, 0, false)?;
    w.packet(headers[2], 0, true)?;
    // Granules count samples from the first one shown: the decoded count less the start (the first packet's half
    // block); the last one is short by the end padding.
    let mut fr = Frames::open(input)?;
    let mut g = 0i64;
    for (i, s) in t.samples.iter().enumerate() {
        let data = fr.read(s)?.to_vec();
        g += decode_count(&mut dec, &data)? as i64;
        let last = i + 1 == t.samples.len();
        let pos = (g - t.start - if last { t.end_trim } else { 0 }).max(0);
        w.packet(&data, pos, false)?;
    }
    w.finish()
}

fn serial(p: &Path) -> u32 {
    p.to_string_lossy().bytes().fold(0x811C_9DC5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193))
}

fn opus_tags(tags: Option<&Tags>) -> Vec<u8> {
    let mut v = b"OpusTags".to_vec();
    v.extend(ogg::comment_body("dx", &tags.map(Tags::comments).unwrap_or_default()));
    v
}

// ---- decoding ----

enum Dec {
    Sym(Box<dyn symphonia::core::codecs::audio::AudioDecoder>),
    Opus(rusty_opus::OpusDecoder, usize),
    /// Surround Opus (several streams per packet, RFC 7845 channel mapping).
    OpusMs(rusty_opus::multistream::OpusMSDecoder, usize),
    /// AAC of every kind sites use: LC, HE-AAC v1 (SBR) and v2 (PS), by rusty_aac.
    Aac(rusty_aac::AacDecoder),
    /// AC-3 and E-AC-3 (Dolby Digital, Dolby Digital Plus), by filmcraft-ac3.
    Ac3(filmcraft_ac3::Decoder),
}

fn sym_decoder(t: &TrackInfo) -> Res<Dec> {
    use symphonia::core::codecs::audio::well_known::*;
    use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
    let mut p = AudioCodecParameters::new();
    let (codec, extra): (_, Option<Vec<u8>>) = match t.codec {
        Codec::Aac => match rusty_aac::AacDecoder::with_config_bytes(&t.config) {
            Ok(d) => return Ok(Dec::Aac(d)),
            // A configuration it refuses: symphonia's LC decoder.
            Err(_) => (CODEC_ID_AAC, Some(t.config.clone())),
        },
        Codec::Ac3 | Codec::Eac3 => return Ok(Dec::Ac3(filmcraft_ac3::Decoder::new())),
        Codec::Mp3 => (CODEC_ID_MP3, None),
        Codec::Vorbis => (CODEC_ID_VORBIS, Some(t.config.clone())),
        // symphonia wants the STREAMINFO body alone.
        Codec::Flac => (CODEC_ID_FLAC, Some(t.config.get(4..38).ok_or("FLAC track without STREAMINFO")?.to_vec())),
        Codec::Alac => (CODEC_ID_ALAC, Some(t.config.clone())),
        Codec::Opus => {
            let head = media::dops_to_opus_head(&t.config)?;
            let ch = head[9] as usize;
            if (1..=2).contains(&ch) && head.get(18).copied().unwrap_or(0) == 0 {
                return Ok(Dec::Opus(rusty_opus::OpusDecoder::new(48_000, ch).map_err(|e| format!("opus: {e:?}"))?, ch));
            }
            let layout = rusty_opus::multistream::ChannelLayout::from_opus_head(&head).map_err(|e| format!("opus: {e:?}"))?;
            let dec = rusty_opus::multistream::OpusMSDecoder::with_layout(48_000, layout).map_err(|e| format!("opus: {e:?}"))?;
            return Ok(Dec::OpusMs(dec, ch));
        }
        c => return Err(format!("{} audio can't be decoded here; use --audio-format best to keep it as it is", c.name())),
    };
    p.codec = if t.codec == Codec::Mp3 { mpa_codec(t) } else { codec };
    if t.rate > 0 {
        p.sample_rate = Some(t.rate);
    }
    p.extra_data = extra.map(Vec::into_boxed_slice);
    let mut opts = AudioDecoderOptions::default();
    // dx cuts priming and padding itself, from the container's numbers. Vorbis too: its first packet gives half a
    // block that isn't sound, which Matroska marks with CodecDelay and Ogg with the first page's granule, and which
    // `start` covers.
    opts.gapless = false;
    let d = symphonia::default::get_codecs()
        .make_audio_decoder(&p, &opts)
        .map_err(|e| format!("{} audio can't be decoded: {e}", t.codec.name()))?;
    Ok(Dec::Sym(d))
}

/// MPEG audio layer I, II or III, from the first frame.
fn mpa_codec(_t: &TrackInfo) -> symphonia::core::codecs::audio::AudioCodecId {
    symphonia::core::codecs::audio::well_known::CODEC_ID_MP3
}

/// Decodes one packet into `out` (interleaved f32): the frame count and channel count.
fn decode(dec: &mut Dec, data: &[u8], out: &mut Vec<f32>) -> Res<(usize, usize, u32)> {
    match dec {
        Dec::Sym(d) => {
            use symphonia::core::packet::Packet;
            use symphonia::core::units::{Duration, Timestamp};
            let pkt = Packet::new(0, Timestamp::new(0), Duration::new(0), data.to_vec());
            match d.decode(&pkt) {
                Ok(buf) => {
                    let frames = buf.frames();
                    let ch = buf.spec().channels().count();
                    let rate = buf.spec().rate();
                    out.clear();
                    buf.copy_to_vec_interleaved::<f32>(out);
                    Ok((frames, ch, rate))
                }
                // A damaged frame: skipped, as players do.
                Err(symphonia::core::errors::Error::DecodeError(_)) => {
                    out.clear();
                    Ok((0, 0, 0))
                }
                Err(e) => Err(format!("decoding: {e}")),
            }
        }
        Dec::Opus(d, ch) => {
            out.resize(5760 * *ch, 0.0);
            let n = d.decode(data, 5760, out).unwrap_or(0);
            out.truncate(n * *ch);
            Ok((n, *ch, 48_000))
        }
        Dec::OpusMs(d, ch) => {
            let c = *ch;
            let mut v = vec![0.0f32; 5760 * c];
            let n = d.decode(data, 5760, &mut v).unwrap_or(0);
            // Opus surround comes in Vorbis order (L C R Ls Rs LFE ...); everything after the decoder (the stereo fold,
            // FLAC, WAV) wants WAV order (L R C LFE ...).
            let order = vorbis_to_wav(c);
            out.clear();
            out.reserve(n * c);
            for f in 0..n {
                let frame = &v[f * c..f * c + c];
                out.extend(order.iter().map(|&i| frame[i]));
            }
            Ok((n, c, 48_000))
        }
        Dec::Aac(d) => {
            out.clear();
            match d.decode(data, None) {
                Ok(a) => {
                    out.extend_from_slice(&a.samples);
                    Ok((a.frames(), a.channels as usize, a.sample_rate))
                }
                // An empty or damaged frame: skipped, as players do.
                Err(_) => Ok((0, 0, 0)),
            }
        }
        Dec::Ac3(d) => {
            // One sample can hold several syncframes (E-AC-3: the independent frame and its dependent ones); only
            // the primary program comes out, interleaved.
            out.clear();
            let (mut frames, mut ch, mut rate) = (0usize, 0usize, 0u32);
            let mut i = 0;
            while i + 7 <= data.len() {
                let Ok(h) = filmcraft_ac3::parse_header(&data[i..]) else { break };
                if h.frame_bytes == 0 || i + h.frame_bytes > data.len() {
                    break;
                }
                if let Ok(dec) = d.decode(&data[i..i + h.frame_bytes]) {
                    if let Some(n) = dec.channels.first().map(Vec::len) {
                        for k in 0..n {
                            for c in &dec.channels {
                                out.push(c[k]);
                            }
                        }
                        frames += n;
                        ch = dec.channels.len();
                        rate = h.sample_rate;
                    }
                }
                i += h.frame_bytes;
            }
            Ok((frames, ch, rate))
        }
    }
}

/// For each WAV-order output channel, the Vorbis-order channel it comes from (Vorbis I spec §4.3.9 against
/// WAVEFORMATEXTENSIBLE): 3 to 8 channels; other counts keep their order.
fn vorbis_to_wav(ch: usize) -> Vec<usize> {
    match ch {
        3 => vec![0, 2, 1],
        5 => vec![0, 2, 1, 3, 4],
        6 => vec![0, 2, 1, 5, 3, 4],
        7 => vec![0, 2, 1, 6, 5, 3, 4],
        8 => vec![0, 2, 1, 7, 5, 6, 3, 4],
        n => (0..n).collect(),
    }
}

fn decode_count(dec: &mut Dec, data: &[u8]) -> Res<usize> {
    let mut v = Vec::new();
    Ok(decode(dec, data, &mut v)?.0)
}

/// The track's sound, decoded, with the source's priming and padding cut: interleaved f32 in chunks.
pub struct Pcm {
    fr: Frames,
    samples: Vec<Sample>,
    next: usize,
    dec: Dec,
    pub rate: u32,
    pub channels: usize,
    skip: u64,
    /// Frames held back at the end (the source's end padding), dropped when the track ends.
    hold: usize,
    tail: Vec<f32>,
    pending: Option<Vec<f32>>,
    tmp: Vec<f32>,
}

impl Pcm {
    pub fn open(input: &Path, t: &TrackInfo) -> Res<Pcm> {
        let mut p = Pcm {
            fr: Frames::open(input)?,
            samples: t.samples.clone(),
            next: 0,
            dec: sym_decoder(t)?,
            rate: 0,
            channels: 0,
            skip: 0,
            hold: 0,
            tail: Vec::new(),
            pending: None,
            tmp: Vec::new(),
        };
        // The first frames that decode say the real rate and channels (HE-AAC doubles the rate, for one).
        while p.next < p.samples.len() && p.channels == 0 {
            let s = p.samples[p.next];
            p.next += 1;
            let data = p.fr.read(&s)?.to_vec();
            let (n, ch, rate) = decode(&mut p.dec, &data, &mut p.tmp)?;
            if n > 0 {
                p.channels = ch;
                p.rate = rate;
                p.pending = Some(std::mem::take(&mut p.tmp));
            }
        }
        if p.channels == 0 {
            return Err("no audio frame could be decoded".into());
        }
        let scale = |v: i64| (v.max(0) as u128 * p.rate as u128 / t.timescale.max(1) as u128) as u64;
        p.skip = scale(t.start);
        // The padding is cut from what actually decodes, so rounded container times don't matter.
        p.hold = scale(t.end_trim) as usize;
        Ok(p)
    }

    pub fn next(&mut self) -> Res<Option<Vec<f32>>> {
        loop {
            let mut chunk = match self.pending.take() {
                Some(c) => c,
                None => {
                    if self.next >= self.samples.len() {
                        return Ok(None);
                    }
                    let s = self.samples[self.next];
                    self.next += 1;
                    let data = self.fr.read(&s)?.to_vec();
                    let (n, ch, _) = decode(&mut self.dec, &data, &mut self.tmp)?;
                    if n == 0 || ch != self.channels {
                        continue;
                    }
                    std::mem::take(&mut self.tmp)
                }
            };
            let ch = self.channels;
            let frames = (chunk.len() / ch) as u64;
            if self.skip > 0 {
                let cut = self.skip.min(frames);
                self.skip -= cut;
                chunk.drain(..cut as usize * ch);
            }
            if self.hold > 0 {
                self.tail.extend_from_slice(&chunk);
                let frames = self.tail.len() / ch;
                if frames <= self.hold {
                    continue;
                }
                let rest = self.tail.split_off((frames - self.hold) * ch);
                chunk = std::mem::replace(&mut self.tail, rest);
            }
            if !chunk.is_empty() {
                return Ok(Some(chunk));
            }
        }
    }
}

/// The decoded sound as an encoder wants it: at most `max_ch` channels (more are folded into stereo) and, when
/// `to_rate` is set, resampled.
struct Feed {
    pcm: Pcm,
    rs: Option<Resampler>,
    max_ch: usize,
    done: bool,
}

impl Feed {
    fn new(pcm: Pcm, max_ch: usize, to_rate: Option<u32>) -> Feed {
        let ch = pcm.channels.min(max_ch);
        let rs = to_rate.filter(|r| *r != pcm.rate).map(|r| Resampler::new(pcm.rate, r, ch));
        Feed { pcm, rs, max_ch, done: false }
    }
    fn channels(&self) -> usize {
        self.pcm.channels.min(self.max_ch)
    }
    fn rate(&self) -> u32 {
        self.rs.as_ref().map(|r| r.to).unwrap_or(self.pcm.rate)
    }
    fn next(&mut self) -> Res<Option<Vec<f32>>> {
        loop {
            if self.done {
                return Ok(None);
            }
            let chunk = match self.pcm.next()? {
                Some(c) => c,
                None => {
                    self.done = true;
                    return Ok(self.rs.as_mut().map(|r| r.finish()).filter(|v| !v.is_empty()));
                }
            };
            let chunk = downmix(chunk, self.pcm.channels, self.max_ch);
            let out = match &mut self.rs {
                Some(r) => r.push(&chunk),
                None => chunk,
            };
            if !out.is_empty() {
                return Ok(Some(out));
            }
        }
    }
}

/// More than `max` channels folded into stereo (front left/right with centre and surrounds at -3 dB), or into mono.
fn downmix(v: Vec<f32>, ch: usize, max: usize) -> Vec<f32> {
    if ch <= max {
        return v;
    }
    let mut out = Vec::with_capacity(v.len() / ch * max);
    for f in v.chunks_exact(ch) {
        let g = std::f32::consts::FRAC_1_SQRT_2;
        let c = if ch >= 3 { f[2] * g } else { 0.0 };
        let (sl, sr) = if ch >= 6 { (f[4] * g, f[5] * g) } else if ch >= 5 { (f[3] * g, f[4] * g) } else { (0.0, 0.0) };
        let norm = 1.0 / (1.0 + if ch >= 3 { g } else { 0.0 } + if ch >= 5 { g } else { 0.0 });
        let l = (f[0] + c + sl) * norm;
        let r = (f[1] + c + sr) * norm;
        if max == 1 {
            out.push((l + r) * 0.5);
        } else {
            out.push(l);
            out.push(r);
        }
    }
    out
}

// ---- resampling ----

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// A polyphase windowed-sinc resampler for a rational rate ratio (44.1 → 48 kHz is 160/147). Kaiser window
/// (β 9), 48 taps a side, cut off just under the lower Nyquist frequency.
struct Resampler {
    to: u32,
    l: u64,
    m: u64,
    ch: usize,
    half: usize,
    table: Vec<f32>,
    hist: Vec<f32>,
    /// Input frame index of `hist[0]` (negative: the zeros before the start).
    base: i64,
    /// Next output frame.
    k: u64,
    total_in: u64,
}

impl Resampler {
    fn new(from: u32, to: u32, ch: usize) -> Resampler {
        let g = gcd(from as u64, to as u64);
        let (l, m) = (to as u64 / g, from as u64 / g);
        let cutoff = (to as f64 / from as f64).min(1.0) * 0.96;
        let half = (48.0 / cutoff.min(1.0)).ceil() as usize;
        let i0 = |x: f64| {
            let (mut s, mut t, mut k) = (1.0, 1.0, 1.0);
            while t > 1e-12 * s {
                t *= (x / (2.0 * k)).powi(2);
                s += t;
                k += 1.0;
            }
            s
        };
        let beta = 9.0;
        let norm = i0(beta);
        let mut table = Vec::with_capacity(l as usize * 2 * half);
        for p in 0..l {
            let frac = p as f64 / l as f64;
            let mut row = Vec::with_capacity(2 * half);
            for j in 0..2 * half {
                let d = j as f64 - (half as f64 - 1.0) - frac;
                let x = cutoff * d;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
                let r = d / half as f64;
                let w = if r.abs() >= 1.0 { 0.0 } else { i0(beta * (1.0 - r * r).sqrt()) / norm };
                row.push(cutoff * sinc * w);
            }
            // Each phase sums to exactly 1, so a constant passes unchanged.
            let s: f64 = row.iter().sum();
            table.extend(row.iter().map(|v| (v / s) as f32));
        }
        Resampler { to, l, m, ch, half, table, hist: vec![0.0; half * ch], base: -(half as i64), k: 0, total_in: 0 }
    }

    fn run(&mut self, limit: Option<u64>) -> Vec<f32> {
        let ch = self.ch;
        let avail = self.base + (self.hist.len() / ch) as i64;
        let mut out = Vec::new();
        loop {
            if limit.is_some_and(|n| self.k >= n) {
                break;
            }
            let num = self.k * self.m;
            let b = (num / self.l) as i64;
            let p = (num % self.l) as usize;
            if b + self.half as i64 >= avail {
                break;
            }
            let first = (b - self.half as i64 + 1 - self.base) as usize;
            let taps = &self.table[p * 2 * self.half..(p + 1) * 2 * self.half];
            for c in 0..ch {
                let mut acc = 0.0f32;
                let mut idx = first * ch + c;
                for &h in taps {
                    acc += self.hist[idx] * h;
                    idx += ch;
                }
                out.push(acc);
            }
            self.k += 1;
        }
        // Drop input no later output reaches back to.
        let next_b = ((self.k * self.m) / self.l) as i64;
        let keep_from = next_b - self.half as i64 + 1;
        if keep_from > self.base {
            let drop = ((keep_from - self.base) as usize).min(self.hist.len() / ch);
            self.hist.drain(..drop * ch);
            self.base += drop as i64;
        }
        out
    }

    fn push(&mut self, input: &[f32]) -> Vec<f32> {
        self.hist.extend_from_slice(input);
        self.total_in += (input.len() / self.ch) as u64;
        self.run(None)
    }

    fn finish(&mut self) -> Vec<f32> {
        self.hist.extend(std::iter::repeat_n(0.0, self.half * self.ch));
        let n = (self.total_in * self.l).div_ceil(self.m);
        self.run(Some(n))
    }
}

// ---- encoding ----

fn encode(input: &Path, t: &TrackInfo, fmt: &str, q: Option<Quality>, out: &Path, tags: Option<&Tags>) -> Res<()> {
    let pcm = Pcm::open(input, t)?;
    // yt-dlp's default --audio-quality is 5.
    let q = q.unwrap_or(Quality::Vbr(5.0));
    match fmt {
        "mp3" => enc_mp3(Feed::new(pcm, 2, None), q, out, tags),
        "aac" | "m4a" => enc_aac(pcm, q, out, tags),
        "opus" => enc_opus(Feed::new(pcm, 2, Some(48_000)), q, out, tags),
        "vorbis" => enc_vorbis(Feed::new(pcm, 8, None), q, out, tags),
        "flac" => enc_flac(Feed::new(pcm, 8, None), out, tags),
        "alac" => enc_alac(Feed::new(pcm, 8, None), out, tags),
        "wav" => enc_wav(Feed::new(pcm, 8, None), out),
        other => Err(format!("unknown audio format `{other}`")),
    }
}

fn to_i16(v: f32) -> i16 {
    (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

fn enc_mp3(mut feed: Feed, q: Quality, out: &Path, tags: Option<&Tags>) -> Res<()> {
    use sori_mp3_enc::lab::{EncoderConfig, InfoTagMode, RateMode};
    let mut cfg = EncoderConfig::cbr(feed.rate(), feed.channels() as u8, 128);
    cfg.mode = match q {
        // LAME's V scale, as yt-dlp passes it (-q:a 0 best ... 9).
        Quality::Vbr(v) => RateMode::Vbr { quality: (v.round() as u8).min(9) },
        Quality::Kbps(k) => {
            const RATES: [u16; 14] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
            let kbps = *RATES.iter().min_by_key(|r| (**r as i64 - k as i64).abs()).unwrap();
            RateMode::Cbr { kbps }
        }
    };
    cfg.info_tag = InfoTagMode::Placeholder;
    // Keep an MPEG-1 rate as it is (LAME does): the encoder's own choice drops V5 and below to 32 kHz.
    if matches!(feed.rate(), 32_000 | 44_100 | 48_000) {
        cfg.output_rate = sori_mp3_enc::lab::RateSelect::Input;
    }
    let mut enc = sori_mp3_enc::Encoder::new(cfg).map_err(|e| format!("mp3 encoder: {e:?}"))?;
    let mut w = create(out)?;
    let tag = tags.map(id3).unwrap_or_default();
    w.write_all(&tag).map_err(io)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = feed.next()? {
        enc.push(&chunk).map_err(|e| format!("mp3 encoder: {e:?}"))?;
        bytes.clear();
        enc.drain_into(&mut bytes);
        w.write_all(&bytes).map_err(io)?;
    }
    enc.flush().map_err(|e| format!("mp3 encoder: {e:?}"))?;
    bytes.clear();
    enc.drain_into(&mut bytes);
    w.write_all(&bytes).map_err(io)?;
    let mut f = w.into_inner().map_err(|e| e.to_string())?;
    // The Xing/Info frame with the length and the gapless numbers replaces the placeholder at the start.
    if let Some(info) = enc.info_frame() {
        f.seek(SeekFrom::Start(tag.len() as u64)).map_err(io)?;
        f.write_all(info).map_err(io)?;
    }
    f.flush().map_err(io)
}

fn enc_opus(mut feed: Feed, q: Quality, out: &Path, tags: Option<&Tags>) -> Res<()> {
    use rusty_opus::{Application, OpusEncoder};
    let ch = feed.channels();
    let src_rate = feed.pcm.rate;
    let mut enc = OpusEncoder::new(48_000, ch, Application::Audio).map_err(|e| format!("opus encoder: {e:?}"))?;
    // yt-dlp passes no quality to libopus, whose default in ffmpeg is 64 kbit/s a stream plus 32 for stereo.
    enc.bitrate_bps = match q {
        Quality::Kbps(k) => (k.clamp(6, 510) * 1000) as i32,
        Quality::Vbr(_) => if ch == 1 { 64_000 } else { 96_000 },
    };
    let mut w = OggWriter::create(out, serial(out))?;
    let mut head = b"OpusHead".to_vec();
    head.push(1);
    head.push(ch as u8);
    head.extend_from_slice(&(OPUS_DELAY as u16).to_le_bytes());
    head.extend_from_slice(&src_rate.to_le_bytes());
    head.extend_from_slice(&0u16.to_le_bytes());
    head.push(0);
    w.packet(&head, 0, true)?;
    w.packet(&opus_tags(tags), 0, true)?;
    const FRAME: usize = 960;
    let mut buf: Vec<f32> = Vec::new();
    let mut packet = vec![0u8; 4000];
    let mut total_in = 0u64;
    let mut granule = 0i64;
    let mut pending: Option<(Vec<u8>, i64)> = None;
    let flush_one = |w: &mut OggWriter, pending: &mut Option<(Vec<u8>, i64)>, next: Option<(Vec<u8>, i64)>| -> Res<()> {
        if let Some((p, g)) = pending.take() {
            w.packet(&p, g, false)?;
        }
        *pending = next;
        Ok(())
    };
    let mut done = false;
    while !done {
        match feed.next()? {
            Some(c) => {
                total_in += (c.len() / ch) as u64;
                buf.extend_from_slice(&c);
            }
            None => {
                done = true;
                // Silence after the end, so the encoder's lookahead lets the last real samples out.
                let have = (total_in as usize + OPUS_DELAY).div_ceil(FRAME) * FRAME;
                let fed = total_in as usize - buf.len() / ch;
                buf.resize((have - fed) * ch, 0.0);
            }
        }
        let mut at = 0;
        while buf.len() - at >= FRAME * ch {
            let n = enc.encode(&buf[at..at + FRAME * ch], FRAME, &mut packet).map_err(|e| format!("opus encoder: {e:?}"))?;
            at += FRAME * ch;
            granule += FRAME as i64;
            flush_one(&mut w, &mut pending, Some((packet[..n].to_vec(), granule)))?;
        }
        buf.drain(..at);
    }
    // The last packet's granule says where the sound ends (RFC 7845 §4.4), cutting the padding.
    if let Some((p, g)) = pending.take() {
        w.packet(&p, g.min(OPUS_DELAY as i64 + total_in as i64), false)?;
    }
    w.finish()
}

fn enc_vorbis(mut feed: Feed, q: Quality, out: &Path, tags: Option<&Tags>) -> Res<()> {
    use std::num::{NonZeroU32, NonZeroU8};
    use vorbis_enc::{BitrateManagementStrategy, EncoderBuilder};
    let ch = feed.channels();
    let rate = NonZeroU32::new(feed.rate()).ok_or("no sample rate")?;
    let chans = NonZeroU8::new(ch as u8).ok_or("no channels")?;
    let strategy = match q {
        // libvorbis -q:a (10 - quality), as yt-dlp maps it: 0 best (q10), 5 → q5.
        Quality::Vbr(v) => BitrateManagementStrategy::QualityVbr { target_quality: (10.0 - v.clamp(0.0, 10.0)) / 10.0 },
        Quality::Kbps(k) => BitrateManagementStrategy::Abr { average_bitrate: NonZeroU32::new(k.max(32) * 1000).unwrap() },
    };
    let mut b = EncoderBuilder::new(rate, chans, create(out)?).bitrate_management_strategy(strategy).stream_serial(serial(out) as i32);
    for (k, v) in tags.map(Tags::comments).unwrap_or_default() {
        b = b.comment_tag(k, v);
    }
    let mut enc = b.build().map_err(|e| format!("vorbis encoder: {e:?}"))?;
    while let Some(chunk) = feed.next()? {
        let frames = chunk.len() / ch;
        let planes: Vec<Vec<f32>> = (0..ch).map(|c| (0..frames).map(|i| chunk[i * ch + c]).collect()).collect();
        enc.encode_audio_block(&planes).map_err(|e| format!("vorbis encoder: {e:?}"))?;
    }
    let mut w = enc.finish().map_err(|e| format!("vorbis encoder: {e:?}"))?;
    w.flush().map_err(io)
}

/// Writes coded frames to a scratch file and returns the sample table pointing into it.
struct Scratch {
    path: PathBuf,
    w: BufWriter<File>,
    pos: u64,
    samples: Vec<Sample>,
    dts: i64,
}

impl Scratch {
    fn new(out: &Path) -> Res<Scratch> {
        let path = out.with_extension("dx-frames");
        Ok(Scratch { w: create(&path)?, path, pos: 0, samples: Vec::new(), dts: 0 })
    }
    fn put(&mut self, data: &[u8], dur: u32) -> Res<()> {
        self.w.write_all(data).map_err(io)?;
        self.samples.push(Sample { pos: self.pos, size: data.len() as u32, dts: self.dts, cts: 0, dur, key: true });
        self.pos += data.len() as u64;
        self.dts += dur as i64;
        Ok(())
    }
    /// Writes `track` (with these samples) as an M4A at `out`, tagged.
    fn into_m4a(mut self, mut track: TrackInfo, out: &Path, tags: Option<&Tags>) -> Res<()> {
        self.w.flush().map_err(io)?;
        drop(self.w);
        track.samples = std::mem::take(&mut self.samples);
        let r = remux::write(&[(self.path.clone(), track)], out).and_then(|_| match tags {
            Some(t) => tag_m4a(out, t),
            None => Ok(()),
        });
        let _ = std::fs::remove_file(&self.path);
        r
    }
}

fn enc_aac(pcm: Pcm, q: Quality, out: &Path, tags: Option<&Tags>) -> Res<()> {
    use ferrite_aac::aac_enc::config::{EncoderConfig, TransportType, VbrMode};
    use ferrite_aac::aac_enc::encoder::Encoder;
    let ch = pcm.channels.min(2);
    let make = |rate: u32| match q {
        // libfdk_aac's VBR 1-5, as yt-dlp maps quality: 0 → 5 (best), 5 → 3, 10 → 1.
        Quality::Vbr(v) => {
            let m = (5.0 - 4.0 * v.clamp(0.0, 10.0) / 10.0) as u32;
            EncoderConfig::new_with_mode(rate, ch as u32, 1024, TransportType::Raw, VbrMode::from_number(m.clamp(1, 5)).unwrap())
        }
        Quality::Kbps(k) => EncoderConfig::new_cbr(rate, ch as u32, 1024, TransportType::Raw, (k * 1000).clamp(16_000 * ch as u32, 320_000)),
    };
    // The encoder is validated at 44.1 and 48 kHz; other rates are resampled to 48 kHz.
    let to = if matches!(pcm.rate, 44_100 | 48_000) { None } else { Some(48_000) };
    let mut feed = Feed::new(pcm, 2, to);
    let rate = feed.rate();
    let cfg = make(rate).map_err(|e| format!("aac encoder: {e:?}"))?;
    let mut enc = Encoder::new(cfg).map_err(|e| format!("aac encoder: {e:?}"))?;
    let mut track = TrackInfo::new(Codec::Aac, rate);
    track.rate = rate;
    track.channels = ch as u16;
    track.config = enc.audio_specific_config().to_vec();
    let mut sc = Scratch::new(out)?;
    let mut total_in = 0i64;
    while let Some(chunk) = feed.next()? {
        total_in += (chunk.len() / ch) as i64;
        for f in enc.push_f32(&chunk).map_err(|e| format!("aac encoder: {e:?}"))? {
            sc.put(f.bytes(), 1024)?;
        }
    }
    for f in enc.flush().map_err(|e| format!("aac encoder: {e:?}"))? {
        sc.put(f.bytes(), 1024)?;
    }
    track.start = AAC_DELAY;
    track.end_trim = (sc.dts - AAC_DELAY - total_in).max(0);
    sc.into_m4a(track, out, tags)
}

fn enc_alac(mut feed: Feed, out: &Path, tags: Option<&Tags>) -> Res<()> {
    use alac_encoder::{AlacEncoder, FormatDescription};
    const FRAMES: usize = 4096;
    let ch = feed.channels();
    let rate = feed.rate();
    let in_fmt = FormatDescription::pcm::<i16>(rate as f64, ch as u32);
    let out_fmt = FormatDescription::alac(rate as f64, FRAMES as u32, ch as u32);
    let mut enc = AlacEncoder::new(&out_fmt);
    let mut track = TrackInfo::new(Codec::Alac, rate);
    track.rate = rate;
    track.channels = ch as u16;
    track.config = enc.magic_cookie();
    let mut sc = Scratch::new(out)?;
    let mut packet = vec![0u8; out_fmt.max_packet_size()];
    let mut buf: Vec<u8> = Vec::new();
    let mut done = false;
    while !done {
        match feed.next()? {
            Some(c) => buf.extend(c.iter().flat_map(|v| to_i16(*v).to_le_bytes())),
            None => done = true,
        }
        let step = FRAMES * ch * 2;
        let mut at = 0;
        while buf.len() - at >= step || (done && buf.len() > at) {
            let n = (buf.len() - at).min(step);
            let size = enc.encode(&in_fmt, &buf[at..at + n], &mut packet);
            sc.put(&packet[..size], (n / (ch * 2)) as u32)?;
            at += n;
        }
        buf.drain(..at);
    }
    sc.into_m4a(track, out, tags)
}

fn enc_flac(feed: Feed, out: &Path, tags: Option<&Tags>) -> Res<()> {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;
    use flacenc::source::{Fill, Source};

    struct Src {
        feed: Feed,
        ch: usize,
        rate: u32,
        buf: Vec<i32>,
        err: Option<String>,
        eof: bool,
    }
    impl Source for Src {
        fn channels(&self) -> usize {
            self.ch
        }
        fn bits_per_sample(&self) -> usize {
            16
        }
        fn sample_rate(&self) -> usize {
            self.rate as usize
        }
        fn read_samples<F: Fill>(&mut self, block_size: usize, dest: &mut F) -> Result<usize, flacenc::error::SourceError> {
            while !self.eof && self.buf.len() < block_size * self.ch {
                match self.feed.next() {
                    Ok(Some(c)) => self.buf.extend(c.iter().map(|v| to_i16(*v) as i32)),
                    Ok(None) => self.eof = true,
                    Err(e) => {
                        self.err = Some(e);
                        self.eof = true;
                    }
                }
            }
            let n = self.buf.len().min(block_size * self.ch);
            dest.fill_interleaved(&self.buf[..n])?;
            self.buf.drain(..n);
            Ok(n / self.ch)
        }
    }
    let ch = feed.channels();
    let rate = feed.rate();
    let mut src = Src { feed, ch, rate, buf: Vec::new(), err: None, eof: false };
    let cfg = flacenc::config::Encoder::default().into_verified().map_err(|e| format!("flac encoder: {e:?}"))?;
    let stream = flacenc::encode_with_fixed_block_size(&cfg, &mut src, cfg.block_size).map_err(|e| format!("flac encoder: {e:?}"))?;
    if let Some(e) = src.err {
        return Err(e);
    }
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).map_err(|e| format!("flac encoder: {e:?}"))?;
    let bytes = sink.as_slice();
    // "fLaC", the metadata blocks, then the frames: the tags go in after the encoder's blocks.
    let (blocks, frames) = split_flac(bytes).ok_or("the FLAC encoder's output has no metadata")?;
    let mut w = create(out)?;
    w.write_all(b"fLaC").map_err(io)?;
    w.write_all(&flac_blocks(blocks, tags)).map_err(io)?;
    w.write_all(frames).map_err(io)?;
    w.flush().map_err(io)
}

fn enc_wav(mut feed: Feed, out: &Path) -> Res<()> {
    let ch = feed.channels() as u16;
    let rate = feed.rate();
    let mut w = create(out)?;
    let header = |data: u32| {
        let mut h = b"RIFF".to_vec();
        h.extend_from_slice(&(36 + data).to_le_bytes());
        h.extend_from_slice(b"WAVEfmt ");
        h.extend_from_slice(&16u32.to_le_bytes());
        h.extend_from_slice(&1u16.to_le_bytes());
        h.extend_from_slice(&ch.to_le_bytes());
        h.extend_from_slice(&rate.to_le_bytes());
        h.extend_from_slice(&(rate * ch as u32 * 2).to_le_bytes());
        h.extend_from_slice(&(ch * 2).to_le_bytes());
        h.extend_from_slice(&16u16.to_le_bytes());
        h.extend_from_slice(b"data");
        h.extend_from_slice(&data.to_le_bytes());
        h
    };
    w.write_all(&header(0)).map_err(io)?;
    let mut n: u64 = 0;
    while let Some(c) = feed.next()? {
        let b: Vec<u8> = c.iter().flat_map(|v| to_i16(*v).to_le_bytes()).collect();
        n += b.len() as u64;
        w.write_all(&b).map_err(io)?;
    }
    let mut f = w.into_inner().map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(0)).map_err(io)?;
    f.write_all(&header(n.min(u32::MAX as u64 - 36) as u32)).map_err(io)?;
    f.flush().map_err(io)
}

// ---- tags ----

fn tag_m4a(path: &Path, tags: &Tags) -> Res<()> {
    tag_mp4(path, tags, true)
}

fn tag_mp4(path: &Path, tags: &Tags, audio_only: bool) -> Res<()> {
    let t = crate::mp4_tags::Mp4Tags {
        title: tags.title.clone(),
        artist: tags.artist.clone(),
        album: tags.album.clone(),
        track: tags.track.min(u16::MAX as u32) as u16,
        track_total: tags.track_total.min(u16::MAX as u32) as u16,
        cover: tags.cover.clone(),
        date: tags.date_iso(),
        description: tags.description.clone(),
        chapters: tags.chapters.iter().map(|(start_ms, title)| crate::mp4_tags::Chapter { start_ms: *start_ms, title: title.clone() }).collect(),
        subtitles: if audio_only {
            Vec::new()
        } else {
            tags.subs
                .iter()
                .map(|s| crate::mp4_tags::Subtitle { language: remux::lang_t(&s.lang), name: s.name.clone(), cues: s.cues.clone() })
                .collect()
        },
        ..Default::default()
    };
    let ext = ext_of(path);
    let tmp = path.with_extension(format!("dx-tags.{ext}"));
    let _ = std::fs::remove_file(&tmp);
    match crate::mp4_tags::tag_file(path, &tmp, &t, audio_only) {
        Ok(_) => {}
        // A fragmented MP4 (DASH pieces joined) keeps sample positions the tagger can't move: rewritten as a plain
        // one first, by the remuxer.
        Err(crate::mp4_tags::Mp4TagError::NotPlain) => {
            let _ = std::fs::remove_file(&tmp);
            let plain = path.with_extension(format!("dx-plain.{ext}"));
            let tracks: Vec<(PathBuf, TrackInfo)> = demux::read(path)?.into_iter().map(|tr| (path.to_path_buf(), tr)).collect();
            let r = remux::write(&tracks, &plain)
                .and_then(|_| crate::mp4_tags::tag_file(&plain, &tmp, &t, audio_only).map(|_| ()).map_err(|e| format!("tagging: {e:?}")));
            let _ = std::fs::remove_file(&plain);
            r?;
        }
        Err(e) => return Err(format!("tagging: {e:?}")),
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn image_mime(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else {
        None
    }
}

/// Width and height of a PNG or a baseline/progressive JPEG.
fn image_size(b: &[u8]) -> (u32, u32) {
    if b.starts_with(b"\x89PNG") && b.len() >= 24 {
        return (u32::from_be_bytes([b[16], b[17], b[18], b[19]]), u32::from_be_bytes([b[20], b[21], b[22], b[23]]));
    }
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = b[i + 1];
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if (0xC0..=0xCF).contains(&m) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
            return (u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32, u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32);
        }
        i += 2 + len;
    }
    (0, 0)
}

/// A FLAC PICTURE block body (front cover), also the METADATA_BLOCK_PICTURE of Ogg files.
fn picture_block(img: &[u8]) -> Option<Vec<u8>> {
    let mime = image_mime(img)?;
    let (w, h) = image_size(img);
    let mut v = 3u32.to_be_bytes().to_vec();
    v.extend_from_slice(&(mime.len() as u32).to_be_bytes());
    v.extend_from_slice(mime.as_bytes());
    v.extend_from_slice(&0u32.to_be_bytes());
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&24u32.to_be_bytes());
    v.extend_from_slice(&0u32.to_be_bytes());
    v.extend_from_slice(&(img.len() as u32).to_be_bytes());
    v.extend_from_slice(img);
    Some(v)
}

fn base64(d: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(d.len().div_ceil(3) * 4);
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(A[(n >> 18) as usize & 63] as char);
        s.push(A[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { A[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { A[n as usize & 63] as char } else { '=' });
    }
    s
}

/// FLAC metadata blocks (with headers): the source's STREAMINFO and the rest, minus any old tags or pictures when
/// new ones are given, then a VORBIS_COMMENT and a PICTURE; the last-block flag on the last.
fn flac_blocks(src: &[u8], tags: Option<&Tags>) -> Vec<u8> {
    let mut blocks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut i = 0;
    while i + 4 <= src.len() {
        let ty = src[i] & 0x7F;
        let len = u32::from_be_bytes([0, src[i + 1], src[i + 2], src[i + 3]]) as usize;
        let body = src.get(i + 4..i + 4 + len).unwrap_or(&[]).to_vec();
        i += 4 + len;
        // Padding is dropped; old comments and pictures give way to new tags.
        if ty == 1 || (tags.is_some() && (ty == 4 || ty == 6)) {
            continue;
        }
        blocks.push((ty, body));
    }
    if let Some(t) = tags {
        let comments: Vec<(String, String)> = t.comments().into_iter().filter(|(k, _)| k != "METADATA_BLOCK_PICTURE").collect();
        blocks.push((4, ogg::comment_body("dx", &comments)));
        if let Some(p) = picture_block(&t.cover) {
            blocks.push((6, p));
        }
    }
    let mut out = Vec::new();
    let n = blocks.len();
    for (k, (ty, body)) in blocks.into_iter().enumerate() {
        out.push(ty | if k + 1 == n { 0x80 } else { 0 });
        out.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        out.extend(body);
    }
    out
}

/// A FLAC file's metadata blocks and its frames.
fn split_flac(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let b = b.strip_prefix(b"fLaC")?;
    let mut i = 0;
    loop {
        let h = *b.get(i)?;
        let len = u32::from_be_bytes([0, *b.get(i + 1)?, *b.get(i + 2)?, *b.get(i + 3)?]) as usize;
        i += 4 + len;
        if h & 0x80 != 0 {
            return Some((b.get(..i)?, b.get(i..)?));
        }
    }
}

/// An ID3v2.4 tag (UTF-8 text) for an MP3.
pub fn id3(t: &Tags) -> Vec<u8> {
    fn syncsafe(n: usize) -> [u8; 4] {
        [(n >> 21) as u8 & 0x7F, (n >> 14) as u8 & 0x7F, (n >> 7) as u8 & 0x7F, n as u8 & 0x7F]
    }
    let mut frames = Vec::new();
    let mut frame = |id: &[u8; 4], body: Vec<u8>| {
        frames.extend_from_slice(id);
        frames.extend_from_slice(&syncsafe(body.len()));
        frames.extend_from_slice(&[0, 0]);
        frames.extend(body);
    };
    let text = |s: &str| {
        let mut v = vec![3u8];
        v.extend_from_slice(s.as_bytes());
        v
    };
    for (id, v) in [(b"TIT2", &t.title), (b"TPE1", &t.artist), (b"TALB", &t.album)] {
        if !v.trim().is_empty() {
            frame(id, text(v));
        }
    }
    let date = t.date_iso();
    if !date.is_empty() {
        frame(b"TDRC", text(&date));
    }
    if t.track > 0 {
        let s = if t.track_total > 0 { format!("{}/{}", t.track, t.track_total) } else { t.track.to_string() };
        frame(b"TRCK", text(&s));
    }
    if !t.description.trim().is_empty() {
        let mut v = vec![3u8];
        v.extend_from_slice(b"eng");
        v.push(0);
        v.extend_from_slice(t.description.as_bytes());
        frame(b"COMM", v);
    }
    if !t.url.is_empty() {
        let mut v = vec![3u8];
        v.extend_from_slice(b"purl\0");
        v.extend_from_slice(t.url.as_bytes());
        frame(b"TXXX", v);
    }
    if let Some(mime) = image_mime(&t.cover) {
        let mut v = vec![0u8];
        v.extend_from_slice(mime.as_bytes());
        v.push(0);
        v.push(3);
        v.push(0);
        v.extend_from_slice(&t.cover);
        frame(b"APIC", v);
    }
    if frames.is_empty() {
        return Vec::new();
    }
    let mut h = b"ID3\x04\x00\x00".to_vec();
    h.extend_from_slice(&syncsafe(frames.len()));
    h.extend(frames);
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_and_quality() {
        assert_eq!(resolve("mp3", "webm").as_deref(), Some("mp3"));
        assert_eq!(resolve("webm>opus/mp3", "webm").as_deref(), Some("opus"));
        assert_eq!(resolve("webm>opus/mp3", "m4a").as_deref(), Some("mp3"));
        assert_eq!(resolve("webm>opus", "m4a"), None);
        assert!(check_format("best").is_ok() && check_format("webm>opus/mp3").is_ok() && check_format("ogg").is_err());
        assert_eq!(parse_quality("5").unwrap(), Quality::Vbr(5.0));
        assert_eq!(parse_quality("128K").unwrap(), Quality::Kbps(128));
        assert_eq!(parse_quality("192").unwrap(), Quality::Kbps(192));
        assert!(parse_quality("loud").is_err());
    }

    #[test]
    fn resampler_keeps_a_tone_and_the_length() {
        let n = 44_100;
        let tone: Vec<f32> = (0..n).map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 44_100.0).sin() * 0.5).collect();
        let mut r = Resampler::new(44_100, 48_000, 1);
        let mut out = Vec::new();
        for c in tone.chunks(1000) {
            out.extend(r.push(c));
        }
        out.extend(r.finish());
        assert_eq!(out.len(), 48_000);
        // Away from the edges, the output is the same tone at 48 kHz.
        let err = (1000..47_000).map(|i| (out[i] - (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin() * 0.5).abs()).fold(0.0f32, f32::max);
        assert!(err < 2e-3, "max error {err}");
    }

    #[test]
    fn base64_and_id3() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
        let t = Tags { title: "T".into(), ..Default::default() };
        let tag = id3(&t);
        assert_eq!(&tag[..3], b"ID3");
        assert_eq!(&tag[10..14], b"TIT2");
        assert!(id3(&Tags::default()).is_empty());
    }
}
