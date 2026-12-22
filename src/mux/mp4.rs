//! Joining a fragmented-MP4 video file and a fragmented-MP4 audio file (what YouTube, Vimeo and every DASH site
//! serve) into one MP4, without re-encoding and in constant memory.
//!
//! The output is a fragmented MP4: one `moov` holding both tracks (renumbered 1 and 2), then each input's
//! `moof`+`mdat` chunks interleaved by decode time, with the track ids and sequence numbers patched in place so every
//! data offset stays valid, then an `mfra` index so players seek without scanning. The inputs' `sidx` boxes are
//! dropped (their offsets no longer hold).

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

type Res<T> = Result<T, String>;

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn be64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}
fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_be_bytes());
}
fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_be_bytes());
}

/// A box inside a buffer: type, where it starts, header length, total size.
#[derive(Debug, Clone, Copy)]
struct Bx {
    typ: [u8; 4],
    start: usize,
    hdr: usize,
    size: usize,
}

impl Bx {
    fn body(&self) -> std::ops::Range<usize> {
        self.start + self.hdr..self.start + self.size
    }
}

/// The boxes laid end to end in `buf[from..to]`.
fn boxes_in(buf: &[u8], from: usize, to: usize) -> Res<Vec<Bx>> {
    let mut out = Vec::new();
    let mut i = from;
    while i + 8 <= to {
        let mut size = be32(buf, i) as usize;
        let typ: [u8; 4] = buf[i + 4..i + 8].try_into().unwrap();
        let mut hdr = 8;
        if size == 1 {
            if i + 16 > to {
                return Err("truncated box header".into());
            }
            size = be64(buf, i + 8) as usize;
            hdr = 16;
        } else if size == 0 {
            size = to - i;
        }
        if size < hdr || i + size > to {
            return Err(format!("bad {} box", String::from_utf8_lossy(&typ)));
        }
        out.push(Bx { typ, start: i, hdr, size });
        i += size;
    }
    Ok(out)
}

fn child(buf: &[u8], parent: &Bx, typ: &[u8; 4]) -> Option<Bx> {
    let r = parent.body();
    boxes_in(buf, r.start, r.end).ok()?.into_iter().find(|b| &b.typ == typ)
}

/// A top-level box of a file: type, offset, header length, total size.
#[derive(Debug, Clone, Copy)]
struct TopBox {
    typ: [u8; 4],
    start: u64,
    size: u64,
}

fn top_boxes(f: &mut File) -> Res<Vec<TopBox>> {
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let mut out = Vec::new();
    let mut pos = 0u64;
    let mut h = [0u8; 16];
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
        f.read_exact(&mut h[..8]).map_err(|e| e.to_string())?;
        let mut size = be32(&h, 0) as u64;
        let typ: [u8; 4] = h[4..8].try_into().unwrap();
        if size == 1 {
            f.read_exact(&mut h[8..16]).map_err(|e| e.to_string())?;
            size = be64(&h, 8);
        } else if size == 0 {
            size = len - pos;
        }
        if size < 8 || pos + size > len {
            return Err(format!("truncated {} box at {pos}", String::from_utf8_lossy(&typ)));
        }
        out.push(TopBox { typ, start: pos, size });
        pos += size;
    }
    Ok(out)
}

fn read_at(f: &mut File, start: u64, len: u64) -> Res<Vec<u8>> {
    if len > 256 << 20 {
        return Err("a header box is unreasonably large".into());
    }
    let mut v = vec![0u8; len as usize];
    f.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    f.read_exact(&mut v).map_err(|e| e.to_string())?;
    Ok(v)
}

/// The one track of an input and how its fragments are laid out.
struct Input {
    file: File,
    ftyp: Option<Vec<u8>>,
    mvhd: Vec<u8>,
    trak: Vec<u8>,
    trex: Option<Vec<u8>>,
    timescale: u32,

    /// (moof offset, chunk length up to the next moof, decode time, fragment duration).
    chunks: Vec<(u64, u64, u64, u64)>,
}

fn full_box_version(buf: &[u8], b: &Bx) -> u8 {
    buf[b.body().start]
}

fn parse_input(path: &Path, want: &[u8; 4]) -> Res<Input> {
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let tops = top_boxes(&mut file)?;
    let moov_b = tops.iter().find(|b| &b.typ == b"moov").ok_or("no moov box")?;
    let moov = read_at(&mut file, moov_b.start, moov_b.size)?;
    let ftyp = tops.iter().find(|b| &b.typ == b"ftyp").map(|b| read_at(&mut file, b.start, b.size)).transpose()?;
    let root = boxes_in(&moov, 0, moov.len())?;
    let moov_box = root.first().ok_or("empty moov")?;
    let kids = boxes_in(&moov, moov_box.body().start, moov_box.body().end)?;
    let mvhd = kids.iter().find(|b| &b.typ == b"mvhd").ok_or("no mvhd")?;
    // The track whose handler is `want` (vide or soun), else the first.
    let traks: Vec<&Bx> = kids.iter().filter(|b| &b.typ == b"trak").collect();
    let handler = |t: &Bx| -> Option<[u8; 4]> {
        let mdia = child(&moov, t, b"mdia")?;
        let hdlr = child(&moov, &mdia, b"hdlr")?;
        let at = hdlr.body().start + 8;
        Some(moov.get(at..at + 4)?.try_into().ok()?)
    };
    let trak = *traks
        .iter()
        .find(|t| handler(t).as_ref() == Some(want))
        .or(traks.first())
        .ok_or("no track")?;
    let tkhd = child(&moov, trak, b"tkhd").ok_or("no tkhd")?;
    let v = full_box_version(&moov, &tkhd);
    let id_at = tkhd.body().start + if v == 1 { 20 } else { 12 };
    let old_id = be32(&moov, id_at);
    let mdia = child(&moov, trak, b"mdia").ok_or("no mdia")?;
    let mdhd = child(&moov, &mdia, b"mdhd").ok_or("no mdhd")?;
    let v = full_box_version(&moov, &mdhd);
    let timescale = be32(&moov, mdhd.body().start + if v == 1 { 20 } else { 12 });
    let mut trex = None;
    let mut default_dur = 0u32;
    if let Some(mvex) = kids.iter().find(|b| &b.typ == b"mvex") {
        for t in boxes_in(&moov, mvex.body().start, mvex.body().end)? {
            if &t.typ == b"trex" && be32(&moov, t.body().start + 4) == old_id {
                default_dur = be32(&moov, t.body().start + 12);
                trex = Some(moov[t.start..t.start + t.size].to_vec());
            }
        }
    }

    // Fragments: each moof and what follows it up to the next moof (its mdat, maybe emsg) is one chunk. Segment
    // boxes (styp, sidx, ssix, prft) between fragments are left out: their times and track ids are the input's, and
    // a sidx naming the wrong track misleads players about the joined file's duration.
    let moofs: Vec<&TopBox> = tops.iter().filter(|b| &b.typ == b"moof").collect();
    if moofs.is_empty() {
        return Err("not a fragmented MP4".into());
    }
    let file_len = file.metadata().map_err(|e| e.to_string())?.len();
    let mut chunks = Vec::with_capacity(moofs.len());
    for (k, m) in moofs.iter().enumerate() {
        let next = moofs.get(k + 1).map(|n| n.start).unwrap_or(file_len);
        let end = tops
            .iter()
            .filter(|b| b.start > m.start && b.start < next && matches!(&b.typ, b"mfra" | b"styp" | b"sidx" | b"ssix" | b"prft"))
            .map(|b| b.start)
            .next()
            .unwrap_or(next);
        let buf = read_at(&mut file, m.start, m.size)?;
        let (dt, dur) = fragment_time(&buf, default_dur)?;
        chunks.push((m.start, end - m.start, dt, dur));
    }
    Ok(Input {
        file,
        ftyp,
        mvhd: moov[mvhd.start..mvhd.start + mvhd.size].to_vec(),
        trak: moov[trak.start..trak.start + trak.size].to_vec(),
        trex,
        timescale: timescale.max(1),

        chunks,
    })
}

/// Decode time (tfdt) and duration (trun sample durations, else tfhd/trex defaults) of a moof.
fn fragment_time(moof: &[u8], trex_default: u32) -> Res<(u64, u64)> {
    let top = boxes_in(moof, 0, moof.len())?;
    let m = top.first().ok_or("empty moof")?;
    let traf = child(moof, m, b"traf").ok_or("moof without traf")?;
    let mut dt = 0;
    let mut default_dur = trex_default as u64;
    let mut dur = 0u64;
    for b in boxes_in(moof, traf.body().start, traf.body().end)? {
        let body = b.body().start;
        match &b.typ {
            b"tfdt" => dt = if moof[body] == 1 { be64(moof, body + 4) } else { be32(moof, body + 4) as u64 },
            b"tfhd" => {
                let flags = be32(moof, body) & 0xFF_FFFF;
                let mut at = body + 8;
                if flags & 0x1 != 0 {
                    at += 8;
                }
                if flags & 0x2 != 0 {
                    at += 4;
                }
                if flags & 0x8 != 0 {
                    default_dur = be32(moof, at) as u64;
                }
            }
            b"trun" => {
                let flags = be32(moof, body) & 0xFF_FFFF;
                let count = be32(moof, body + 4) as u64;
                let mut at = body + 8;
                if flags & 0x1 != 0 {
                    at += 4;
                }
                if flags & 0x4 != 0 {
                    at += 4;
                }
                let per = [0x100, 0x200, 0x400, 0x800].iter().filter(|f| flags & **f != 0).count() * 4;
                if flags & 0x100 != 0 {
                    for s in 0..count as usize {
                        let p = at + s * per;
                        if p + 4 > b.start + b.size {
                            break;
                        }
                        dur += be32(moof, p) as u64;
                    }
                } else {
                    dur += default_dur * count;
                }
            }
            _ => {}
        }
    }
    Ok((dt, dur))
}

/// Rewrites a moof for its new place: track id, sequence number, and any absolute base data offset.
/// Renumbers a fragment for the joined file: track id, sequence number, base data offset (moved from `old_pos` to
/// `new_pos`) and decode time (`shift` earlier, so the joined file starts near zero).
fn patch_moof(moof: &mut [u8], new_id: u32, seq: u32, old_pos: u64, new_pos: u64, shift: u64) -> Res<()> {
    let top = boxes_in(moof, 0, moof.len())?;
    let m = *top.first().ok_or("empty moof")?;
    for b in boxes_in(moof, m.body().start, m.body().end)? {
        match &b.typ {
            b"mfhd" => put32(moof, b.body().start + 4, seq),
            b"traf" => {
                if let Some(tfhd) = child(moof, &b, b"tfhd") {
                    let body = tfhd.body().start;
                    let flags = be32(moof, body) & 0xFF_FFFF;
                    put32(moof, body + 4, new_id);
                    if flags & 0x1 != 0 {
                        let old = be64(moof, body + 8);
                        put64(moof, body + 8, new_pos + old.saturating_sub(old_pos));
                    }
                }
                if let Some(tfdt) = child(moof, &b, b"tfdt").filter(|_| shift > 0) {
                    let body = tfdt.body().start;
                    if moof[body] == 1 {
                        let t = be64(moof, body + 4);
                        put64(moof, body + 4, t.saturating_sub(shift));
                    } else {
                        let t = be32(moof, body + 4) as u64;
                        put32(moof, body + 4, t.saturating_sub(shift) as u32);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn with_track_id(trak: &[u8], id: u32) -> Res<Vec<u8>> {
    let mut t = trak.to_vec();
    let root = boxes_in(&t, 0, t.len())?;
    let tkhd = child(&t, root.first().ok_or("empty trak")?, b"tkhd").ok_or("no tkhd")?;
    let v = t[tkhd.body().start];
    let at = tkhd.body().start + if v == 1 { 20 } else { 12 };
    put32(&mut t, at, id);
    Ok(t)
}

fn mk_box(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + body.len());
    v.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    v.extend_from_slice(typ);
    v.extend_from_slice(body);
    v
}

/// Joins `video` and `audio` (both fragmented MP4) into `out`.
pub fn join(video: &Path, audio: &Path, out: &Path) -> Res<()> {
    let mut v = parse_input(video, b"vide")?;
    let mut a = parse_input(audio, b"soun")?;

    // mvhd: the video's, with the longer duration and the next free track id.
    let mut mvhd = v.mvhd.clone();
    let mb = boxes_in(&mvhd, 0, mvhd.len())?[0];
    let ver = mvhd[mb.body().start];
    let mv_ts = be32(&mvhd, mb.body().start + if ver == 1 { 20 } else { 12 }).max(1) as u64;
    // Streams cut from a long-running encoder (HLS/DASH from broadcasters) start at decode times hours in; both
    // tracks move back by the same span of seconds so the file starts near zero, still in sync.
    let first = |i: &Input| i.chunks.first().map(|c| c.2 as f64 / i.timescale as f64).unwrap_or(0.0);
    let base = first(&v).min(first(&a));
    let shift_of = |i: &Input| {
        let f = i.chunks.first().map(|c| c.2).unwrap_or(0);
        ((base * i.timescale as f64).floor() as u64).min(f)
    };
    let (v_shift, a_shift) = (shift_of(&v), shift_of(&a));
    let secs = |i: &Input, shift: u64| {
        i.chunks.last().map(|c| (c.2 + c.3).saturating_sub(shift) as f64 / i.timescale as f64).unwrap_or(0.0)
    };
    let total = (secs(&v, v_shift).max(secs(&a, a_shift)) * mv_ts as f64).round() as u64;
    if ver == 1 {
        put64(&mut mvhd, mb.body().start + 24, total);
    } else {
        put32(&mut mvhd, mb.body().start + 16, total.min(u32::MAX as u64) as u32);
    }
    let end = mb.start + mb.size;
    put32(&mut mvhd, end - 4, 3);

    let trex_for = |i: &Input, id: u32| -> Vec<u8> {
        match &i.trex {
            Some(t) => {
                let mut t = t.clone();
                put32(&mut t, 12, id);
                t
            }
            None => {
                let mut body = vec![0u8; 24];
                put32(&mut body, 4, id);
                put32(&mut body, 8, 1);
                mk_box(b"trex", &body)
            }
        }
    };
    let mut mehd_body = vec![1u8, 0, 0, 0];
    mehd_body.extend_from_slice(&total.to_be_bytes());
    let mut mvex_body = mk_box(b"mehd", &mehd_body);
    mvex_body.extend(trex_for(&v, 1));
    mvex_body.extend(trex_for(&a, 2));
    let mut moov_body = mvhd;
    moov_body.extend(with_track_id(&v.trak, 1)?);
    moov_body.extend(with_track_id(&a.trak, 2)?);
    moov_body.extend(mk_box(b"mvex", &mvex_body));
    let moov = mk_box(b"moov", &moov_body);

    // ftyp: isom/iso6 plus the video's own compatible brands.
    let mut brands: Vec<[u8; 4]> = vec![*b"isom", *b"iso6", *b"mp41"];
    if let Some(f) = &v.ftyp {
        for c in f[16.min(f.len())..].chunks_exact(4) {
            let b: [u8; 4] = c.try_into().unwrap();
            if !brands.contains(&b) && &b != b"dash" {
                brands.push(b);
            }
        }
    }
    let mut ftyp_body = b"isom".to_vec();
    ftyp_body.extend_from_slice(&512u32.to_be_bytes());
    for b in &brands {
        ftyp_body.extend_from_slice(b);
    }
    let ftyp = mk_box(b"ftyp", &ftyp_body);

    let tmp = out.with_extension("mux.tmp");
    let file = File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let mut w = BufWriter::with_capacity(1 << 20, file);
    let wr = |w: &mut BufWriter<File>, b: &[u8]| w.write_all(b).map_err(|e| e.to_string());
    wr(&mut w, &ftyp)?;
    wr(&mut w, &moov)?;
    let mut pos = (ftyp.len() + moov.len()) as u64;

    // Interleave by decode time in seconds, video first on ties.
    let (mut iv, mut ia) = (0usize, 0usize);
    let mut seq = 1u32;
    // (track, time in its timescale, moof offset) for the mfra index.
    let mut index: Vec<(u32, u64, u64)> = Vec::new();
    while iv < v.chunks.len() || ia < a.chunks.len() {
        let tv = v.chunks.get(iv).map(|c| c.2 as f64 / v.timescale as f64);
        let ta = a.chunks.get(ia).map(|c| c.2 as f64 / a.timescale as f64);
        let take_video = match (tv, ta) {
            (Some(x), Some(y)) => x <= y,
            (Some(_), None) => true,
            _ => false,
        };
        let (inp, k, id, shift) = if take_video { (&mut v, &mut iv, 1u32, v_shift) } else { (&mut a, &mut ia, 2u32, a_shift) };
        let (start, len, dt, _) = inp.chunks[*k];
        *k += 1;
        // The moof first (patched), then the rest of the chunk copied as is.
        inp.file.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
        let mut hdr = [0u8; 16];
        inp.file.read_exact(&mut hdr[..8]).map_err(|e| e.to_string())?;
        let mut moof_size = be32(&hdr, 0) as u64;
        if moof_size == 1 {
            inp.file.read_exact(&mut hdr[8..16]).map_err(|e| e.to_string())?;
            moof_size = be64(&hdr, 8);
        }
        let mut moof = read_at(&mut inp.file, start, moof_size)?;
        patch_moof(&mut moof, id, seq, start, pos, shift)?;
        seq += 1;
        index.push((id, dt.saturating_sub(shift), pos));
        wr(&mut w, &moof)?;
        let rest = len - moof_size;
        let mut r = BufReader::with_capacity(1 << 20, (&mut inp.file).take(rest));
        let copied = io::copy(&mut r, &mut w).map_err(|e| e.to_string())?;
        if copied != rest {
            return Err("an input file ended early".into());
        }
        pos += len;
    }

    // mfra: one tfra per track (version 1: 64-bit time and offset, 1-byte traf/trun/sample numbers), then mfro.
    let mut mfra_body = Vec::new();
    for id in [1u32, 2] {
        let entries: Vec<&(u32, u64, u64)> = index.iter().filter(|e| e.0 == id).collect();
        let mut body = vec![1u8, 0, 0, 0];
        body.extend_from_slice(&id.to_be_bytes());
        body.extend_from_slice(&0u32.to_be_bytes()); // length sizes: all 1 byte
        body.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for e in entries {
            body.extend_from_slice(&e.1.to_be_bytes());
            body.extend_from_slice(&e.2.to_be_bytes());
            body.extend_from_slice(&[1, 1, 1]);
        }
        mfra_body.extend(mk_box(b"tfra", &body));
    }
    let mfra_len = (8 + mfra_body.len() + 16) as u32;
    let mut mfro_body = vec![0u8; 4];
    mfro_body.extend_from_slice(&mfra_len.to_be_bytes());
    mfra_body.extend(mk_box(b"mfro", &mfro_body));
    wr(&mut w, &mk_box(b"mfra", &mfra_body))?;
    w.flush().map_err(|e| e.to_string())?;
    drop(w);
    std::fs::rename(&tmp, out).map_err(|e| e.to_string())?;
    Ok(())
}

/// Whether `path` starts like an MP4 (ftyp, or styp/moov/moof first).
pub fn is_mp4(path: &Path) -> bool {
    let mut h = [0u8; 8];
    File::open(path).and_then(|mut f| f.read_exact(&mut h)).is_ok() && matches!(&h[4..8], b"ftyp" | b"styp" | b"moov" | b"moof" | b"sidx")
}
