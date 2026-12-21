//! Joining a WebM/Matroska video file and a WebM/Matroska audio file (VP9 or AV1 with Opus or Vorbis, as YouTube
//! serves them) into one file, without re-encoding.
//!
//! The output keeps the inputs' track entries (renumbered 1 and 2) and their clusters interleaved by timecode, with
//! each block's track number rewritten in place, then a Cues index of the video's keyframe clusters, and a SeekHead
//! that points at Info, Tracks and Cues, so players seek straight away.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

type Res<T> = Result<T, String>;

const EBML: u32 = 0x1A45DFA3;
const SEGMENT: u32 = 0x18538067;
const SEEKHEAD: u32 = 0x114D9B74;
const INFO: u32 = 0x1549A966;
const TRACKS: u32 = 0x1654AE6B;
const CUES: u32 = 0x1C53BB6B;
const CLUSTER: u32 = 0x1F43B675;
const TIMECODE_SCALE: u32 = 0x2AD7B1;
const DURATION: u32 = 0x4489;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_UID: u32 = 0x73C5;
const TRACK_TYPE: u32 = 0x83;
const CLUSTER_TIMECODE: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const PREV_SIZE: u32 = 0xAB;
const POSITION: u32 = 0xA7;
const DOC_TYPE: u32 = 0x4282;
const VOID: u32 = 0xEC;

/// Reads a variable-length integer at `d[i..]`: (value, length). `keep_marker` keeps the length bit (element IDs).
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

/// All-ones in the size means "unknown size".
fn is_unknown_size(d: &[u8], i: usize, len: usize) -> bool {
    let (v, _) = vint(d, i, false).unwrap_or((0, 0));
    v == (1u64 << (7 * len)) - 1
}

struct El {
    id: u32,
    /// Offset of the data (after id and size).
    data: usize,
    size: usize,
    end: usize,
}

fn elements(d: &[u8], from: usize, to: usize) -> Res<Vec<El>> {
    let mut out = Vec::new();
    let mut i = from;
    while i < to {
        let (id, il) = vint(d, i, true)?;
        let (size, sl) = vint(d, i + il, false)?;
        if is_unknown_size(d, i + il, sl) {
            return Err("an element of unknown size (a live recording) can't be joined".into());
        }
        let data = i + il + sl;
        let end = data + size as usize;
        if end > to {
            return Err("truncated EBML element".into());
        }
        out.push(El { id: id as u32, data, size: size as usize, end });
        i = end;
    }
    Ok(out)
}

fn read_uint(d: &[u8], e: &El) -> u64 {
    d[e.data..e.end].iter().fold(0u64, |a, b| (a << 8) | *b as u64)
}

fn read_float(d: &[u8], e: &El) -> f64 {
    match e.size {
        4 => f32::from_be_bytes(d[e.data..e.end].try_into().unwrap()) as f64,
        8 => f64::from_be_bytes(d[e.data..e.end].try_into().unwrap()),
        _ => 0.0,
    }
}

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

/// A size written in exactly 8 bytes (patched later).
fn enc_size8(n: u64) -> [u8; 8] {
    let mut v = n.to_be_bytes();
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

/// One input: its track entry, timing, and clusters (offset in file, length, absolute timecode).
struct Input {
    file: File,
    track: Vec<u8>,
    old_number: u64,
    scale: u64,
    duration: f64,
    doc_type: String,
    clusters: Vec<(u64, u64, u64)>,
}

fn read_exact_at(f: &mut File, at: u64, n: usize) -> Res<Vec<u8>> {
    let mut v = vec![0u8; n];
    f.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
    f.read_exact(&mut v).map_err(|e| e.to_string())?;
    Ok(v)
}

/// Reads the id and size header of the element at `at`: (id, header length, data size).
fn header_at(f: &mut File, at: u64, file_len: u64) -> Res<(u32, usize, u64)> {
    let n = 12.min((file_len - at) as usize);
    let h = read_exact_at(f, at, n)?;
    let (id, il) = vint(&h, 0, true)?;
    let (size, sl) = vint(&h, il, false)?;
    if is_unknown_size(&h, il, sl) {
        return Err("an element of unknown size (a live recording) can't be joined".into());
    }
    Ok((id as u32, il + sl, size))
}

fn parse_input(path: &Path, want_type: u64) -> Res<Input> {
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    let (id, hl, size) = header_at(&mut file, 0, len)?;
    if id != EBML {
        return Err("not a Matroska/WebM file".into());
    }
    let ebml = read_exact_at(&mut file, hl as u64, size as usize)?;
    let doc_type = elements(&ebml, 0, ebml.len())?
        .iter()
        .find(|e| e.id == DOC_TYPE)
        .map(|e| String::from_utf8_lossy(&ebml[e.data..e.end]).to_string())
        .unwrap_or_else(|| "matroska".into());
    let seg_at = hl as u64 + size;
    let (id, shl, seg_size) = header_at(&mut file, seg_at, len)?;
    if id != SEGMENT {
        return Err("no Segment".into());
    }
    let data_start = seg_at + shl as u64;
    let seg_end = (data_start + seg_size).min(len);
    let mut pos = data_start;
    let mut scale = 1_000_000u64;
    let mut duration = 0.0;
    let mut track = None;
    let mut old_number = 1;
    let mut clusters = Vec::new();
    while pos < seg_end {
        let (id, hl, size) = header_at(&mut file, pos, len)?;
        let total = hl as u64 + size;
        match id {
            INFO => {
                let b = read_exact_at(&mut file, pos + hl as u64, size as usize)?;
                for e in elements(&b, 0, b.len())? {
                    match e.id {
                        TIMECODE_SCALE => scale = read_uint(&b, &e).max(1),
                        DURATION => duration = read_float(&b, &e),
                        _ => {}
                    }
                }
            }
            TRACKS => {
                let b = read_exact_at(&mut file, pos + hl as u64, size as usize)?;
                let entries = elements(&b, 0, b.len())?;
                let pick = entries
                    .iter()
                    .filter(|e| e.id == TRACK_ENTRY)
                    .find(|e| {
                        elements(&b, e.data, e.end)
                            .map(|k| k.iter().any(|x| x.id == TRACK_TYPE && read_uint(&b, x) == want_type))
                            .unwrap_or(false)
                    })
                    .or_else(|| entries.iter().find(|e| e.id == TRACK_ENTRY))
                    .ok_or("no track entry")?;
                for k in elements(&b, pick.data, pick.end)? {
                    if k.id == TRACK_NUMBER {
                        old_number = read_uint(&b, &k);
                    }
                }
                track = Some(b[pick.data..pick.end].to_vec());
            }
            CLUSTER => {
                // The cluster's own timecode is its first child, in the first bytes.
                let n = (size as usize).min(32);
                let b = read_exact_at(&mut file, pos + hl as u64, n)?;
                let (cid, cil) = vint(&b, 0, true)?;
                let tc = if cid as u32 == CLUSTER_TIMECODE {
                    let (cs, csl) = vint(&b, cil, false)?;
                    let s = cil + csl;
                    b[s..s + cs as usize].iter().fold(0u64, |a, x| (a << 8) | *x as u64)
                } else {
                    clusters.last().map(|c: &(u64, u64, u64)| c.2).unwrap_or(0)
                };
                clusters.push((pos, total, tc));
            }
            _ => {}
        }
        pos += total;
    }
    Ok(Input { file, track: track.ok_or("no Tracks")?, old_number, scale, duration, doc_type, clusters })
}

/// The track entry with a new number and UID.
fn renumber_track(entry: &[u8], number: u64) -> Res<Vec<u8>> {
    let mut body = Vec::new();
    for e in elements(entry, 0, entry.len())? {
        match e.id {
            TRACK_NUMBER => body.extend(el_uint(TRACK_NUMBER, number)),
            TRACK_UID => body.extend(el_uint(TRACK_UID, number)),
            _ => {
                body.extend(enc_id(e.id));
                body.extend(enc_size(e.size as u64));
                body.extend_from_slice(&entry[e.data..e.end]);
            }
        }
    }
    Ok(el(TRACK_ENTRY, &body))
}

/// A cluster rebuilt for the output: every block's track number set to `number`, PrevSize/Position dropped.
/// Also says whether its first block is a keyframe.
fn rewrite_cluster(c: &[u8], number: u64) -> Res<(Vec<u8>, bool)> {
    let mut body = Vec::with_capacity(c.len());
    let mut first_key: Option<bool> = None;
    let set_track = |blk: &mut [u8]| -> Res<()> {
        let (_, l) = vint(blk, 0, false)?;
        if l != 1 || number > 126 {
            return Err("unexpected block track number".into());
        }
        blk[0] = 0x80 | number as u8;
        Ok(())
    };
    for e in elements(c, 0, c.len())? {
        match e.id {
            PREV_SIZE | POSITION => {}
            SIMPLE_BLOCK => {
                let mut blk = c[e.data..e.end].to_vec();
                set_track(&mut blk)?;
                if first_key.is_none() {
                    first_key = Some(blk.get(3).is_some_and(|f| f & 0x80 != 0));
                }
                body.extend(el(SIMPLE_BLOCK, &blk));
            }
            BLOCK_GROUP => {
                let mut gb = Vec::new();
                for g in elements(c, e.data, e.end)? {
                    let mut x = c[g.data..g.end].to_vec();
                    if g.id == BLOCK {
                        set_track(&mut x)?;
                        first_key.get_or_insert(false);
                    }
                    gb.extend(el(g.id, &x));
                }
                body.extend(el(BLOCK_GROUP, &gb));
            }
            id => {
                body.extend(enc_id(id));
                body.extend(enc_size(e.size as u64));
                body.extend_from_slice(&c[e.data..e.end]);
            }
        }
    }
    Ok((el(CLUSTER, &body), first_key.unwrap_or(false)))
}

/// Joins `video` and `audio` (both Matroska/WebM) into `out`.
pub fn join(video: &Path, audio: &Path, out: &Path) -> Res<()> {
    let mut v = parse_input(video, 1)?;
    let mut a = parse_input(audio, 2)?;
    if v.scale != a.scale {
        return Err("the two files use different timecode scales".into());
    }
    let webm = v.doc_type == "webm" && a.doc_type == "webm";
    let doc = if webm { "webm" } else { "matroska" };

    let mut header = Vec::new();
    header.extend(el_uint(0x4286, 1)); // EBMLVersion
    header.extend(el_uint(0x42F7, 1)); // EBMLReadVersion
    header.extend(el_uint(0x42F2, 4)); // EBMLMaxIDLength
    header.extend(el_uint(0x42F3, 8)); // EBMLMaxSizeLength
    header.extend(el(DOC_TYPE, doc.as_bytes()));
    header.extend(el_uint(0x4287, 4)); // DocTypeVersion
    header.extend(el_uint(0x4285, 2)); // DocTypeReadVersion

    let mut info = el_uint(TIMECODE_SCALE, v.scale);
    info.extend(el(0x4D80, b"dx")); // MuxingApp
    info.extend(el(0x5741, b"dx")); // WritingApp
    info.extend(el(DURATION, &v.duration.max(a.duration).to_be_bytes()));
    let info = el(INFO, &info);
    let mut tracks = renumber_track(&v.track, 1)?;
    tracks.extend(renumber_track(&a.track, 2)?);
    let tracks = el(TRACKS, &tracks);

    let tmp = out.with_extension("mux.tmp");
    let file = File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let mut w = BufWriter::with_capacity(1 << 20, file);
    let wr = |w: &mut BufWriter<File>, b: &[u8]| w.write_all(b).map_err(|e| e.to_string());
    wr(&mut w, &el(EBML, &header))?;
    let seg_size_at = (el(EBML, &header).len() + enc_id(SEGMENT).len()) as u64;
    wr(&mut w, &enc_id(SEGMENT))?;
    wr(&mut w, &enc_size8(0))?;
    let data_start = seg_size_at + 8;
    // Room for the SeekHead, filled in at the end.
    const RESERVED: usize = 160;
    let mut void = enc_id(VOID);
    void.extend(enc_size8((RESERVED - 9) as u64));
    void.resize(RESERVED, 0);
    wr(&mut w, &void)?;
    let mut pos = data_start + RESERVED as u64;
    let info_pos = pos - data_start;
    wr(&mut w, &info)?;
    pos += info.len() as u64;
    let tracks_pos = pos - data_start;
    wr(&mut w, &tracks)?;
    pos += tracks.len() as u64;

    // Clusters, interleaved by timecode (video first on ties).
    let mut cues = Vec::new();
    let (mut iv, mut ia) = (0usize, 0usize);
    while iv < v.clusters.len() || ia < a.clusters.len() {
        let take_video = match (v.clusters.get(iv), a.clusters.get(ia)) {
            (Some(x), Some(y)) => x.2 <= y.2,
            (Some(_), None) => true,
            _ => false,
        };
        let (inp, k, number) = if take_video { (&mut v, &mut iv, 1u64) } else { (&mut a, &mut ia, 2u64) };
        let (at, len, tc) = inp.clusters[*k];
        *k += 1;
        let raw = read_exact_at(&mut inp.file, at, len as usize)?;
        let (_, il) = vint(&raw, 0, true)?;
        let (_, sl) = vint(&raw, il, false)?;
        let (cluster, key) = rewrite_cluster(&raw[il + sl..], number)?;
        if take_video && key {
            let mut tp = el_uint(0xF7, 1); // CueTrack
            tp.extend(el_uint(0xF1, pos - data_start)); // CueClusterPosition
            let mut cp = el_uint(0xB3, tc); // CueTime
            cp.extend(el(0xB7, &tp)); // CueTrackPositions
            cues.extend(el(0xBB, &cp)); // CuePoint
        }
        wr(&mut w, &cluster)?;
        pos += cluster.len() as u64;
    }
    let cues_pos = pos - data_start;
    let cues = el(CUES, &cues);
    wr(&mut w, &cues)?;
    pos += cues.len() as u64;
    w.flush().map_err(|e| e.to_string())?;
    let mut file = w.into_inner().map_err(|e| e.to_string())?;

    // SeekHead into the reserved room, the rest of it a Void; then the Segment's size.
    let seek = |id: u32, p: u64| {
        let mut s = el(0x53AB, &enc_id(id)); // SeekID
        s.extend(el_uint(0x53AC, p)); // SeekPosition
        el(0x4DBB, &s) // Seek
    };
    let mut sh = seek(INFO, info_pos);
    sh.extend(seek(TRACKS, tracks_pos));
    sh.extend(seek(CUES, cues_pos));
    let sh = el(SEEKHEAD, &sh);
    if sh.len() + 9 > RESERVED {
        return Err("seek head too large".into());
    }
    let mut room = sh;
    room.extend(enc_id(VOID));
    let left = RESERVED - room.len() - 8;
    room.extend(enc_size8(left as u64));
    room.resize(RESERVED, 0);
    file.seek(SeekFrom::Start(data_start)).map_err(|e| e.to_string())?;
    file.write_all(&room).map_err(|e| e.to_string())?;
    file.seek(SeekFrom::Start(seg_size_at)).map_err(|e| e.to_string())?;
    file.write_all(&enc_size8(pos - data_start)).map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())?;
    drop(file);
    std::fs::rename(&tmp, out).map_err(|e| e.to_string())?;
    Ok(())
}

/// Whether `path` starts with an EBML header (Matroska or WebM).
pub fn is_mkv(path: &Path) -> bool {
    let mut h = [0u8; 4];
    File::open(path).and_then(|mut f| f.read_exact(&mut h)).is_ok() && h == [0x1A, 0x45, 0xDF, 0xA3]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ebml_numbers_round_trip() {
        for n in [0u64, 1, 126, 127, 300, 16_382, 16_383, 1 << 30, (1 << 56) - 3] {
            let e = enc_size(n);
            assert_eq!(vint(&e, 0, false).unwrap(), (n, e.len()), "{n}");
        }
        assert_eq!(enc_id(CLUSTER), vec![0x1F, 0x43, 0xB6, 0x75]);
        assert_eq!(vint(&enc_id(CLUSTER), 0, true).unwrap().0 as u32, CLUSTER);
        let e = enc_size8(5);
        assert_eq!(vint(&e, 0, false).unwrap(), (5, 8));
    }

    #[test]
    fn rewrites_block_track_numbers() {
        // Cluster body: Timecode 0, SimpleBlock for track 1 (keyframe), PrevSize.
        let mut c = el_uint(CLUSTER_TIMECODE, 0);
        c.extend(el(SIMPLE_BLOCK, &[0x81, 0, 0, 0x80, 1, 2, 3]));
        c.extend(el_uint(PREV_SIZE, 9));
        let (out, key) = rewrite_cluster(&c, 2).unwrap();
        assert!(key);
        let inner = &out[4 + 1..];
        let els = elements(inner, 0, inner.len()).unwrap();
        assert_eq!(els.len(), 2, "PrevSize dropped");
        assert_eq!(inner[els[1].data], 0x82);
    }
}
