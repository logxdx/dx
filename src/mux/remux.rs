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
    if tracks.iter().all(|(_, t)| t.samples.is_empty()) {
        return Err("nothing to write: no samples".into());
    }
    let ext = out.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let tmp = out.with_extension(format!("{ext}.mux.tmp"));
    let r = match ext.as_str() {
        "mp4" | "m4a" | "m4v" | "mov" => write_mp4(tracks, &tmp),
        "mkv" | "mka" => write_mkv(tracks, &tmp, false),
        "webm" => write_mkv(tracks, &tmp, true),
        e => Err(format!("can't write .{e} (mp4, m4a, mkv, mka or webm)")),
    };
    match r {
        Ok(()) => std::fs::rename(&tmp, out).map_err(|e| format!("{}: {e}", out.display())),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Seconds at which each track's first shown frame appears, relative to the earliest of them.
fn offsets(tracks: &[(PathBuf, TrackInfo)]) -> Vec<f64> {
    let firsts: Vec<f64> = tracks.iter().map(|(_, t)| t.first_shown_secs()).collect();
    let min = firsts.iter().cloned().fold(f64::INFINITY, f64::min);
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
    }
}

fn track_entry(n: u64, t: &TrackInfo) -> Res<Vec<u8>> {
    let mut b = el_uint(0xD7, n);
    b.extend(el_uint(0x73C5, 0x6478_0000_0000 + n));
    b.extend(el_uint(0x83, if t.is_video() { 1 } else { 2 }));
    b.extend(el_uint(0x9C, 0));
    if let Some(l) = &t.lang {
        b.extend(el(0x22B59C, l.as_bytes()));
    }
    b.extend(el(0x86, codec_id(t.codec).as_bytes()));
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
    } else {
        b.extend(el(0xE1, &[el_float(0xB5, t.rate as f64), el_uint(0x9F, t.channels.max(1) as u64)].concat()));
    }
    Ok(el(0xAE, &b))
}

const RESERVED: usize = 96;

fn write_mkv(tracks: &[(PathBuf, TrackInfo)], tmp: &Path, webm: bool) -> Res<()> {
    if webm {
        if let Some((_, t)) = tracks.iter().find(|(_, t)| !t.codec.in_webm()) {
            return Err(format!("{} can't go in a WebM (use .mkv)", t.codec.name()));
        }
    }
    let entries: Vec<u8> = tracks.iter().enumerate().map(|(i, (_, t))| track_entry(i as u64 + 1, t)).collect::<Res<Vec<_>>>()?.concat();
    let (mut srcs, src_of) = sources(tracks)?;
    let mut o = Out::create(tmp)?;
    let doc = if webm { "webm" } else { "matroska" };
    let header = [el_uint(0x4286, 1), el_uint(0x42F7, 1), el_uint(0x42F2, 4), el_uint(0x42F3, 8), el(0x4282, doc.as_bytes()), el_uint(0x4287, 4), el_uint(0x4285, 2)].concat();
    o.put(&el(0x1A45DFA3, &header))?;
    let seg_size_at = o.put(&[0x18, 0x53, 0x80, 0x67, 0x01, 0, 0, 0, 0, 0, 0, 0])? + 4;
    let seg = seg_size_at + 8;
    let seek_at = o.put(&vec![0u8; RESERVED])?;
    let info_body = [el_uint(0x2AD7B1, 1_000_000), el(0x4D80, b"dx"), el(0x5741, b"dx"), el_float(0x4489, 0.0)].concat();
    let info_at = o.put(&el(0x1549A966, &info_body))?;
    // The Duration float is the last 8 bytes of Info.
    let duration_at = info_at + el(0x1549A966, &info_body).len() as u64 - 8;
    let tracks_at = o.put(&el(0x1654AE6B, &entries))?;

    // Block times in milliseconds. Audio keeps its codec delay in the stream (CodecDelay says to drop it), video
    // starts where its edit says; anything before zero moves every track later together.
    let offs = offsets(tracks);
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
    if let Some(c) = cues_at {
        sh.extend(seek(0x1C53BB6B, c));
    }
    let mut sh = el(0x114D9B74, &sh);
    let rest = RESERVED - sh.len();
    sh.extend_from_slice(&[0xEC, 0x80 | (rest - 2) as u8]);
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
