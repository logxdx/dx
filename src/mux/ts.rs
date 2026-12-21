//! MPEG-TS (an HLS stream's segments, joined into one file) rewrapped into MP4 without re-encoding. Video: H.264 or
//! HEVC. Audio: AAC (ADTS), MP3/MP2, AC-3 or E-AC-3. That covers what HLS and broadcast streams carry; anything else
//! (MPEG-2 video, LATM audio) returns an error and the caller keeps the `.ts`.
//!
//! One pass over the file: the elementary streams are cut into samples and each sample is written to `mdat` as it
//! completes, so only the sample tables are kept in memory (a few bytes per sample), whatever the file's size. The
//! `moov` goes at the end. Video is read as one Annex B stream across PES boundaries (muxers split slices across PES)
//! and cut into frames at access-unit boundaries; its timing comes from the decode timestamps (jumps at stream
//! discontinuities smoothed out), audio timing from its frame count; edit lists line the two up.

use super::media::{self, Codec, Table, TrackInfo};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

type Res<T> = Result<T, String>;

const TS: usize = 188;
const VIDEO_SCALE: u32 = 90_000;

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

/// Annex B NAL units of a buffer.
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
        while e > s && d[e - 1] == 0 {
            e -= 1;
        }
        if e > s {
            out.push(&d[s..e]);
        }
    }
    out
}

// ---- video ----

/// One access unit: AVCC bytes, whether it holds a keyframe / any slice, its decode time and composition offset.
struct Au {
    data: Vec<u8>,
    key: bool,
    vcl: bool,
    dts: u64,
    cts: i64,
}

struct Video {
    hevc: bool,
    t: Table,
    /// Parameter sets: VPS (HEVC only), SPS, PPS, the first of each.
    params: [Option<Vec<u8>>; 3],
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

impl Video {
    fn new(hevc: bool) -> Video {
        Video {
            hevc,
            t: Table::default(),
            params: [None, None, None],
            shift: 0,
            last_raw_dts: None,
            last_dur: 3000,
            es: Vec::new(),
            es_base: 0,
            marks: Default::default(),
            cur: None,
        }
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
            if e > s + 1 {
                self.nal(out, self.es_base + s as u64, &es[s..e])?;
            }
        }
        let keep = if eof { es.len() } else { starts.get(complete).map(|s| s - 3).unwrap_or(es.len().saturating_sub(2)) };
        self.es_base += keep as u64;
        self.es = es[keep..].to_vec();
        Ok(())
    }

    /// One NAL unit at stream offset `at`: starts a new frame where the codec says one begins (H.264 7.4.1.2.3,
    /// HEVC 7.4.2.4.4).
    fn nal(&mut self, out: &mut Out, at: u64, nal: &[u8]) -> Res<()> {
        let in_frame = self.cur.as_ref().is_some_and(|c| c.vcl);
        let (vcl, key, aud, param, first_slice, opens) = if self.hevc {
            let ty = (nal[0] >> 1) & 0x3F;
            let vcl = ty <= 31;
            let param = match ty {
                32 => Some(0),
                33 => Some(1),
                34 => Some(2),
                _ => None,
            };
            (vcl, (16..=23).contains(&ty), ty == 35, param, vcl && nal.get(2).is_some_and(|b| b & 0x80 != 0), matches!(ty, 32..=35 | 39 | 41..=44 | 48..=55))
        } else {
            let ty = nal[0] & 0x1F;
            let vcl = matches!(ty, 1..=5);
            let param = match ty {
                7 => Some(1),
                8 => Some(2),
                _ => None,
            };
            (vcl, ty == 5, ty == 9, param, vcl && nal.get(1).is_some_and(|b| b & 0x80 != 0), matches!(ty, 6..=9 | 14..=18))
        };
        let begins = self.cur.is_none() || aud || (in_frame && (opens || first_slice));
        if begins {
            self.finish(out)?;
            self.begin(at);
        }
        if aud {
            return Ok(());
        }
        if let Some(k) = param {
            self.params[k].get_or_insert_with(|| nal.to_vec());
            return Ok(());
        }
        let cur = self.cur.as_mut().unwrap();
        cur.key |= key;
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

    /// The track description (codec configuration and size) from the parameter sets.
    fn info(&self) -> Res<TrackInfo> {
        let [vps, sps, pps] = &self.params;
        let (Some(sps), Some(pps)) = (sps, pps) else { return Err("video stream without its parameter sets".into()) };
        let mut t = TrackInfo::new(if self.hevc { Codec::Hevc } else { Codec::H264 }, VIDEO_SCALE);
        if self.hevc {
            let vps = vps.as_ref().ok_or("HEVC stream without a VPS")?;
            let (cfg, w, h) = media::hvcc(vps, sps, pps)?;
            t.config = cfg;
            t.width = w;
            t.height = h;
        } else {
            let (w, h) = media::h264_size(sps)?;
            t.config = media::avcc(sps, pps);
            t.width = w;
            t.height = h;
        }
        Ok(t)
    }
}

// ---- audio ----

#[derive(Clone, Copy, PartialEq)]
enum AudioKind {
    Aac,
    Mpa,
    Ac3,
}

struct Audio {
    kind: AudioKind,
    t: Table,
    durs: Vec<u32>,
    info: Option<TrackInfo>,
    pending: Vec<u8>,
    samples: u64,
}

impl Audio {
    fn new(kind: AudioKind) -> Audio {
        Audio { kind, t: Table::default(), durs: Vec::new(), info: None, pending: Vec::new(), samples: 0 }
    }

    /// The frame at the start of `h`: (frame length, header bytes to drop, samples, and the track description when
    /// this is the first frame). None: not a frame start.
    fn frame(&self, h: &[u8]) -> Option<(usize, usize, u32, Option<TrackInfo>)> {
        match self.kind {
            AudioKind::Aac => {
                if h.len() < 7 || h[0] != 0xFF || h[1] & 0xF6 != 0xF0 {
                    return None;
                }
                let profile = h[2] >> 6;
                let freq = (h[2] >> 2) & 0x0F;
                let ch = ((h[2] & 1) << 2) | (h[3] >> 6);
                let len = (((h[3] & 3) as usize) << 11) | ((h[4] as usize) << 3) | ((h[5] as usize) >> 5);
                let hdr = if h[1] & 1 == 1 { 7 } else { 9 };
                if len <= hdr || freq as usize >= media::AAC_RATES.len() {
                    return None;
                }
                let info = self.info.is_none().then(|| {
                    let rate = media::AAC_RATES[freq as usize];
                    let mut t = TrackInfo::new(Codec::Aac, rate);
                    t.rate = rate;
                    t.channels = ch.max(1) as u16;
                    t.config = media::aac_asc(profile + 1, freq, ch);
                    t
                });
                Some((len, hdr, 1024, info))
            }
            AudioKind::Mpa => {
                let (len, samples, rate, ch) = media::mpa_header(h)?;
                if len < 4 {
                    return None;
                }
                let info = self.info.is_none().then(|| {
                    let mut t = TrackInfo::new(Codec::Mp3, rate);
                    t.rate = rate;
                    t.channels = ch;
                    t
                });
                Some((len, 0, samples, info))
            }
            AudioKind::Ac3 => {
                let f = media::ac3_header(h)?;
                if f.len < 8 {
                    return None;
                }
                let info = self.info.is_none().then(|| {
                    let mut t = TrackInfo::new(if f.eac3 { Codec::Eac3 } else { Codec::Ac3 }, f.rate);
                    t.rate = f.rate;
                    t.channels = f.channels;
                    t.config = f.config.clone();
                    t
                });
                Some((f.len, 0, f.samples, info))
            }
        }
    }

    fn pes(&mut self, out: &mut Out, payload: &[u8], pts: Option<u64>, last_pts: &mut Option<u64>) -> Res<()> {
        if let Some(p) = pts {
            let p = unwrap(p, last_pts);
            self.t.first_pts.get_or_insert(p);
        }
        self.pending.extend_from_slice(payload);
        let mut i = 0;
        while i + 8 <= self.pending.len() {
            let Some((len, hdr, samples, info)) = self.frame(&self.pending[i..]) else {
                i += 1;
                continue;
            };
            if i + len > self.pending.len() {
                break;
            }
            if let Some(t) = info {
                self.info = Some(t);
            }
            let at = out.put(&self.pending[i + hdr..i + len])?;
            self.t.offsets.push(at);
            self.t.sizes.push((len - hdr) as u32);
            self.t.dts.push(self.samples);
            self.t.cts.push(0);
            self.durs.push(samples);
            self.samples += samples as u64;
            i += len;
        }
        self.pending.drain(..i);
        Ok(())
    }
}

// ---- the file ----

/// Rewraps the TS file `input` into the MP4 `out_path`.
pub fn remux(input: &Path, out_path: &Path) -> Res<()> {
    let tmp = out_path.with_extension("mux.tmp");
    match remux_to(input, &tmp) {
        Ok(()) => std::fs::rename(&tmp, out_path).map_err(|e| e.to_string()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn remux_to(input: &Path, tmp: &Path) -> Res<()> {
    let mut r = BufReader::with_capacity(1 << 20, File::open(input).map_err(|e| format!("{}: {e}", input.display()))?);
    let mut out = Out { w: BufWriter::with_capacity(1 << 20, File::create(tmp).map_err(|e| format!("{}: {e}", tmp.display()))?), pos: 0 };
    out.put(&media::ftyp())?;
    // mdat with a 64-bit size, filled in at the end.
    let mdat_at = out.put(&[0, 0, 0, 1, b'm', b'd', b'a', b't', 0, 0, 0, 0, 0, 0, 0, 0])?;

    let mut pmt_pid: Option<u16> = None;
    let mut vpid: Option<(u16, bool)> = None;
    let mut apid: Option<(u16, AudioKind)> = None;
    let mut unsupported: Vec<u8> = Vec::new();
    let mut video: Option<Video> = None;
    let mut audio: Option<Audio> = None;
    let (mut vbuf, mut abuf): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let (mut v_last_pts, mut v_last_dts, mut a_last_pts) = (None, None, None);
    let mut pkt = [0u8; TS];
    let mut synced = false;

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
                    let _ = r.read_exact(&mut pkt[1..]);
                    break;
                }
            }
            if one[0] != 0x47 {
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
            let p = &payload[(1 + payload[0] as usize).min(payload.len())..];
            if p.len() >= 12 {
                pmt_pid = Some((((p[10] & 0x1F) as u16) << 8) | p[11] as u16);
            }
            continue;
        }
        if Some(pid) == pmt_pid && pusi && vpid.is_none() && apid.is_none() {
            let p = &payload[(1 + payload[0] as usize).min(payload.len())..];
            if p.len() < 12 {
                continue;
            }
            let section_len = ((((p[1] & 0x0F) as usize) << 8) | p[2] as usize).min(p.len() - 3);
            let info_len = (((p[10] & 0x0F) as usize) << 8) | p[11] as usize;
            let mut i = 12 + info_len;
            let end = (3 + section_len).saturating_sub(4);
            while i + 5 <= end {
                let st = p[i];
                let epid = (((p[i + 1] & 0x1F) as u16) << 8) | p[i + 2] as u16;
                let es_len = (((p[i + 3] & 0x0F) as usize) << 8) | p[i + 4] as usize;
                let desc = p.get(i + 5..(i + 5 + es_len).min(end)).unwrap_or(&[]);
                // Descriptors of a private stream (DVB AC-3 0x6A, E-AC-3 0x7A; a registration 0x05 naming it).
                let mut tags: Vec<(u8, &[u8])> = Vec::new();
                let mut k = 0;
                while k + 2 <= desc.len() {
                    tags.push((desc[k], desc.get(k + 2..(k + 2 + desc[k + 1] as usize).min(desc.len())).unwrap_or(&[])));
                    k += 2 + desc[k + 1] as usize;
                }
                let registered = |name: &[u8]| tags.iter().any(|(t, d)| *t == 0x05 && d.starts_with(name));
                let ac3_desc = tags.iter().any(|(t, _)| *t == 0x6A || *t == 0x7A) || registered(b"AC-3") || registered(b"EAC3");
                match st {
                    0x1B if vpid.is_none() => vpid = Some((epid, false)),
                    0x24 if vpid.is_none() => vpid = Some((epid, true)),
                    0x0F if apid.is_none() => apid = Some((epid, AudioKind::Aac)),
                    0x03 | 0x04 if apid.is_none() => apid = Some((epid, AudioKind::Mpa)),
                    0x81 | 0x87 if apid.is_none() => apid = Some((epid, AudioKind::Ac3)),
                    0x06 if apid.is_none() && ac3_desc => apid = Some((epid, AudioKind::Ac3)),
                    // Video or audio this rewrap doesn't carry (MPEG-1/2 video, MPEG-4 part 2, LATM AAC).
                    0x01 | 0x02 | 0x10 | 0x11 => unsupported.push(st),
                    _ => {}
                }
                i += 5 + es_len;
            }
            if vpid.is_none() && apid.is_none() {
                return Err(format!("the stream's codecs (types {unsupported:02x?}) aren't rewrapped in Rust"));
            }
            video = vpid.map(|(_, hevc)| Video::new(hevc));
            audio = apid.map(|(_, k)| Audio::new(k));
            continue;
        }
        if let (Some((vp, _)), Some(v)) = (vpid, video.as_mut()) {
            if pid == vp {
                if pusi && !vbuf.is_empty() {
                    if let Some((body, pts, dts)) = parse_pes(&vbuf) {
                        v.pes(&mut out, body, pts, dts, &mut v_last_pts, &mut v_last_dts)?;
                    }
                    vbuf.clear();
                }
                if pusi || !vbuf.is_empty() {
                    vbuf.extend_from_slice(payload);
                }
                continue;
            }
        }
        if let (Some((ap, _)), Some(a)) = (apid, audio.as_mut()) {
            if pid == ap {
                if pusi && !abuf.is_empty() {
                    if let Some((body, pts, _)) = parse_pes(&abuf) {
                        a.pes(&mut out, body, pts, &mut a_last_pts)?;
                    }
                    abuf.clear();
                }
                if pusi || !abuf.is_empty() {
                    abuf.extend_from_slice(payload);
                }
            }
        }
    }
    if let Some(v) = video.as_mut() {
        if let Some((body, pts, dts)) = parse_pes(&vbuf) {
            v.pes(&mut out, body, pts, dts, &mut v_last_pts, &mut v_last_dts)?;
        }
        v.drain(&mut out, true)?;
        v.finish(&mut out)?;
    }
    if let Some(a) = audio.as_mut() {
        if let Some((body, pts, _)) = parse_pes(&abuf) {
            a.pes(&mut out, body, pts, &mut a_last_pts)?;
        }
    }
    if !unsupported.is_empty() && (vpid.is_none() || apid.is_none()) {
        return Err(format!("the stream carries a codec (types {unsupported:02x?}) that isn't rewrapped in Rust"));
    }
    let video = video.filter(|v| !v.t.sizes.is_empty());
    let audio = audio.filter(|a| !a.t.sizes.is_empty() && a.info.is_some());
    if video.is_none() && audio.is_none() {
        return Err("no audio or video samples in the stream".into());
    }
    let mdat_end = out.pos;

    // Where each track starts, relative to the earlier of the two (in the movie timescale).
    let starts = [video.as_ref().and_then(|v| v.t.first_pts), audio.as_ref().and_then(|a| a.t.first_pts)];
    let base = starts.iter().flatten().min().copied().unwrap_or(0);
    let delay = |p: Option<u64>| p.map(|p| (p - base) * media::MOVIE_SCALE as u64 / 90_000).unwrap_or(0);

    let mut traks = Vec::new();
    let mut movie_dur = 0u64;
    let mut next_id = 1;
    if let Some(v) = &video {
        let info = v.info()?;
        let t = &v.t;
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
        let vmhd = media::fullbox(b"vmhd", 0, 1, &[0u8; 8]);
        let entry = media::sample_entry(&info)?;
        traks.push(media::trak(next_id, VIDEO_SCALE, media_dur, shown, d, start, b"vide", vmhd, media::stbl(t, &durs, entry, true), Some((info.width, info.height)), None));
        movie_dur = movie_dur.max(d + media::to_movie(shown, VIDEO_SCALE));
        next_id += 1;
    }
    if let Some(a) = &audio {
        let info = a.info.as_ref().unwrap();
        let media_dur: u64 = a.durs.iter().map(|d| *d as u64).sum();
        let d = delay(a.t.first_pts);
        let smhd = media::fullbox(b"smhd", 0, 0, &[0u8; 4]);
        let entry = media::sample_entry(info)?;
        traks.push(media::trak(next_id, info.timescale, media_dur, media_dur, d, 0, b"soun", smhd, media::stbl(&a.t, &a.durs, entry, false), None, None));
        movie_dur = movie_dur.max(d + media::to_movie(media_dur, info.timescale));
        next_id += 1;
    }
    out.put(&media::moov(traks, movie_dur, next_id))?;
    out.w.flush().map_err(|e| e.to_string())?;
    let mut f = out.w.into_inner().map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(mdat_at + 8)).map_err(|e| e.to_string())?;
    f.write_all(&(mdat_end - mdat_at).to_be_bytes()).map_err(|e| e.to_string())?;
    f.flush().map_err(|e| e.to_string())?;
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
        assert_eq!(media::h264_size(&sps).unwrap(), (1280, 720));
        assert_eq!(media::unescape(&[0, 0, 3, 1, 0, 0, 3]), vec![0, 0, 1, 0, 0]);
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
        let mut v = Video::new(false);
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
