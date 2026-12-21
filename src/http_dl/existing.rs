//! Files already in the folder when a link or video download is added.
//!
//! Pure parts only (no network, no list): what a found file is, how to sample it, how to read a finished MP4's length
//! and picture height, and which saved records may be taken over. The driver (`driver/transfer.rs`, `stream_run.rs`)
//! does the asking.
//!
//! Seam for the take-over of another app's shorter file (needs the grant and copy step that torrents use): `Kind`
//! has no variant for it yet, and `driver/transfer.rs` marks where it would be offered.

use std::io::{Read, Seek, SeekFrom};

use serde::{Deserialize, Serialize};

use super::sidecar::Sidecar;

/// Size of each sample compared with the link.
pub const SAMPLE_LEN: u64 = 64 * 1024;
/// A finished video of Maglev's counts as the same one when its length is this close to the site's, in seconds.
pub const DURATION_SLACK: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A finished file with the name this download wants.
    Finished,
    /// Maglev's own part files and resume record for this link or video.
    Part,
}

/// What a track's `done` and `total` count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackUnit {
    /// Bytes of a part file (a plain link, or a video file fetched by ranges).
    #[default]
    Bytes,
    /// Whole segments of a stream track, so the sheet can say "212 of 530 parts".
    Parts,
}

/// One track of a part: `role` is `main`, `video` or `audio`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackFact {
    pub role: String,
    // u64, not usize: for a part file these are byte counts, which pass 4 GiB and would wrap on 32-bit phones.
    pub done: u64,
    pub total: u64,
    /// A record saved before this field counted bytes.
    #[serde(default)]
    pub unit: TrackUnit,
}

/// Bytes a found part holds, from the tracks that count bytes. A stream track counts whole segments, which are not
/// bytes: adding them in would show a few bytes held, no progress and too much space needed.
pub fn held_bytes(e: &Existing) -> u64 {
    e.tracks.iter().filter(|t| t.unit == TrackUnit::Bytes).map(|t| t.done).sum()
}

/// What the download waits on: the app asks the user (Keep file / Download again, or Continue / Start over).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Existing {
    pub kind: Kind,
    /// Maglev can open the file (it wrote it in this install). Another app's file can be seen but not read.
    pub own: bool,
    /// The bytes were compared with the link, or the length and picture height with the site's.
    pub checked: bool,
    pub size: Option<u64>,
    pub height: Option<u32>,
    pub duration_secs: Option<u64>,
    pub tracks: Vec<TrackFact>,
}

/// The video marks an add from a site read carries.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoMark {
    /// Site and video id, e.g. `youtube:abc`.
    pub origin: String,
    /// The quality: height, frame rate, sound format.
    pub key: String,
    pub duration_sec: Option<f64>,
    pub height: Option<u32>,
    /// A playlist add: a finished file of this name is skipped without asking.
    pub skip_existing: bool,
}

impl VideoMark {
    /// What the sidecar stores to recognise this video and quality later.
    pub fn sidecar_origin(&self) -> Option<String> {
        (!self.origin.is_empty()).then(|| format!("{}|{}", self.origin, self.key))
    }
}

/// Three samples (start, middle, end) of a file of `size` bytes; the whole file when it is smaller than three.
pub fn sample_slices(size: u64) -> Vec<(u64, u64)> {
    if size == 0 {
        return Vec::new();
    }
    if size <= SAMPLE_LEN * 3 {
        return vec![(0, size)];
    }
    vec![(0, SAMPLE_LEN), ((size - SAMPLE_LEN) / 2, SAMPLE_LEN), (size - SAMPLE_LEN, SAMPLE_LEN)]
}

/// May this saved record be continued by a new add? A video needs its own mark; a plain link needs the same link and
/// no mark (a link record never stands in for a video).
pub fn may_adopt(side: &Sidecar, link: &str, video_origin: Option<&str>) -> bool {
    match video_origin {
        Some(o) => side.origin.as_deref() == Some(o),
        None => side.origin.is_none() && side.url == link,
    }
}

/// Length in seconds and picture height of an MP4.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mp4Facts {
    pub duration_secs: f64,
    pub height: Option<u32>,
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// The boxes inside `buf`: (type, payload range).
fn boxes(buf: &[u8]) -> Vec<([u8; 4], std::ops::Range<usize>)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 8 <= buf.len() {
        let Some(size32) = be32(buf, at) else { break };
        let kind: [u8; 4] = buf[at + 4..at + 8].try_into().unwrap();
        let (head, size) = match size32 {
            0 => (8usize, buf.len() - at),
            1 => match be64(buf, at + 8) {
                Some(s) => (16usize, s as usize),
                None => break,
            },
            n => (8usize, n as usize),
        };
        if size < head || at.checked_add(size).map_or(true, |e| e > buf.len()) {
            break;
        }
        out.push((kind, at + head..at + size));
        at += size;
    }
    out
}

/// Reads `moov` from an MP4 and returns the movie's length and the tallest track's picture height. None for anything
/// that is not a readable MP4 (other containers, a cut-off file with no `moov`).
pub fn mp4_facts<R: Read + Seek>(r: &mut R) -> Option<Mp4Facts> {
    let total = r.seek(SeekFrom::End(0)).ok()?;
    let mut at = 0u64;
    while at + 8 <= total {
        r.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 16];
        let got = r.read(&mut head).ok()?;
        if got < 8 {
            return None;
        }
        let size32 = u32::from_be_bytes(head[0..4].try_into().ok()?) as u64;
        let size = match size32 {
            0 => total - at,
            1 => u64::from_be_bytes(head[8..16].try_into().ok()?),
            n => n,
        };
        let header = if size32 == 1 { 16 } else { 8 };
        if size < header || at + size > total {
            return None;
        }
        if &head[4..8] == b"moov" {
            // A movie header is tiny; a huge one is not an MP4 we want to hold in memory.
            if size - header > 32 * 1024 * 1024 {
                return None;
            }
            let mut body = vec![0u8; (size - header) as usize];
            r.seek(SeekFrom::Start(at + header)).ok()?;
            r.read_exact(&mut body).ok()?;
            return facts_of_moov(&body);
        }
        at += size;
    }
    None
}

fn facts_of_moov(moov: &[u8]) -> Option<Mp4Facts> {
    let mut duration = None;
    let mut height: Option<u32> = None;
    for (kind, range) in boxes(moov) {
        let body = &moov[range];
        match &kind {
            b"mvhd" => {
                let v = *body.first()?;
                let (scale, dur) = if v == 1 { (be32(body, 20)?, be64(body, 24)?) } else { (be32(body, 12)?, be32(body, 16)? as u64) };
                if scale > 0 {
                    duration = Some(dur as f64 / scale as f64);
                }
            }
            b"trak" => {
                for (k2, r2) in boxes(body) {
                    if &k2 == b"tkhd" {
                        let t = &body[r2];
                        let at = if *t.first()? == 1 { 88 } else { 76 };
                        if let Some(h) = be32(t, at) {
                            let h = h >> 16;
                            if h > 0 {
                                height = Some(height.map_or(h, |x| x.max(h)));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Some(Mp4Facts { duration_secs: duration?, height })
}

/// Is a finished file of Maglev's the video the site just described? The length must be within a second and, when the
/// site gave a height, the picture height must be equal. With no length from the site nothing can be said.
pub fn video_matches(f: &Mp4Facts, want_secs: Option<f64>, want_height: Option<u32>) -> bool {
    let Some(w) = want_secs else { return false };
    (f.duration_secs - w).abs() <= DURATION_SLACK && want_height.map_or(true, |h| f.height == Some(h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // A stream track's counts are parts for the sheet; a fact saved before `unit` existed counted bytes.
    #[test]
    fn track_units_read_and_default() {
        let old: TrackFact = serde_json::from_str(r#"{"role":"main","done":40,"total":100}"#).unwrap();
        assert_eq!(old.unit, TrackUnit::Bytes);
        let s = TrackFact { role: "video".into(), done: 212, total: 530, unit: TrackUnit::Parts };
        assert!(serde_json::to_string(&s).unwrap().contains(r#""unit":"parts""#));
    }

    #[test]
    fn held_bytes_skip_tracks_that_count_parts() {
        let fact = |done, unit| TrackFact { role: "main".into(), done, total: 1_000_000, unit };
        let found = |tracks| Existing { kind: Kind::Part, own: true, checked: true, size: None, height: None, duration_secs: None, tracks };
        assert_eq!(held_bytes(&found(vec![fact(40_000, TrackUnit::Bytes), fact(60_000, TrackUnit::Bytes)])), 100_000);
        // 212 finished segments are not 212 bytes.
        assert_eq!(held_bytes(&found(vec![fact(212, TrackUnit::Parts), fact(90, TrackUnit::Parts)])), 0);
        assert_eq!(held_bytes(&found(vec![fact(212, TrackUnit::Parts), fact(5_000, TrackUnit::Bytes)])), 5_000);
    }

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn mp4(secs: u32, height: u32, moov_last: bool) -> Vec<u8> {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&(secs * 1000).to_be_bytes());
        let mut tkhd = vec![0u8; 84];
        tkhd[76..80].copy_from_slice(&(height << 16).to_be_bytes());
        let mut moov_body = bx(b"mvhd", &mvhd);
        moov_body.extend(bx(b"trak", &bx(b"tkhd", &tkhd)));
        let moov = bx(b"moov", &moov_body);
        let mdat = bx(b"mdat", &[7u8; 50]);
        let mut out = bx(b"ftyp", b"isom0000");
        if moov_last {
            out.extend(mdat);
            out.extend(moov);
        } else {
            out.extend(moov);
            out.extend(mdat);
        }
        out
    }

    #[test]
    fn reads_length_and_height_wherever_moov_sits() {
        for last in [false, true] {
            let f = mp4_facts(&mut Cursor::new(mp4(596, 1080, last))).unwrap();
            assert_eq!(f, Mp4Facts { duration_secs: 596.0, height: Some(1080) });
        }
    }

    #[test]
    fn other_files_and_cut_off_ones_read_as_none() {
        assert!(mp4_facts(&mut Cursor::new(b"not a video at all".to_vec())).is_none());
        let mut cut = mp4(10, 720, true);
        cut.truncate(cut.len() - 20);
        assert!(mp4_facts(&mut Cursor::new(cut)).is_none());
        assert!(mp4_facts(&mut Cursor::new(Vec::new())).is_none());
    }

    #[test]
    fn same_video_needs_length_within_a_second_and_the_same_height() {
        let f = Mp4Facts { duration_secs: 596.0, height: Some(1080) };
        assert!(video_matches(&f, Some(596.6), Some(1080)));
        assert!(!video_matches(&f, Some(598.0), Some(1080)));
        assert!(!video_matches(&f, Some(596.0), Some(720)));
        assert!(video_matches(&f, Some(596.0), None));
        // The site gave no length: never claimed to be the same.
        assert!(!video_matches(&f, None, Some(1080)));
    }

    #[test]
    fn samples_cover_start_middle_end_or_the_whole_small_file() {
        assert!(sample_slices(0).is_empty());
        assert_eq!(sample_slices(100), vec![(0, 100)]);
        let s = sample_slices(10_000_000);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0], (0, SAMPLE_LEN));
        assert_eq!(s[2], (10_000_000 - SAMPLE_LEN, SAMPLE_LEN));
        assert!(s[1].0 > s[0].0 && s[1].0 < s[2].0);
    }

    #[test]
    fn a_record_is_adopted_only_by_the_same_link_or_the_same_video() {
        let link = Sidecar::new("https://x.test/a.bin?sig=1", "a.bin", Some(5), None);
        assert!(may_adopt(&link, "https://x.test/a.bin", None));
        assert!(!may_adopt(&link, "https://x.test/other.bin", None));
        assert!(!may_adopt(&link, "https://x.test/a.bin", Some("youtube:a|1080")));
        let vid = Sidecar::new("https://cdn.test/s?sig=9", "v.mp4", Some(5), None).with_origin(Some("youtube:a|1080".into()));
        assert!(may_adopt(&vid, "https://cdn.test/other", Some("youtube:a|1080")));
        assert!(!may_adopt(&vid, "https://cdn.test/s", Some("youtube:a|720")));
        // A video record is never taken for a plain link's.
        assert!(!may_adopt(&vid, "https://cdn.test/s", None));
    }

    #[test]
    fn the_sidecar_mark_joins_the_video_and_its_quality() {
        let m = VideoMark { origin: "youtube:a".into(), key: "1080|mp4".into(), ..Default::default() };
        assert_eq!(m.sidecar_origin().as_deref(), Some("youtube:a|1080|mp4"));
        assert_eq!(VideoMark::default().sidecar_origin(), None);
    }
}
