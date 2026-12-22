//! Reading MP4 (progressive or fragmented) and Matroska/WebM files into tracks of sample positions and timing, for
//! the writers in `remux.rs`. Only box/element headers and index structures are read; media data stays on disk.

use super::media::{self, Codec, Sample, TrackInfo};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

type Res<T> = Result<T, String>;

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}
fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn be64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}

fn read_at(f: &mut File, at: u64, n: usize) -> Res<Vec<u8>> {
    let mut v = vec![0u8; n];
    f.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
    f.read_exact(&mut v).map_err(|e| e.to_string())?;
    Ok(v)
}

/// Every track of an MP4, Matroska/WebM or raw ADTS AAC file.
pub fn read(path: &Path) -> Res<Vec<TrackInfo>> {
    if super::mkv::is_mkv(path) {
        read_mkv(path)
    } else if super::mp4::is_mp4(path) {
        read_mp4(path)
    } else if is_adts(path) {
        read_adts(path).map(|t| vec![t])
    } else {
        Err(format!("{}: not an MP4, Matroska/WebM or AAC (ADTS) file", path.display()))
    }
}

// ---- raw AAC (ADTS) ----

/// Where the audio starts: after the ID3v2 tags in front of it (HLS packed audio starts with one carrying its
/// timestamp; X's Spaces put a second one, with titles, right after it).
fn id3_skip(head: &[u8]) -> usize {
    let mut at = 0;
    while head.len() >= at + 10 && &head[at..at + 3] == b"ID3" {
        let size = head[at + 6..at + 10].iter().fold(0usize, |a, b| (a << 7) | (*b as usize & 0x7f));
        at += 10 + size + if head[at + 5] & 0x10 != 0 { 10 } else { 0 };
    }
    at
}

/// One ADTS header at `d`: (header length, frame length, profile, sampling index, channels, raw blocks - 1).
fn adts_header(d: &[u8]) -> Option<(usize, usize, u8, u8, u8, u8)> {
    if d.len() < 7 || d[0] != 0xFF || d[1] & 0xF6 != 0xF0 {
        return None;
    }
    let hdr = if d[1] & 1 == 1 { 7 } else { 9 };
    let profile = d[2] >> 6;
    let sf = (d[2] >> 2) & 0x0F;
    let ch = ((d[2] & 1) << 2) | (d[3] >> 6);
    let len = (((d[3] & 3) as usize) << 11) | ((d[4] as usize) << 3) | (d[5] as usize >> 5);
    if sf > 12 || len < hdr {
        return None;
    }
    Some((hdr, len, profile, sf, ch, d[6] & 3))
}

/// Whether the file is raw AAC in ADTS frames (two frames in a row after any ID3 tag).
pub fn is_adts(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else { return false };
    let mut head = vec![0u8; 64 * 1024];
    let n = f.read(&mut head).unwrap_or(0);
    head.truncate(n);
    let at = id3_skip(&head);
    let Some((_, len, ..)) = head.get(at..).and_then(adts_header) else { return false };
    head.get(at + len..).and_then(adts_header).is_some() || at + len >= n
}

/// A raw ADTS file as one AAC track: each frame's payload is a sample, in place.
fn read_adts(path: &Path) -> Res<TrackInfo> {
    let d = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut i = id3_skip(&d);
    let mut track: Option<TrackInfo> = None;
    let mut dts = 0i64;
    while i < d.len() {
        let Some((hdr, len, profile, sf, ch, blocks)) = adts_header(&d[i..]) else {
            // Another ID3 tag between frames (a joined playlist), or junk: look for the next frame.
            let skip = id3_skip(&d[i..]);
            i += if skip > 0 { skip } else { 1 };
            continue;
        };
        if i + len > d.len() {
            break;
        }
        let t = track.get_or_insert_with(|| {
            let rate = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350][sf as usize];
            let mut t = TrackInfo::new(Codec::Aac, rate);
            t.rate = rate;
            t.channels = ch.max(1) as u16;
            t.config = media::aac_asc(profile + 1, sf, ch);
            t
        });
        // Several raw blocks in one frame can't be told apart without parsing them: a sample of their total length.
        let dur = 1024 * (blocks as u32 + 1);
        t.samples.push(Sample { pos: (i + hdr) as u64, size: (len - hdr) as u32, dts, cts: 0, dur, key: true });
        dts += dur as i64;
        i += len;
    }
    track.filter(|t| !t.samples.is_empty()).ok_or_else(|| format!("{}: no AAC frames", path.display()))
}

// ---- MP4 ----

#[derive(Clone, Copy)]
struct Bx {
    typ: [u8; 4],
    /// Body start and end, in the buffer.
    body: usize,
    end: usize,
}

fn boxes(buf: &[u8], from: usize, to: usize) -> Vec<Bx> {
    let mut out = Vec::new();
    let mut i = from;
    while i + 8 <= to {
        let size32 = be32(buf, i) as usize;
        let typ: [u8; 4] = buf[i + 4..i + 8].try_into().unwrap();
        let (size, hdr) = match size32 {
            1 if i + 16 <= to => (be64(buf, i + 8) as usize, 16),
            0 => (to - i, 8),
            s => (s, 8),
        };
        if size < hdr || i + size > to {
            break;
        }
        out.push(Bx { typ, body: i + hdr, end: i + size });
        i += size;
    }
    out
}

fn child(buf: &[u8], parent: Bx, typ: &[u8; 4]) -> Option<Bx> {
    boxes(buf, parent.body, parent.end).into_iter().find(|b| &b.typ == typ)
}

fn path(buf: &[u8], parent: Bx, p: &[&[u8; 4]]) -> Option<Bx> {
    p.iter().try_fold(parent, |b, t| child(buf, b, t))
}

struct Trex {
    dur: u32,
    size: u32,
    flags: u32,
}

/// Reads an MPEG-4 descriptor length (up to four 7-bit bytes).
fn desc_len(b: &[u8], i: &mut usize) -> usize {
    let mut n = 0usize;
    for _ in 0..4 {
        let Some(&x) = b.get(*i) else { break };
        *i += 1;
        n = (n << 7) | (x & 0x7F) as usize;
        if x & 0x80 == 0 {
            break;
        }
    }
    n
}

/// (object type, decoder-specific info) from an esds body.
fn parse_esds(b: &[u8]) -> (u8, Vec<u8>) {
    let mut i = 4; // version, flags
    let (mut oti, mut dsi) = (0u8, Vec::new());
    while i < b.len() {
        let tag = b[i];
        i += 1;
        let len = desc_len(b, &mut i);
        match tag {
            3 => {
                let flags = *b.get(i + 2).unwrap_or(&0);
                i += 3;
                if flags & 0x80 != 0 {
                    i += 2;
                }
                if flags & 0x40 != 0 {
                    i += 1 + *b.get(i).unwrap_or(&0) as usize;
                }
                if flags & 0x20 != 0 {
                    i += 2;
                }
            }
            4 => {
                oti = *b.get(i).unwrap_or(&0);
                i += 13;
            }
            5 => {
                dsi = b.get(i..i + len).unwrap_or(&[]).to_vec();
                i += len;
            }
            _ => i += len,
        }
    }
    (oti, dsi)
}

fn sample_entry(buf: &[u8], e: Bx, t: &mut TrackInfo) -> Res<()> {
    let b = &buf[e.body..e.end];
    let kids = |from: usize| if e.body + from <= e.end { boxes(buf, e.body + from, e.end) } else { Vec::new() };
    let find = |list: &[Bx], typ: &[u8; 4]| list.iter().find(|x| &x.typ == typ).map(|x| buf[x.body..x.end].to_vec());
    match &e.typ {
        b"encv" | b"enca" => return Err("the stream is encrypted (DRM)".into()),
        b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"av01" | b"vp09" | b"vp08" => {
            if b.len() < 78 {
                return Err("short video sample entry".into());
            }
            t.width = be16(b, 24) as u32;
            t.height = be16(b, 26) as u32;
            let k = kids(78);
            let (codec, cfg): (Codec, Option<Vec<u8>>) = match &e.typ {
                b"avc1" | b"avc3" => (Codec::H264, find(&k, b"avcC")),
                b"hvc1" | b"hev1" => (Codec::Hevc, find(&k, b"hvcC")),
                b"av01" => (Codec::Av1, find(&k, b"av1C")),
                b"vp09" => (Codec::Vp9, find(&k, b"vpcC").map(|v| v.get(4..).unwrap_or(&[]).to_vec())),
                _ => (Codec::Vp8, Some(Vec::new())),
            };
            t.codec = codec;
            t.config = cfg.ok_or_else(|| format!("{} track without its configuration box", codec.name()))?;
            if codec == Codec::Vp9 && t.config.len() < 8 {
                t.config = media::vp9_vpcc(&[], t.width, t.height);
            }
        }
        b"mp4a" | b"Opus" | b"fLaC" | b"ac-3" | b"ec-3" | b".mp3" | b"alac" => {
            if b.len() < 28 {
                return Err("short audio sample entry".into());
            }
            let version = be16(b, 8);
            t.channels = be16(b, 16);
            t.rate = be32(b, 24) >> 16;
            let k = kids(28 + match version {
                1 => 16,
                2 => 36,
                _ => 0,
            });
            match &e.typ {
                b"mp4a" => {
                    let (oti, dsi) = find(&k, b"esds").map(|d| parse_esds(&d)).unwrap_or((0x40, Vec::new()));
                    match oti {
                        0x40 | 0x66 | 0x67 | 0x68 => {
                            t.codec = Codec::Aac;
                            t.config = if dsi.is_empty() {
                                let fi = media::AAC_RATES.iter().position(|r| *r == t.rate).unwrap_or(4) as u8;
                                media::aac_asc(2, fi, t.channels as u8)
                            } else {
                                dsi
                            };
                            if let Some((_, ch)) = media::asc_info(&t.config).filter(|(_, ch)| *ch > 0) {
                                t.channels = ch;
                            }
                        }
                        0x69 | 0x6B => t.codec = Codec::Mp3,
                        o => return Err(format!("an MP4 audio type this muxer doesn't know (object type 0x{o:02x})")),
                    }
                }
                b"Opus" => {
                    t.codec = Codec::Opus;
                    t.config = find(&k, b"dOps").ok_or("Opus track without dOps")?;
                    t.rate = 48000;
                }
                b"fLaC" => {
                    t.codec = Codec::Flac;
                    t.config = find(&k, b"dfLa").map(|d| d.get(4..).unwrap_or(&[]).to_vec()).ok_or("FLAC track without dfLa")?;
                    if let Some((r, ch)) = media::flac_info(&t.config) {
                        t.rate = r;
                        t.channels = ch;
                    }
                }
                b"ac-3" => {
                    t.codec = Codec::Ac3;
                    t.config = find(&k, b"dac3").ok_or("AC-3 track without dac3")?;
                }
                b"ec-3" => {
                    t.codec = Codec::Eac3;
                    t.config = find(&k, b"dec3").ok_or("E-AC-3 track without dec3")?;
                }
                b"alac" => {
                    t.codec = Codec::Alac;
                    t.config = find(&k, b"alac").map(|d| d.get(4..).unwrap_or(&[]).to_vec()).ok_or("ALAC track without its alac box")?;
                    // The cookie's own rate (the entry's field stops at 65535 Hz).
                    if let Some(r) = t.config.get(20..24) {
                        t.rate = u32::from_be_bytes([r[0], r[1], r[2], r[3]]).max(1);
                    }
                }
                _ => t.codec = Codec::Mp3,
            }
        }
        other => return Err(format!("a codec this muxer doesn't know ({})", String::from_utf8_lossy(other))),
    }
    Ok(())
}

fn lang_of(code: u16) -> Option<String> {
    let l: String = [(code >> 10) & 31, (code >> 5) & 31, code & 31].iter().map(|c| (*c as u8 + 0x60) as char).collect();
    (l.chars().all(|c| c.is_ascii_lowercase()) && l != "und").then_some(l)
}

pub fn read_mp4(p: &Path) -> Res<Vec<TrackInfo>> {
    let mut f = File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let mut moov: Option<Vec<u8>> = None;
    let mut moofs: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut pos = 0u64;
    while pos + 8 <= len {
        let h = read_at(&mut f, pos, 16.min((len - pos) as usize))?;
        let size32 = be32(&h, 0) as u64;
        let typ = &h[4..8];
        let (size, hdr) = match size32 {
            1 if h.len() >= 16 => (be64(&h, 8), 16u64),
            0 => (len - pos, 8),
            s => (s, 8),
        };
        if size < hdr {
            break;
        }
        match typ {
            b"moov" => moov = Some(read_at(&mut f, pos, size.min(len - pos) as usize)?),
            b"moof" => moofs.push((pos, read_at(&mut f, pos, size.min(len - pos) as usize)?)),
            _ => {}
        }
        pos += size;
    }
    let moov = moov.ok_or("no moov box")?;
    let root = Bx { typ: *b"moov", body: 8, end: moov.len() };
    let movie_scale = child(&moov, root, b"mvhd").map(|m| if moov[m.body] == 1 { be32(&moov, m.body + 20) } else { be32(&moov, m.body + 12) }).unwrap_or(1000).max(1);
    let mut trex: HashMap<u32, Trex> = HashMap::new();
    if let Some(mvex) = child(&moov, root, b"mvex") {
        for t in boxes(&moov, mvex.body, mvex.end).into_iter().filter(|b| &b.typ == b"trex") {
            let b = t.body;
            trex.insert(be32(&moov, b + 4), Trex { dur: be32(&moov, b + 12), size: be32(&moov, b + 16), flags: be32(&moov, b + 20) });
        }
    }
    let mut tracks: Vec<(u32, TrackInfo)> = Vec::new();
    for trak in boxes(&moov, root.body, root.end).into_iter().filter(|b| &b.typ == b"trak") {
        let Some(tkhd) = child(&moov, trak, b"tkhd") else { continue };
        let id = if moov[tkhd.body] == 1 { be32(&moov, tkhd.body + 20) } else { be32(&moov, tkhd.body + 12) };
        let Some(mdhd) = path(&moov, trak, &[b"mdia", b"mdhd"]) else { continue };
        let v1 = moov[mdhd.body] == 1;
        let scale = if v1 { be32(&moov, mdhd.body + 20) } else { be32(&moov, mdhd.body + 12) }.max(1);
        let lang = lang_of(be16(&moov, mdhd.body + if v1 { 32 } else { 20 }));
        let handler = path(&moov, trak, &[b"mdia", b"hdlr"]).map(|h| moov[h.body + 8..h.body + 12].to_vec()).unwrap_or_default();
        if handler != b"vide" && handler != b"soun" {
            continue;
        }
        let Some(stbl) = path(&moov, trak, &[b"mdia", b"minf", b"stbl"]) else { continue };
        let Some(stsd) = child(&moov, stbl, b"stsd") else { continue };
        let Some(entry) = boxes(&moov, stsd.body + 8, stsd.end).into_iter().next() else { continue };
        let mut t = TrackInfo::new(Codec::Aac, scale);
        t.lang = lang;
        if let Err(e) = sample_entry(&moov, entry, &mut t) {
            if e.contains("DRM") {
                return Err(e);
            }
            continue;
        }
        // Edit list: leading empty edits delay the track; the first real edit says where the media starts.
        if let Some(elst) = path(&moov, trak, &[b"edts", b"elst"]) {
            let v1 = moov[elst.body] == 1;
            let n = be32(&moov, elst.body + 4) as usize;
            let mut i = elst.body + 8;
            let mut empty = 0u64;
            let mut shown = 0u64;
            for _ in 0..n {
                let (dur, mt) = if v1 { (be64(&moov, i), be64(&moov, i + 8) as i64) } else { (be32(&moov, i) as u64, be32(&moov, i + 4) as i32 as i64) };
                i += if v1 { 20 } else { 12 };
                if mt == -1 {
                    empty += dur;
                } else {
                    t.start = mt;
                    shown = dur;
                    break;
                }
            }
            t.delay = (empty as u128 * scale as u128 / movie_scale as u128) as i64;
            // An edit that ends before the audio does trims the last frame (the encoder's padding).
            t.end_trim = -((shown as u128 * scale as u128 / movie_scale as u128) as i64);
        }
        progressive_samples(&moov, stbl, &mut t);
        tracks.push((id, t));
    }
    // Fragments.
    let mut next_dts: HashMap<u32, i64> = HashMap::new();
    for (start, buf) in &moofs {
        let moof = Bx { typ: *b"moof", body: 8, end: buf.len() };
        for traf in boxes(buf, moof.body, moof.end).into_iter().filter(|b| &b.typ == b"traf") {
            let Some(tfhd) = child(buf, traf, b"tfhd") else { continue };
            let fl = be32(buf, tfhd.body) & 0xFF_FFFF;
            let id = be32(buf, tfhd.body + 4);
            let Some(ti) = tracks.iter().position(|(i, _)| *i == id) else { continue };
            let mut k = tfhd.body + 8;
            let mut base = *start;
            if fl & 1 != 0 {
                base = be64(buf, k);
                k += 8;
            }
            if fl & 2 != 0 {
                k += 4;
            }
            let tx = trex.get(&id);
            let mut d_dur = tx.map(|t| t.dur).unwrap_or(0);
            let mut d_size = tx.map(|t| t.size).unwrap_or(0);
            let mut d_flags = tx.map(|t| t.flags).unwrap_or(0);
            if fl & 8 != 0 {
                d_dur = be32(buf, k);
                k += 4;
            }
            if fl & 0x10 != 0 {
                d_size = be32(buf, k);
                k += 4;
            }
            if fl & 0x20 != 0 {
                d_flags = be32(buf, k);
            }
            let dts = next_dts.entry(id).or_insert(0);
            if let Some(tfdt) = child(buf, traf, b"tfdt") {
                *dts = if buf[tfdt.body] == 1 { be64(buf, tfdt.body + 4) as i64 } else { be32(buf, tfdt.body + 4) as i64 };
            }
            let audio = !tracks[ti].1.is_video();
            let mut ptr = base;
            for trun in boxes(buf, traf.body, traf.end).into_iter().filter(|b| &b.typ == b"trun") {
                let v = buf[trun.body];
                let tf = be32(buf, trun.body) & 0xFF_FFFF;
                let n = be32(buf, trun.body + 4) as usize;
                let mut j = trun.body + 8;
                if tf & 1 != 0 {
                    ptr = (base as i64 + be32(buf, j) as i32 as i64) as u64;
                    j += 4;
                }
                let mut first_flags = None;
                if tf & 4 != 0 {
                    first_flags = Some(be32(buf, j));
                    j += 4;
                }
                for s in 0..n {
                    if j > trun.end {
                        break;
                    }
                    let mut dur = d_dur;
                    let mut size = d_size;
                    let mut flags = if s == 0 { first_flags.unwrap_or(d_flags) } else { d_flags };
                    let mut cts = 0i32;
                    if tf & 0x100 != 0 {
                        dur = be32(buf, j);
                        j += 4;
                    }
                    if tf & 0x200 != 0 {
                        size = be32(buf, j);
                        j += 4;
                    }
                    if tf & 0x400 != 0 {
                        let f = be32(buf, j);
                        j += 4;
                        if !(s == 0 && first_flags.is_some()) {
                            flags = f;
                        }
                    }
                    if tf & 0x800 != 0 {
                        cts = if v == 0 { be32(buf, j) as i32 } else { be32(buf, j) as i32 };
                        j += 4;
                    }
                    let key = audio || flags & 0x1_0000 == 0;
                    tracks[ti].1.samples.push(Sample { pos: ptr, size, dts: *dts, cts, dur, key });
                    ptr += size as u64;
                    *dts += dur as i64;
                }
            }
        }
    }
    // Samples past the end of the file (an unfinished download) are dropped.
    let mut out: Vec<TrackInfo> = tracks.into_iter().map(|(_, t)| t).collect();
    for t in &mut out {
        t.samples.retain(|s| s.pos + s.size as u64 <= len);
        // end_trim holds minus the edit's length until here. Within a millisecond is the edit's rounding, not a trim.
        let shown = -t.end_trim;
        t.end_trim = 0;
        if shown > 0 && !t.is_video() {
            let trim = t.end_comp() - t.start - shown;
            if trim > t.timescale as i64 / 1000 && trim < t.samples.last().map(|s| s.dur as i64).unwrap_or(0) {
                t.end_trim = trim;
            }
        }
        // The other way an MP4 trims the end: a last frame shorter than the codec's frame. Kept as a trim of a
        // whole frame, which Matroska can say too (DiscardPadding).
        let nominal = match t.codec {
            Codec::Aac => Some(1024 * t.timescale / media::asc_info(&t.config).map(|(r, _)| r).unwrap_or(t.timescale).max(1)),
            Codec::Ac3 | Codec::Eac3 => Some(1536 * t.timescale / t.rate.max(1)),
            Codec::Mp3 => Some(if t.rate >= 32000 { 1152 } else { 576 } * t.timescale / t.rate.max(1)),
            _ => None,
        };
        let several = t.samples.len() > 1;
        if let (Some(n), Some(last)) = (nominal, t.samples.last_mut()) {
            if several && last.dur < n && t.end_trim == 0 {
                t.end_trim = (n - last.dur) as i64;
                last.dur = n;
            }
        }
    }
    Ok(out)
}

fn progressive_samples(buf: &[u8], stbl: Bx, t: &mut TrackInfo) {
    let get = |typ: &[u8; 4]| child(buf, stbl, typ);
    let Some(stsz) = get(b"stsz").or_else(|| get(b"stz2")) else { return };
    let sizes: Vec<u32> = if &stsz.typ == b"stsz" {
        let fixed = be32(buf, stsz.body + 4);
        let n = be32(buf, stsz.body + 8) as usize;
        if fixed != 0 {
            vec![fixed; n]
        } else {
            (0..n).map(|i| be32(buf, stsz.body + 12 + 4 * i)).collect()
        }
    } else {
        let field = buf[stsz.body + 7];
        let n = be32(buf, stsz.body + 8) as usize;
        (0..n)
            .map(|i| match field {
                8 => buf[stsz.body + 12 + i] as u32,
                16 => be16(buf, stsz.body + 12 + 2 * i) as u32,
                _ => (buf[stsz.body + 12 + i / 2] >> if i % 2 == 0 { 4 } else { 0 } & 0xF) as u32,
            })
            .collect()
    };
    if sizes.is_empty() {
        return;
    }
    let n = sizes.len();
    let mut durs = Vec::with_capacity(n);
    if let Some(stts) = get(b"stts") {
        let e = be32(buf, stts.body + 4) as usize;
        for k in 0..e {
            let (c, d) = (be32(buf, stts.body + 8 + 8 * k), be32(buf, stts.body + 12 + 8 * k));
            durs.extend(std::iter::repeat_n(d, c as usize));
        }
    }
    durs.resize(n, durs.last().copied().unwrap_or(0));
    let mut ctts = vec![0i32; n];
    if let Some(c) = get(b"ctts") {
        let e = be32(buf, c.body + 4) as usize;
        let mut i = 0;
        for k in 0..e {
            let (cnt, off) = (be32(buf, c.body + 8 + 8 * k) as usize, be32(buf, c.body + 12 + 8 * k) as i32);
            for _ in 0..cnt {
                if i < n {
                    ctts[i] = off;
                }
                i += 1;
            }
        }
    }
    let mut key = vec![get(b"stss").is_none() || !t.is_video(); n];
    if let (Some(s), true) = (get(b"stss"), t.is_video()) {
        for k in 0..be32(buf, s.body + 4) as usize {
            let i = be32(buf, s.body + 8 + 4 * k) as usize;
            if (1..=n).contains(&i) {
                key[i - 1] = true;
            }
        }
    }
    let chunks: Vec<u64> = if let Some(c) = get(b"stco") {
        (0..be32(buf, c.body + 4) as usize).map(|k| be32(buf, c.body + 8 + 4 * k) as u64).collect()
    } else if let Some(c) = get(b"co64") {
        (0..be32(buf, c.body + 4) as usize).map(|k| be64(buf, c.body + 8 + 8 * k)).collect()
    } else {
        return;
    };
    let stsc: Vec<(u32, u32)> = get(b"stsc").map(|c| (0..be32(buf, c.body + 4) as usize).map(|k| (be32(buf, c.body + 8 + 12 * k), be32(buf, c.body + 12 + 12 * k))).collect()).unwrap_or_default();
    let mut i = 0usize;
    let mut dts = 0i64;
    for (ci, &off) in chunks.iter().enumerate() {
        let chunk = ci as u32 + 1;
        let per = stsc.iter().rev().find(|(first, _)| *first <= chunk).map(|(_, n)| *n).unwrap_or(1);
        let mut pos = off;
        for _ in 0..per {
            if i >= n {
                break;
            }
            t.samples.push(Sample { pos, size: sizes[i], dts, cts: ctts[i], dur: durs[i], key: key[i] });
            pos += sizes[i] as u64;
            dts += durs[i] as i64;
            i += 1;
        }
    }
}

// ---- Matroska ----

fn vint(d: &[u8], i: usize, keep_marker: bool) -> Res<(u64, usize)> {
    let first = *d.get(i).ok_or("truncated EBML")?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || i + len > d.len() {
        return Err("bad EBML number".into());
    }
    let mut v = if keep_marker { first as u64 } else { (first as u64) & ((1u64 << (8 - len)) - 1) };
    for k in 1..len {
        v = (v << 8) | d[i + k] as u64;
    }
    Ok((v, len))
}

/// Elements in `d[from..to]`: (id, data start, data end). An unknown size runs to `to`.
fn elements(d: &[u8], from: usize, to: usize) -> Vec<(u32, usize, usize)> {
    let mut out = Vec::new();
    let mut i = from;
    while i < to {
        let Ok((id, il)) = vint(d, i, true) else { break };
        let Ok((size, sl)) = vint(d, i + il, false) else { break };
        let data = i + il + sl;
        let unknown = size == (1u64 << (7 * sl)) - 1;
        let end = if unknown { to } else { (data as u64 + size).min(to as u64) as usize };
        out.push((id as u32, data, end));
        i = end;
    }
    out
}

fn uint(d: &[u8]) -> u64 {
    d.iter().fold(0u64, |a, b| (a << 8) | *b as u64)
}

fn float(d: &[u8]) -> f64 {
    match d.len() {
        4 => f32::from_be_bytes(d.try_into().unwrap()) as f64,
        8 => f64::from_be_bytes(d.try_into().unwrap()),
        _ => 0.0,
    }
}

struct MkvTrack {
    number: u64,
    info: TrackInfo,
    default_dur_ns: u64,
    codec_delay_ns: u64,
    /// (file position, size, presentation time in ns, keyframe, samples in the frame when the codec says)
    frames: Vec<(u64, u32, i64, bool, Option<u32>)>,
    /// DiscardPadding (ns) of the last block that had one, and the frame count when it came.
    discard: Option<(i64, usize)>,
    /// The first keyframe's first bytes (VP9 and AC-3 configuration come from the stream).
    first: Option<Vec<u8>>,
}

fn mkv_track(d: &[u8], from: usize, to: usize) -> Option<MkvTrack> {
    let (mut number, mut ty, mut codec_id, mut private) = (0u64, 0u64, String::new(), Vec::new());
    let (mut w, mut h, mut rate, mut ch) = (0u32, 0u32, 0f64, 1u16);
    let (mut default_dur_ns, mut codec_delay_ns, mut lang) = (0u64, 0u64, None);
    for (id, a, b) in elements(d, from, to) {
        let v = &d[a..b];
        match id {
            0xD7 => number = uint(v),
            0x83 => ty = uint(v),
            0x86 => codec_id = String::from_utf8_lossy(v).trim_end_matches('\0').to_string(),
            0x63A2 => private = v.to_vec(),
            0x23E383 => default_dur_ns = uint(v),
            0x56AA => codec_delay_ns = uint(v),
            0x22B59C => lang = Some(String::from_utf8_lossy(v).trim_end_matches('\0').to_string()).filter(|l| l != "und"),
            0x6D80 => return None, // content encodings: encrypted or compressed blocks
            0xE0 => {
                for (id, a, b) in elements(d, a, b) {
                    match id {
                        0xB0 => w = uint(&d[a..b]) as u32,
                        0xBA => h = uint(&d[a..b]) as u32,
                        _ => {}
                    }
                }
            }
            0xE1 => {
                for (id, a, b) in elements(d, a, b) {
                    match id {
                        0xB5 => rate = float(&d[a..b]),
                        0x9F => ch = uint(&d[a..b]) as u16,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let codec = match codec_id.as_str() {
        "V_MPEG4/ISO/AVC" => Codec::H264,
        "V_MPEGH/ISO/HEVC" => Codec::Hevc,
        "V_AV1" => Codec::Av1,
        "V_VP9" => Codec::Vp9,
        "V_VP8" => Codec::Vp8,
        c if c.starts_with("A_AAC") => Codec::Aac,
        "A_MPEG/L3" | "A_MPEG/L2" => Codec::Mp3,
        "A_OPUS" => Codec::Opus,
        "A_VORBIS" => Codec::Vorbis,
        "A_FLAC" => Codec::Flac,
        "A_AC3" => Codec::Ac3,
        "A_EAC3" => Codec::Eac3,
        "A_ALAC" => Codec::Alac,
        _ => return None,
    };
    if (ty == 1) != codec.is_video() {
        return None;
    }
    let rate = rate.round() as u32;
    let scale = if codec.is_video() {
        90_000
    } else if codec == Codec::Opus {
        48_000
    } else {
        rate.max(1)
    };
    let mut info = TrackInfo::new(codec, scale);
    info.width = w;
    info.height = h;
    info.rate = if codec == Codec::Opus { 48000 } else { rate };
    info.channels = ch;
    info.lang = lang;
    info.config = match codec {
        Codec::Opus => media::opus_head_to_dops(&private).ok()?,
        Codec::Flac => private.strip_prefix(b"fLaC").unwrap_or(&private).to_vec(),
        Codec::Aac if private.is_empty() => {
            let fi = media::AAC_RATES.iter().position(|r| *r == rate).unwrap_or(4) as u8;
            media::aac_asc(if codec_id.contains("SBR") { 5 } else { 2 }, fi, ch as u8)
        }
        _ => private,
    };
    if matches!(codec, Codec::H264 | Codec::Hevc | Codec::Av1) && info.config.is_empty() {
        return None;
    }
    Some(MkvTrack { number, info, default_dur_ns, codec_delay_ns, frames: Vec::new(), discard: None, first: None })
}

/// Samples in one audio frame, when the codec's frame says.
fn frame_samples(t: &TrackInfo, data: &[u8]) -> Option<u32> {
    match t.codec {
        Codec::Opus => Some(media::opus_packet_samples(data)),
        Codec::Aac => {
            let core = media::asc_info(&t.config).map(|(r, _)| r).unwrap_or(t.rate).max(1);
            Some(1024 * t.rate / core)
        }
        Codec::Mp3 => media::mpa_header(data).map(|(_, n, r, _)| n * t.rate / r.max(1)),
        Codec::Ac3 | Codec::Eac3 => media::ac3_header(data).map(|f| f.samples),
        Codec::Flac => media::flac_frame_samples(data),
        _ => None,
    }
}

/// The frames of one Block / SimpleBlock body at `d[a..b]` (whose first byte is at file position `base + a`).
#[allow(clippy::too_many_arguments)]
fn block(d: &[u8], a: usize, b: usize, base: u64, cluster_tc: i64, scale_ns: u64, key: Option<bool>, discard: Option<i64>, tracks: &mut [MkvTrack]) {
    let Ok((num, nl)) = vint(d, a, false) else { return };
    let Some(t) = tracks.iter_mut().find(|t| t.number == num) else { return };
    let i = a + nl;
    if i + 3 > b {
        return;
    }
    let rel = i16::from_be_bytes([d[i], d[i + 1]]) as i64;
    let flags = d[i + 2];
    let key = key.unwrap_or(flags & 0x80 != 0) || !t.info.is_video();
    let pts = (cluster_tc + rel) * scale_ns as i64;
    let mut j = i + 3;
    let mut sizes: Vec<usize> = Vec::new();
    match (flags >> 1) & 3 {
        0 => sizes.push(b - j),
        lacing => {
            let Some(&count) = d.get(j) else { return };
            let n = count as usize + 1;
            j += 1;
            match lacing {
                1 => {
                    for _ in 0..n - 1 {
                        let mut s = 0;
                        while let Some(&x) = d.get(j) {
                            j += 1;
                            s += x as usize;
                            if x != 255 {
                                break;
                            }
                        }
                        sizes.push(s);
                    }
                }
                3 => {
                    let Ok((first, l)) = vint(d, j, false) else { return };
                    j += l;
                    let mut s = first as i64;
                    sizes.push(s as usize);
                    for _ in 1..n - 1 {
                        let Ok((raw, l)) = vint(d, j, false) else { return };
                        j += l;
                        s += raw as i64 - ((1i64 << (7 * l - 1)) - 1);
                        sizes.push(s.max(0) as usize);
                    }
                }
                _ => {
                    let each = (b - j) / n;
                    sizes = vec![each; n - 1];
                }
            }
            let used: usize = sizes.iter().sum();
            sizes.push((b - j).saturating_sub(used));
        }
    }
    let mut at = j;
    for (k, s) in sizes.into_iter().enumerate() {
        if at + s > b {
            break;
        }
        let data = &d[at..at + s];
        if t.first.is_none() && key {
            t.first = Some(data[..data.len().min(64)].to_vec());
        }
        let hint = if t.info.is_video() { None } else { frame_samples(&t.info, data) };
        let p = pts + (k as u64 * t.default_dur_ns) as i64;
        t.frames.push((base + at as u64, s as u32, p, key, hint));
        at += s;
    }
    if let Some(ns) = discard.filter(|n| *n > 0) {
        t.discard = Some((ns, t.frames.len()));
    }
}

fn cluster(d: &[u8], base: u64, scale_ns: u64, tracks: &mut [MkvTrack]) {
    let els = elements(d, 0, d.len());
    let tc = els.iter().find(|e| e.0 == 0xE7).map(|e| uint(&d[e.1..e.2]) as i64).unwrap_or(0);
    for (id, a, b) in els {
        match id {
            0xA3 => block(d, a, b, base, tc, scale_ns, None, None, tracks),
            0xA0 => {
                let kids = elements(d, a, b);
                let referenced = kids.iter().any(|k| k.0 == 0xFB);
                // DiscardPadding: a signed integer of nanoseconds.
                let discard = kids.iter().find(|k| k.0 == 0x75A2).map(|k| {
                    let v = &d[k.1..k.2];
                    let neg = v.first().is_some_and(|b| b & 0x80 != 0);
                    v.iter().fold(if neg { -1i64 } else { 0 }, |a, b| (a << 8) | *b as i64)
                });
                if let Some(blk) = kids.iter().find(|k| k.0 == 0xA1) {
                    block(d, blk.1, blk.2, base, tc, scale_ns, Some(!referenced), discard, tracks);
                }
            }
            _ => {}
        }
    }
}

/// Top-level children of a Segment.
const SEGMENT_CHILDREN: [u32; 8] = [0x1F43B675, 0x1C53BB6B, 0x1254C367, 0x1043A770, 0x1941A469, 0x114D9B74, 0x1549A966, 0x1654AE6B];

pub fn read_mkv(p: &Path) -> Res<Vec<TrackInfo>> {
    let mut f = File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let head = |f: &mut File, at: u64| -> Res<(u32, usize, Option<u64>)> {
        let h = read_at(f, at, 16.min((len - at) as usize))?;
        let (id, il) = vint(&h, 0, true)?;
        let (size, sl) = vint(&h, il, false)?;
        let unknown = size == (1u64 << (7 * sl)) - 1;
        Ok((id as u32, il + sl, (!unknown).then_some(size)))
    };
    // EBML header, then the Segment.
    let (_, hl, hs) = head(&mut f, 0)?;
    let seg_at = hl as u64 + hs.ok_or("bad EBML header")?;
    let (id, sl, ss) = head(&mut f, seg_at)?;
    if id != 0x18538067 {
        return Err("no Matroska segment".into());
    }
    let seg_data = seg_at + sl as u64;
    let seg_end = ss.map(|s| (seg_data + s).min(len)).unwrap_or(len);
    let mut scale_ns = 1_000_000u64;
    let mut tracks: Vec<MkvTrack> = Vec::new();
    let mut pos = seg_data;
    while pos + 2 < seg_end {
        let Ok((id, hl, size)) = head(&mut f, pos) else { break };
        let data = pos + hl as u64;
        match (id, size) {
            (0x1549A966, Some(s)) => {
                let d = read_at(&mut f, data, s as usize)?;
                for (id, a, b) in elements(&d, 0, d.len()) {
                    if id == 0x2AD7B1 {
                        scale_ns = uint(&d[a..b]).max(1);
                    }
                }
            }
            (0x1654AE6B, Some(s)) => {
                let d = read_at(&mut f, data, s as usize)?;
                for (id, a, b) in elements(&d, 0, d.len()) {
                    if id == 0xAE {
                        tracks.extend(mkv_track(&d, a, b));
                    }
                }
            }
            (0x1F43B675, Some(s)) => {
                let n = s.min(seg_end - data) as usize;
                if n > 1 << 30 {
                    return Err("a Matroska cluster over 1 GiB".into());
                }
                let d = read_at(&mut f, data, n)?;
                cluster(&d, data, scale_ns, &mut tracks);
            }
            (0x1F43B675, None) => {
                // A live recording's cluster: it runs until the next top-level element.
                let mut end = data;
                while end + 2 < seg_end {
                    let Ok((cid, chl, csize)) = head(&mut f, end) else { break };
                    if SEGMENT_CHILDREN.contains(&cid) {
                        break;
                    }
                    end += chl as u64 + csize.unwrap_or(0);
                }
                let d = read_at(&mut f, data, (end.min(seg_end) - data) as usize)?;
                cluster(&d, data, scale_ns, &mut tracks);
                pos = end;
                continue;
            }
            _ => {}
        }
        match size {
            Some(s) => pos = data + s,
            // Another element of unknown size: only its children follow.
            None => pos = data,
        }
    }
    let mut out = Vec::new();
    for mut t in tracks {
        if t.frames.is_empty() {
            continue;
        }
        t.frames.retain(|f| f.0 + f.1 as u64 <= len);
        let info = &mut t.info;
        let ts = info.timescale as i128;
        // Rounded: a delay stored in nanoseconds (21333333 for 1024 samples at 48 kHz) must come back exact.
        let to_ts = |ns: i64| ((ns as i128 * ts + 500_000_000).div_euclid(1_000_000_000)) as i64;
        let n = t.frames.len();
        if info.is_video() {
            let pts: Vec<i64> = t.frames.iter().map(|f| to_ts(f.2)).collect();
            let dts = if info.codec.reorders() { media::dts_from_pts(&pts) } else { pts.clone() };
            let default_dur = to_ts(t.default_dur_ns as i64).max(0) as u32;
            for k in 0..n {
                let dur = if k + 1 < n { (dts[k + 1] - dts[k]).max(0) as u32 } else if default_dur > 0 { default_dur } else if k > 0 { (dts[k] - dts[k - 1]).max(0) as u32 } else { 0 };
                let f = t.frames[k];
                info.samples.push(Sample { pos: f.0, size: f.1, dts: dts[k], cts: (pts[k] - dts[k]) as i32, dur, key: f.3 });
            }
            if info.codec == Codec::Vp9 && info.config.len() < 8 {
                info.config = media::vp9_vpcc(t.first.as_deref().unwrap_or(&[]), info.width, info.height);
            }
        } else {
            let exact = t.frames.iter().all(|f| f.4.is_some());
            let mut dts = to_ts(t.frames[0].2);
            for k in 0..n {
                let f = t.frames[k];
                let d = if !exact { to_ts(f.2) } else { dts };
                let dur = match f.4 {
                    Some(s) => s,
                    None if k + 1 < n => (to_ts(t.frames[k + 1].2) - d).max(0) as u32,
                    None => info.samples.last().map(|s| s.dur).unwrap_or(0),
                };
                info.samples.push(Sample { pos: f.0, size: f.1, dts: d, cts: 0, dur, key: true });
                dts = d + dur as i64;
            }
            // CodecDelay: the codec's own delay (Opus pre-skip, AAC priming) to drop at the start.
            info.start = to_ts(t.codec_delay_ns as i64);
            if let Some((ns, at)) = t.discard.filter(|(_, at)| *at == n) {
                let _ = at;
                info.end_trim = to_ts(ns).min(info.samples.last().map(|s| s.dur as i64).unwrap_or(0));
            }
            match info.codec {
                Codec::Opus => info.start = info.start.max(media::opus_pre_skip(&info.config) as i64),
                Codec::Ac3 | Codec::Eac3 => {
                    let fr = media::ac3_header(t.first.as_deref().unwrap_or(&[])).ok_or("AC-3 track without a readable first frame")?;
                    info.config = fr.config;
                    if info.rate == 0 {
                        info.rate = fr.rate;
                    }
                }
                Codec::Flac => {
                    if let Some((r, c)) = media::flac_info(&info.config) {
                        info.rate = r;
                        info.channels = c;
                    }
                }
                _ => {}
            }
        }
        out.push(t.info);
    }
    Ok(out)
}

#[cfg(test)]
mod adts_tests {
    use super::*;

    fn id3(body: &[u8]) -> Vec<u8> {
        let n = body.len();
        let mut t = b"ID3\x04\x00\x00".to_vec();
        t.extend([(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]);
        t.extend_from_slice(body);
        t
    }

    /// One ADTS frame (AAC LC, 44.1 kHz, stereo, no CRC) carrying `payload`.
    fn frame(payload: &[u8]) -> Vec<u8> {
        let len = 7 + payload.len();
        let mut f = vec![0xFF, 0xF1, 0x50, 0x80 | ((len >> 11) as u8 & 3), (len >> 3) as u8, ((len & 7) << 5) as u8 | 0x1F, 0xFC];
        f.extend_from_slice(payload);
        f
    }

    /// X's Spaces: a timestamp tag and a title tag before the first frame, as each segment begins.
    #[test]
    fn packed_audio_with_two_id3_tags_in_front_is_aac() {
        let dir = std::env::temp_dir().join(format!("dx-adts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("space.part");
        let seg = [id3(b"PRIV-timestamp"), id3(b"TIT3-title"), frame(&[1; 20]), frame(&[2; 30])].concat();
        std::fs::write(&p, [seg.clone(), seg].concat()).unwrap();
        assert_eq!(id3_skip(&std::fs::read(&p).unwrap()), 10 + 14 + 10 + 10);
        assert!(is_adts(&p));
        let t = read_adts(&p).unwrap();
        assert_eq!(t.samples.len(), 4);
        assert_eq!(t.samples[3].size, 30);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
