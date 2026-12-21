//! MPEG-TS (an HLS stream's segments, joined into one file) rewrapped into MP4 without re-encoding: H.264 video and
//! AAC audio, the pair nearly every HLS stream carries. Anything else (HEVC, AC-3, MP3) is left to the caller's
//! fallback.
//!
//! One pass over the file: the elementary streams are cut into samples and each sample is written to `mdat` as it
//! completes, so only the sample tables are kept in memory (a few bytes per sample), whatever the file's size. The
//! `moov` goes at the end. Video timing comes from the decode timestamps (with jumps at stream discontinuities
//! smoothed out), audio timing from its frame count; an edit list lines the two up where the stream started.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

type Res<T> = Result<T, String>;

const TS: usize = 188;
const VIDEO_SCALE: u32 = 90_000;
const MOVIE_SCALE: u32 = 1000;

// ---- bit reading for the SPS ----

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Res<u32> {
        let b = *self.d.get(self.pos / 8).ok_or("SPS ended early")?;
        let v = (b >> (7 - (self.pos % 8))) & 1;
        self.pos += 1;
        Ok(v as u32)
    }
    fn bits(&mut self, n: u32) -> Res<u32> {
        (0..n).try_fold(0u32, |a, _| Ok((a << 1) | self.bit()?))
    }
    fn ue(&mut self) -> Res<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err("bad SPS number".into());
            }
        }
        Ok((1u32 << zeros) - 1 + self.bits(zeros)?)
    }
    fn se(&mut self) -> Res<i32> {
        let k = self.ue()?;
        Ok(if k % 2 == 1 { k.div_ceil(2) as i32 } else { -((k / 2) as i32) })
    }
}

/// The NAL unit without its emulation-prevention bytes (`00 00 03` -> `00 00`).
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Width and height from an H.264 SPS (with cropping).
fn sps_size(sps: &[u8]) -> Res<(u32, u32)> {
    let d = unescape(sps);
    let mut r = Bits { d: &d, pos: 8 };
    let profile = r.bits(8)?;
    r.bits(16)?; // constraint flags + level
    r.ue()?; // seq_parameter_set_id
    let mut chroma = 1;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        chroma = r.ue()?;
        if chroma == 3 {
            r.bit()?;
        }
        r.ue()?;
        r.ue()?;
        r.bit()?;
        if r.bit()? == 1 {
            for i in 0..(if chroma == 3 { 12 } else { 8 }) {
                if r.bit()? == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + r.se()? + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num
    match r.ue()? {
        0 => {
            r.ue()?;
        }
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            for _ in 0..r.ue()? {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue()?; // max_num_ref_frames
    r.bit()?;
    let w_mbs = r.ue()? + 1;
    let h_units = r.ue()? + 1;
    let frame_mbs_only = r.bit()?;
    if frame_mbs_only == 0 {
        r.bit()?;
    }
    r.bit()?;
    let (mut cl, mut cr, mut ct, mut cb) = (0, 0, 0, 0);
    if r.bit()? == 1 {
        cl = r.ue()?;
        cr = r.ue()?;
        ct = r.ue()?;
        cb = r.ue()?;
    }
    let (ux, uy) = match chroma {
        0 => (1, 2 - frame_mbs_only),
        1 => (2, 2 * (2 - frame_mbs_only)),
        2 => (2, 2 - frame_mbs_only),
        _ => (1, 2 - frame_mbs_only),
    };
    let w = w_mbs * 16 - ux * (cl + cr);
    let h = (2 - frame_mbs_only) * h_units * 16 - uy * (ct + cb);
    Ok((w, h))
}

/// Annex B NAL units of an access unit.
#[cfg(test)]
fn nal_units(d: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= d.len() {
        if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).map(|n| n - 3).unwrap_or(d.len());
        // A 4-byte start code leaves a zero before the next unit.
        while e > s && d[e - 1] == 0 {
            e -= 1;
        }
        if e > s {
            out.push(&d[s..e]);
        }
    }
    out
}

// ---- sample tables ----

#[derive(Default)]
struct Track {
    offsets: Vec<u64>,
    sizes: Vec<u32>,
    /// Decode times in the track's timescale (video: adjusted for discontinuities).
    dts: Vec<u64>,
    /// Composition offsets (PTS - DTS), video only.
    cts: Vec<i64>,
    sync: Vec<u32>,
    first_pts: Option<u64>,
}

struct Video {
    t: Track,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    /// Shift applied after a discontinuity so decode times keep rising smoothly.
    shift: i64,
    last_raw_dts: Option<u64>,
    last_dur: u64,
    /// Annex B bytes not yet cut into NAL units: a PES may end in the middle of one.
    es: Vec<u8>,
    /// Stream offset of `es[0]`.
    es_base: u64,
    /// Where each PES started in the stream, with its (PTS, DTS) until a frame takes them.
    marks: std::collections::VecDeque<(u64, Option<(u64, u64)>)>,
    /// The frame being read, written once the next one starts.
    cur: Option<Au>,
}

/// One access unit: AVCC bytes, whether it holds an IDR slice / any slice, its decode time and composition offset.
struct Au {
    data: Vec<u8>,
    key: bool,
    vcl: bool,
    dts: u64,
    cts: i64,
}

struct Audio {
    t: Track,
    /// ADTS: (profile, frequency index, channels) of the first frame.
    config: Option<(u8, u8, u8)>,
    rate: u32,
    pending: Vec<u8>,
    frames: u64,
}

const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// Unwraps a 33-bit timestamp against the last one seen.
fn unwrap(ts: u64, last: &mut Option<u64>) -> u64 {
    let full = match *last {
        None => ts,
        Some(prev) => {
            let base = prev & !((1u64 << 33) - 1);
            let mut c = base | ts;
            if c + (1 << 32) < prev {
                c += 1 << 33;
            } else if c > prev + (1 << 32) && c >= (1 << 33) {
                c -= 1 << 33;
            }
            c
        }
    };
    *last = Some(full);
    full
}

fn pes_ts(b: &[u8]) -> u64 {
    (((b[0] as u64 >> 1) & 0x07) << 30) | ((b[1] as u64) << 22) | (((b[2] as u64) >> 1) << 15) | ((b[3] as u64) << 7) | ((b[4] as u64) >> 1)
}

/// The PES payload and its PTS/DTS.
fn parse_pes(p: &[u8]) -> Option<(&[u8], Option<u64>, Option<u64>)> {
    if p.len() < 9 || p[0] != 0 || p[1] != 0 || p[2] != 1 {
        return None;
    }
    let flags = p[7] >> 6;
    let hlen = p[8] as usize;
    let body = p.get(9 + hlen..)?;
    let pts = (flags & 2 != 0 && p.len() >= 14).then(|| pes_ts(&p[9..14]));
    let dts = (flags == 3 && p.len() >= 19).then(|| pes_ts(&p[14..19]));
    Some((body, pts, dts))
}

struct Out {
    w: BufWriter<File>,
    pos: u64,
}

impl Out {
    fn put(&mut self, b: &[u8]) -> Res<u64> {
        let at = self.pos;
        self.w.write_all(b).map_err(|e| e.to_string())?;
        self.pos += b.len() as u64;
        Ok(at)
    }
}

impl Video {
    fn new() -> Video {
        Video { t: Track::default(), sps: None, pps: None, shift: 0, last_raw_dts: None, last_dur: 3000, es: Vec::new(), es_base: 0, marks: Default::default(), cur: None }
    }

    /// A video PES: its bytes join the stream, and the NAL units completed so far are placed in frames.
    fn pes(&mut self, out: &mut Out, payload: &[u8], pts: Option<u64>, dts: Option<u64>, last_pts: &mut Option<u64>, last_dts: &mut Option<u64>) -> Res<()> {
        let at = self.es_base + self.es.len() as u64;
        let ts = pts.map(|p| {
            let p = unwrap(p, last_pts);
            (p, dts.map(|d| unwrap(d, last_dts)).unwrap_or(p))
        });
        self.marks.push_back((at, ts));
        self.es.extend_from_slice(payload);
        self.drain(out, false)
    }

    /// Cuts complete NAL units off the front of `es` (all of it at the end of the stream).
    fn drain(&mut self, out: &mut Out, eof: bool) -> Res<()> {
        let es = std::mem::take(&mut self.es);
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= es.len() {
            if es[i] == 0 && es[i + 1] == 0 && es[i + 2] == 1 {
                starts.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        // The last unit is complete only at the end of the stream; it stays (with its start code) otherwise.
        let complete = if eof { starts.len() } else { starts.len().saturating_sub(1) };
        for k in 0..complete {
            let s = starts[k];
            let mut e = starts.get(k + 1).map(|n| n - 3).unwrap_or(es.len());
            // Zeros before a start code belong to it (a 4-byte start code, trailing_zero_8bits).
            while e > s && es[e - 1] == 0 {
                e -= 1;
            }
            if e > s {
                self.nal(out, self.es_base + s as u64, &es[s..e])?;
            }
        }
        let keep = if eof { es.len() } else { starts.get(complete).map(|s| s - 3).unwrap_or(es.len().saturating_sub(2)) };
        self.es_base += keep as u64;
        self.es = es[keep..].to_vec();
        Ok(())
    }

    /// One NAL unit at stream offset `at`: starts a new frame where H.264 says one begins (7.4.1.2.3).
    fn nal(&mut self, out: &mut Out, at: u64, nal: &[u8]) -> Res<()> {
        let ty = nal[0] & 0x1f;
        let vcl = matches!(ty, 1..=5);
        let in_frame = self.cur.as_ref().is_some_and(|c| c.vcl);
        let first_slice = vcl && nal.get(1).is_some_and(|b| b & 0x80 != 0);
        let begins = self.cur.is_none() || ty == 9 || (in_frame && (matches!(ty, 6..=8 | 14..=18) || first_slice));
        if begins {
            self.finish(out)?;
            self.begin(at);
        }
        let cur = self.cur.as_mut().unwrap();
        match ty {
            9 => return Ok(()),
            7 => {
                self.sps.get_or_insert_with(|| nal.to_vec());
                return Ok(());
            }
            8 => {
                self.pps.get_or_insert_with(|| nal.to_vec());
                return Ok(());
            }
            5 => cur.key = true,
            _ => {}
        }
        cur.vcl |= vcl;
        cur.data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        cur.data.extend_from_slice(nal);
        Ok(())
    }

    /// Opens a frame that starts at stream offset `at`, timed by the PES it starts in (or right after the last).
    fn begin(&mut self, at: u64) {
        while self.marks.len() > 1 && self.marks[1].0 <= at {
            self.marks.pop_front();
        }
        let ts = self.marks.front_mut().filter(|m| m.0 <= at).and_then(|m| m.1.take());
        let prev = self.t.dts.last().copied();
        let (dts, cts) = match ts {
            None => (prev.map(|p| p + self.last_dur.max(1)).unwrap_or(0), 0),
            Some((pts, raw)) => {
                self.t.first_pts.get_or_insert(pts);
                // Decode time on a smooth line: a step backwards or of more than 10 s is a discontinuity.
                let mut d = (raw as i64 + self.shift).max(0) as u64;
                if let (Some(prev_raw), Some(prev)) = (self.last_raw_dts, prev) {
                    let step = raw as i64 - prev_raw as i64;
                    if step <= 0 || step > 10 * VIDEO_SCALE as i64 {
                        let want = prev + self.last_dur.max(1);
                        self.shift = want as i64 - raw as i64;
                        d = want;
                    } else {
                        self.last_dur = d.saturating_sub(prev).max(1);
                    }
                }
                self.last_raw_dts = Some(raw);
                (d, pts as i64 - raw as i64)
            }
        };
        self.cur = Some(Au { data: Vec::new(), key: false, vcl: false, dts, cts });
    }

    /// Writes the frame being read (one without a slice is dropped).
    fn finish(&mut self, out: &mut Out) -> Res<()> {
        let Some(au) = self.cur.take() else { return Ok(()) };
        if !au.vcl || au.data.is_empty() {
            return Ok(());
        }
        let at = out.put(&au.data)?;
        if au.key {
            self.t.sync.push(self.t.sizes.len() as u32 + 1);
        }
        self.t.offsets.push(at);
        self.t.sizes.push(au.data.len() as u32);
        self.t.dts.push(au.dts);
        self.t.cts.push(au.cts);
        Ok(())
    }
}

impl Audio {
    fn pes(&mut self, out: &mut Out, payload: &[u8], pts: Option<u64>, last_pts: &mut Option<u64>) -> Res<()> {
        if let Some(p) = pts {
            let p = unwrap(p, last_pts);
            self.t.first_pts.get_or_insert(p);
        }
        self.pending.extend_from_slice(payload);
        let mut i = 0;
        while i + 7 <= self.pending.len() {
            let h = &self.pending[i..];
            if h[0] != 0xFF || h[1] & 0xF0 != 0xF0 {
                i += 1;
                continue;
            }
            let protection_absent = h[1] & 1;
            let profile = h[2] >> 6;
            let freq = (h[2] >> 2) & 0x0F;
            let ch = ((h[2] & 1) << 2) | (h[3] >> 6);
            let len = (((h[3] & 3) as usize) << 11) | ((h[4] as usize) << 3) | ((h[5] as usize) >> 5);
            let hdr = if protection_absent == 1 { 7 } else { 9 };
            if len < hdr || freq as usize >= RATES.len() {
                i += 1;
                continue;
            }
            if i + len > self.pending.len() {
                break;
            }
            if self.config.is_none() {
                self.config = Some((profile, freq, ch));
                self.rate = RATES[freq as usize];
            }
            let frame = self.pending[i + hdr..i + len].to_vec();
            let at = out.put(&frame)?;
            self.t.offsets.push(at);
            self.t.sizes.push(frame.len() as u32);
            self.t.dts.push(self.frames * 1024);
            self.frames += 1;
            i += len;
        }
        self.pending.drain(..i);
        Ok(())
    }
}

// ---- boxes ----

fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + body.len());
    v.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    v.extend_from_slice(typ);
    v.extend_from_slice(body);
    v
}

fn fullbox(typ: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = vec![version, (flags >> 16) as u8, (flags >> 8) as u8, flags as u8];
    b.extend_from_slice(body);
    bx(typ, &b)
}

fn u32b(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

fn stbl(t: &Track, durations: &[u32], sample_entry: Vec<u8>, video: bool) -> Vec<u8> {
    let mut stbl = fullbox(b"stsd", 0, 0, &[&u32b(1)[..], &sample_entry].concat());
    // stts: run lengths of equal durations.
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &d in durations {
        match runs.last_mut() {
            Some((n, dd)) if *dd == d => *n += 1,
            _ => runs.push((1, d)),
        }
    }
    let mut b = u32b(runs.len() as u32).to_vec();
    for (n, d) in &runs {
        b.extend_from_slice(&u32b(*n));
        b.extend_from_slice(&u32b(*d));
    }
    stbl.extend(fullbox(b"stts", 0, 0, &b));
    if video && t.cts.iter().any(|c| *c != 0) {
        let mut runs: Vec<(u32, i64)> = Vec::new();
        for &c in &t.cts {
            match runs.last_mut() {
                Some((n, cc)) if *cc == c => *n += 1,
                _ => runs.push((1, c)),
            }
        }
        let mut b = u32b(runs.len() as u32).to_vec();
        for (n, c) in &runs {
            b.extend_from_slice(&u32b(*n));
            b.extend_from_slice(&(*c as i32).to_be_bytes());
        }
        // Version 1: signed offsets.
        stbl.extend(fullbox(b"ctts", 1, 0, &b));
    }
    if video && !t.sync.is_empty() && t.sync.len() < t.sizes.len() {
        let mut b = u32b(t.sync.len() as u32).to_vec();
        for s in &t.sync {
            b.extend_from_slice(&u32b(*s));
        }
        stbl.extend(fullbox(b"stss", 0, 0, &b));
    }
    // One sample per chunk.
    stbl.extend(fullbox(b"stsc", 0, 0, &[u32b(1), u32b(1), u32b(1), u32b(1)].concat()));
    let mut b = [u32b(0), u32b(t.sizes.len() as u32)].concat();
    for s in &t.sizes {
        b.extend_from_slice(&u32b(*s));
    }
    stbl.extend(fullbox(b"stsz", 0, 0, &b));
    if t.offsets.last().is_some_and(|o| *o > u32::MAX as u64) {
        let mut b = u32b(t.offsets.len() as u32).to_vec();
        for o in &t.offsets {
            b.extend_from_slice(&o.to_be_bytes());
        }
        stbl.extend(fullbox(b"co64", 0, 0, &b));
    } else {
        let mut b = u32b(t.offsets.len() as u32).to_vec();
        for o in &t.offsets {
            b.extend_from_slice(&u32b(*o as u32));
        }
        stbl.extend(fullbox(b"stco", 0, 0, &b));
    }
    bx(b"stbl", &stbl)
}

/// `v` in the track's timescale `scale`, in the movie timescale, rounded up (so an edit never cuts the last sample).
fn to_movie(v: u64, scale: u32) -> u64 {
    (v * MOVIE_SCALE as u64).div_ceil(scale as u64)
}

/// A track: `delay` (movie timescale) of nothing first, then `shown` of the media (track timescale) from `media_start`.
#[allow(clippy::too_many_arguments)]
fn trak(id: u32, scale: u32, media_dur: u64, shown: u64, delay: u64, media_start: u64, handler: &[u8; 4], minf_head: Vec<u8>, stbl: Vec<u8>, size: Option<(u32, u32)>) -> Vec<u8> {
    let movie_dur = to_movie(shown, scale);
    let mut tkhd = Vec::new();
    tkhd.extend_from_slice(&[0u8; 8]); // creation, modification
    tkhd.extend_from_slice(&u32b(id));
    tkhd.extend_from_slice(&[0u8; 4]);
    tkhd.extend_from_slice(&u32b((movie_dur + delay) as u32));
    tkhd.extend_from_slice(&[0u8; 8]);
    tkhd.extend_from_slice(&[0, 0, 0, 0]); // layer, alternate group
    tkhd.extend_from_slice(&[if size.is_none() { 1 } else { 0 }, 0, 0, 0]); // volume, reserved
    for m in MATRIX {
        tkhd.extend_from_slice(&u32b(m));
    }
    let (w, h) = size.unwrap_or((0, 0));
    tkhd.extend_from_slice(&u32b(w << 16));
    tkhd.extend_from_slice(&u32b(h << 16));
    let mut out = fullbox(b"tkhd", 0, 3, &tkhd);

    let mut elst = Vec::new();
    let n = if delay > 0 { 2 } else { 1 };
    elst.extend_from_slice(&u32b(n));
    if delay > 0 {
        elst.extend_from_slice(&u32b(delay as u32));
        elst.extend_from_slice(&(-1i32).to_be_bytes());
        elst.extend_from_slice(&u32b(0x10000));
    }
    elst.extend_from_slice(&u32b(movie_dur as u32));
    elst.extend_from_slice(&u32b(media_start as u32));
    elst.extend_from_slice(&u32b(0x10000));
    out.extend(bx(b"edts", &fullbox(b"elst", 0, 0, &elst)));

    let mut mdhd = vec![0u8; 8];
    mdhd.extend_from_slice(&u32b(scale));
    mdhd.extend_from_slice(&u32b(media_dur as u32));
    mdhd.extend_from_slice(&[0x55, 0xC4, 0, 0]); // "und"
    let mut hdlr = vec![0u8; 4];
    hdlr.extend_from_slice(handler);
    hdlr.extend_from_slice(&[0u8; 12]);
    hdlr.extend_from_slice(if size.is_some() { b"VideoHandler\0" } else { b"SoundHandler\0" });
    let dinf = bx(b"dinf", &fullbox(b"dref", 0, 0, &[&u32b(1)[..], &fullbox(b"url ", 0, 1, &[])].concat()));
    let minf = bx(b"minf", &[minf_head, dinf, stbl].concat());
    let mdia = bx(b"mdia", &[fullbox(b"mdhd", 0, 0, &mdhd), fullbox(b"hdlr", 0, 0, &hdlr), minf].concat());
    out.extend(mdia);
    bx(b"trak", &out)
}

fn avc1(sps: &[u8], pps: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1);
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);
    let mut b = vec![0u8; 6];
    b.extend_from_slice(&[0, 1]); // data reference index
    b.extend_from_slice(&[0u8; 16]);
    b.extend_from_slice(&(w as u16).to_be_bytes());
    b.extend_from_slice(&(h as u16).to_be_bytes());
    b.extend_from_slice(&u32b(0x0048_0000));
    b.extend_from_slice(&u32b(0x0048_0000));
    b.extend_from_slice(&[0u8; 4]);
    b.extend_from_slice(&[0, 1]); // frame count
    b.extend_from_slice(&[0u8; 32]); // compressor name
    b.extend_from_slice(&[0, 0x18, 0xFF, 0xFF]);
    b.extend(bx(b"avcC", &avcc));
    bx(b"avc1", &b)
}

fn mp4a(profile: u8, freq: u8, ch: u8, rate: u32) -> Vec<u8> {
    let object = profile + 1;
    let asc = [(object << 3) | (freq >> 1), ((freq & 1) << 7) | (ch << 3)];
    let desc = |tag: u8, body: &[u8]| {
        let mut v = vec![tag, 0x80, 0x80, 0x80, body.len() as u8];
        v.extend_from_slice(body);
        v
    };
    let dsi = desc(5, &asc);
    let mut dcd = vec![0x40, 0x15, 0, 0, 0];
    dcd.extend_from_slice(&u32b(0));
    dcd.extend_from_slice(&u32b(0));
    dcd.extend(dsi);
    let mut es = vec![0, 1, 0];
    es.extend(desc(4, &dcd));
    es.extend(desc(6, &[2]));
    let esds = fullbox(b"esds", 0, 0, &desc(3, &es));
    let mut b = vec![0u8; 6];
    b.extend_from_slice(&[0, 1]);
    b.extend_from_slice(&[0u8; 8]);
    b.extend_from_slice(&(ch.max(1) as u16).to_be_bytes());
    b.extend_from_slice(&[0, 16, 0, 0, 0, 0]);
    b.extend_from_slice(&u32b(rate.min(65535) << 16));
    b.extend(esds);
    bx(b"mp4a", &b)
}

/// Rewraps the TS file `input` (H.264 and/or AAC) into the MP4 `out`.
pub fn remux(input: &Path, out_path: &Path) -> Res<()> {
    let mut r = BufReader::with_capacity(1 << 20, File::open(input).map_err(|e| format!("{}: {e}", input.display()))?);
    let tmp = out_path.with_extension("mux.tmp");
    let mut out = Out { w: BufWriter::with_capacity(1 << 20, File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?), pos: 0 };
    let ftyp = bx(b"ftyp", &[&b"isom"[..], &u32b(512), b"isom", b"iso2", b"avc1", b"mp41"].concat());
    out.put(&ftyp)?;
    // mdat with a 64-bit size, filled in at the end.
    let mdat_at = out.put(&[0, 0, 0, 1, b'm', b'd', b'a', b't', 0, 0, 0, 0, 0, 0, 0, 0])?;

    let (mut pmt_pid, mut vpid, mut apid) = (None::<u16>, None::<u16>, None::<u16>);
    let mut unsupported: Vec<u8> = Vec::new();
    let mut video = Video::new();
    let mut audio = Audio { t: Track::default(), config: None, rate: 48000, pending: Vec::new(), frames: 0 };
    let (mut vbuf, mut abuf): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let (mut v_last_pts, mut v_last_dts, mut a_last_pts) = (None, None, None);
    let mut pkt = [0u8; TS];
    let mut synced = false;

    let flush_video = |buf: &mut Vec<u8>, video: &mut Video, out: &mut Out, lp: &mut Option<u64>, ld: &mut Option<u64>| -> Res<()> {
        if let Some((body, pts, dts)) = parse_pes(buf) {
            let body = body.to_vec();
            video.pes(out, &body, pts, dts, lp, ld)?;
        }
        buf.clear();
        Ok(())
    };
    let flush_audio = |buf: &mut Vec<u8>, audio: &mut Audio, out: &mut Out, lp: &mut Option<u64>| -> Res<()> {
        if let Some((body, pts, _)) = parse_pes(buf) {
            let body = body.to_vec();
            audio.pes(out, &body, pts, lp)?;
        }
        buf.clear();
        Ok(())
    };

    loop {
        match r.read_exact(&mut pkt) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.to_string()),
        }
        if pkt[0] != 0x47 {
            // Lost sync (a truncated segment): find the next sync byte.
            if !synced {
                return Err("not an MPEG-TS file".into());
            }
            let mut one = [0u8; 1];
            loop {
                if r.read_exact(&mut one).is_err() {
                    break;
                }
                if one[0] == 0x47 {
                    pkt[0] = 0x47;
                    if r.read_exact(&mut pkt[1..]).is_err() {
                        break;
                    }
                    break;
                }
            }
            if pkt[0] != 0x47 {
                break;
            }
        }
        synced = true;
        let pusi = pkt[1] & 0x40 != 0;
        let pid = (((pkt[1] & 0x1F) as u16) << 8) | pkt[2] as u16;
        let afc = (pkt[3] >> 4) & 3;
        let mut off = 4;
        if afc == 2 || afc == 3 {
            off += 1 + pkt[4] as usize;
        }
        if afc == 2 || off >= TS {
            continue;
        }
        let payload = &pkt[off..];
        if pid == 0 && pusi {
            // PAT: the first program's PMT.
            let p = &payload[1 + payload[0] as usize..];
            if p.len() >= 12 {
                pmt_pid = Some((((p[10] & 0x1F) as u16) << 8) | p[11] as u16);
            }
            continue;
        }
        if Some(pid) == pmt_pid && pusi && vpid.is_none() && apid.is_none() {
            let p = &payload[1 + payload[0] as usize..];
            if p.len() < 12 {
                continue;
            }
            let section_len = ((((p[1] & 0x0F) as usize) << 8) | p[2] as usize).min(p.len() - 3);
            let info_len = (((p[10] & 0x0F) as usize) << 8) | p[11] as usize;
            let mut i = 12 + info_len;
            let end = 3 + section_len - 4;
            while i + 5 <= end {
                let st = p[i];
                let epid = (((p[i + 1] & 0x1F) as u16) << 8) | p[i + 2] as u16;
                let es_len = (((p[i + 3] & 0x0F) as usize) << 8) | p[i + 4] as usize;
                match st {
                    0x1B if vpid.is_none() => vpid = Some(epid),
                    0x0F if apid.is_none() => apid = Some(epid),
                    // Video or audio this rewrap doesn't carry (HEVC 0x24, MP3 0x03/0x04, AC-3 0x81, ...).
                    0x24 | 0x02 | 0x03 | 0x04 | 0x81 | 0x87 | 0x11 => unsupported.push(st),
                    _ => {}
                }
                i += 5 + es_len;
            }
            if vpid.is_none() && apid.is_none() {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("the stream's codecs (types {unsupported:02x?}) aren't rewrapped in Rust"));
            }
            continue;
        }
        if Some(pid) == vpid {
            if pusi && !vbuf.is_empty() {
                flush_video(&mut vbuf, &mut video, &mut out, &mut v_last_pts, &mut v_last_dts)?;
            }
            if pusi || !vbuf.is_empty() {
                vbuf.extend_from_slice(payload);
            }
        } else if Some(pid) == apid {
            if pusi && !abuf.is_empty() {
                flush_audio(&mut abuf, &mut audio, &mut out, &mut a_last_pts)?;
            }
            if pusi || !abuf.is_empty() {
                abuf.extend_from_slice(payload);
            }
        }
    }
    if !vbuf.is_empty() {
        flush_video(&mut vbuf, &mut video, &mut out, &mut v_last_pts, &mut v_last_dts)?;
    }
    if !abuf.is_empty() {
        flush_audio(&mut abuf, &mut audio, &mut out, &mut a_last_pts)?;
    }
    video.drain(&mut out, true)?;
    video.finish(&mut out)?;
    if !unsupported.is_empty() && (vpid.is_none() || apid.is_none()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("the stream carries a codec (types {unsupported:02x?}) that isn't rewrapped in Rust"));
    }
    let has_video = !video.t.sizes.is_empty();
    let has_audio = !audio.t.sizes.is_empty();
    if !has_video && !has_audio {
        let _ = std::fs::remove_file(&tmp);
        return Err("no H.264 or AAC samples in the stream".into());
    }
    let mdat_end = out.pos;

    // Where each track starts, relative to the earlier of the two (in the movie timescale).
    let starts = [video.t.first_pts.filter(|_| has_video), audio.t.first_pts.filter(|_| has_audio)];
    let base = starts.iter().flatten().min().copied().unwrap_or(0);
    let delay = |p: Option<u64>| p.map(|p| (p - base) * MOVIE_SCALE as u64 / 90_000).unwrap_or(0);

    let mut traks = Vec::new();
    let mut movie_dur = 0u64;
    let mut next_id = 1;
    if has_video {
        let (Some(sps), Some(pps)) = (&video.sps, &video.pps) else {
            let _ = std::fs::remove_file(&tmp);
            return Err("H.264 stream without SPS/PPS".into());
        };
        let (w, h) = sps_size(sps)?;
        let t = &video.t;
        let mut durs: Vec<u32> = t.dts.windows(2).map(|p| p[1].saturating_sub(p[0]).max(1) as u32).collect();
        durs.push(durs.last().copied().unwrap_or(3000));
        let media_dur: u64 = durs.iter().map(|d| *d as u64).sum();
        // What is shown runs from the earliest composition time to the end of the latest frame (B-frames reorder);
        // the edit starts there.
        let t0 = t.dts[0] as i64;
        let comp = |i: usize| t.dts[i] as i64 - t0 + t.cts[i];
        let start = (0..t.dts.len()).map(comp).min().unwrap_or(0).max(0) as u64;
        let end = (0..t.dts.len()).map(|i| comp(i) + durs[i] as i64).max().unwrap_or(0).max(0) as u64;
        let shown = end.saturating_sub(start);
        let d = delay(t.first_pts);
        let vmhd = fullbox(b"vmhd", 0, 1, &[0u8; 8]);
        traks.push(trak(next_id, VIDEO_SCALE, media_dur, shown, d, start, b"vide", vmhd, stbl(t, &durs, avc1(sps, pps, w, h), true), Some((w, h))));
        movie_dur = movie_dur.max(d + to_movie(shown, VIDEO_SCALE));
        next_id += 1;
    }
    if has_audio {
        let (profile, freq, ch) = audio.config.unwrap_or((1, 3, 2));
        let t = &audio.t;
        let durs = vec![1024u32; t.sizes.len()];
        let media_dur = 1024 * t.sizes.len() as u64;
        let d = delay(t.first_pts);
        let smhd = fullbox(b"smhd", 0, 0, &[0u8; 4]);
        traks.push(trak(next_id, audio.rate, media_dur, media_dur, d, 0, b"soun", smhd, stbl(t, &durs, mp4a(profile, freq, ch, audio.rate), false), None));
        movie_dur = movie_dur.max(d + to_movie(media_dur, audio.rate));
        next_id += 1;
    }
    let mut mvhd = vec![0u8; 8];
    mvhd.extend_from_slice(&u32b(MOVIE_SCALE));
    mvhd.extend_from_slice(&u32b(movie_dur as u32));
    mvhd.extend_from_slice(&u32b(0x10000)); // rate
    mvhd.extend_from_slice(&[1, 0, 0, 0]); // volume, reserved
    mvhd.extend_from_slice(&[0u8; 8]);
    for m in MATRIX {
        mvhd.extend_from_slice(&u32b(m));
    }
    mvhd.extend_from_slice(&[0u8; 24]);
    mvhd.extend_from_slice(&u32b(next_id));
    let moov = bx(b"moov", &[fullbox(b"mvhd", 0, 0, &mvhd), traks.concat()].concat());
    out.put(&moov)?;
    out.w.flush().map_err(|e| e.to_string())?;
    let mut f = out.w.into_inner().map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(mdat_at + 8)).map_err(|e| e.to_string())?;
    f.write_all(&(mdat_end - mdat_at).to_be_bytes()).map_err(|e| e.to_string())?;
    f.flush().map_err(|e| e.to_string())?;
    drop(f);
    std::fs::rename(&tmp, out_path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Whether `path` starts like an MPEG-TS file (sync bytes 188 bytes apart).
pub fn is_ts(path: &Path) -> bool {
    let mut b = [0u8; TS * 2 + 1];
    File::open(path).and_then(|mut f| f.read_exact(&mut b)).is_ok() && b[0] == 0x47 && b[TS] == 0x47 && b[2 * TS] == 0x47
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb_and_sps() {
        // 1280x720 High profile SPS (from an x264 stream).
        let sps = [0x67, 0x64, 0x00, 0x1f, 0xac, 0xd9, 0x40, 0x50, 0x05, 0xbb, 0x01, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0xc0, 0xf1, 0x83, 0x19, 0x60];
        assert_eq!(sps_size(&sps).unwrap(), (1280, 720));
        assert_eq!(unescape(&[0, 0, 3, 1, 0, 0, 3]), vec![0, 0, 1, 0, 0]);
    }

    #[test]
    fn timestamps_unwrap_past_33_bits() {
        let mut last = None;
        assert_eq!(unwrap((1 << 33) - 10, &mut last), (1 << 33) - 10);
        assert_eq!(unwrap(5, &mut last), (1 << 33) + 5);
    }

    /// A slice cut across two PES (the second starts with its tail, before the delimiter) stays one frame.
    #[test]
    fn frames_span_pes_boundaries() {
        let tmp = std::env::temp_dir().join(format!("dx-ts-test-{}", std::process::id()));
        let mut out = Out { w: BufWriter::new(File::create(&tmp).unwrap()), pos: 0 };
        let mut v = Video::new();
        let (mut lp, mut ld) = (None, None);
        v.pes(&mut out, &[0, 0, 0, 1, 0x09, 0xf0, 0, 0, 1, 0x65, 0x88, 0xAA], Some(1000), None, &mut lp, &mut ld).unwrap();
        v.pes(&mut out, &[0xBB, 0xCC, 0, 0, 1, 0x09, 0xf0, 0, 0, 1, 0x41, 0x9A, 0x11], Some(4000), None, &mut lp, &mut ld).unwrap();
        v.drain(&mut out, true).unwrap();
        v.finish(&mut out).unwrap();
        assert_eq!(v.t.sizes, vec![4 + 5, 4 + 3]);
        assert_eq!(v.t.sync, vec![1]);
        assert_eq!(v.t.dts, vec![1000, 4000]);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn nal_split() {
        let d = [0, 0, 0, 1, 0x09, 0xf0, 0, 0, 1, 0x65, 1, 2, 0, 0, 0, 1, 0x41, 9];
        let n = nal_units(&d);
        assert_eq!(n, vec![&[0x09, 0xf0][..], &[0x65, 1, 2][..], &[0x41, 9][..]]);
    }
}
