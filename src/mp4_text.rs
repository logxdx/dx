//! A soft subtitle track for an MP4: a 3GPP timed-text (`tx3g`) track, the kind `ffmpeg -c:s mov_text` writes and
//! that Android's own player (Media3), VLC, mpv and MX Player list as a subtitle track.
//!
//! The track has one sample per stretch of time (see [`crate::subtitle_cues::layout`]): a 16-bit length and the UTF-8
//! text, nothing for an empty stretch. All of a track's samples sit in one chunk, so its tables are one entry each. The
//! sample description copies ffmpeg's defaults (white text, centred, at the bottom, font "Serif"), which every player
//! above reads. The media clock counts milliseconds. Pure: tested on any host.

use crate::subtitle_cues::Sample;

/// The media clock of a text track: milliseconds.
const TIMESCALE: u32 = 1000;
/// The alternate group of every subtitle track (ffmpeg uses the subtitle stream type, 3): a player shows one at a time.
const GROUP: u16 = 3;

/// What one text track needs besides its samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextTrack<'a> {
    pub track_id: u32,
    /// The clock of the movie (`mvhd`), which `tkhd` counts its length in.
    pub movie_timescale: u32,
    /// Three lowercase letters (ISO 639-2/T); anything else is written as `und`.
    pub language: &'a str,
    /// The name players show for the track (the handler name), such as "English".
    pub name: &'a str,
    /// The picture's width and height as `tkhd` holds them (16.16 fixed point), 0 when there is no picture.
    pub width: u32,
    pub height: u32,
}

fn make_box(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    out
}

/// A full box: version, 24 bits of flags, then the body.
fn full_box(typ: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + body.len());
    b.push(version);
    b.extend_from_slice(&flags.to_be_bytes()[1..]);
    b.extend_from_slice(body);
    make_box(typ, &b)
}

/// The bytes of every sample, back to back, as the media data box holds them.
pub fn sample_data(samples: &[Sample]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in samples {
        out.extend_from_slice(&sample(s));
    }
    out
}

/// One tx3g sample: the text's byte length and the text. Text that doesn't fit 16 bits is cut at a character boundary.
fn sample(s: &Sample) -> Vec<u8> {
    let mut end = s.text.len().min(u16::MAX as usize);
    while !s.text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = Vec::with_capacity(2 + end);
    out.extend_from_slice(&(end as u16).to_be_bytes());
    out.extend_from_slice(&s.text.as_bytes()[..end]);
    out
}

/// The packed language of `mdhd`: three letters, five bits each, `und` when it isn't three lowercase letters.
pub fn packed_language(code: &str) -> u16 {
    let b = code.as_bytes();
    let ok = b.len() == 3 && b.iter().all(|c| c.is_ascii_lowercase());
    let b = if ok { b } else { b"und" };
    (u16::from(b[0] - 0x60) << 10) | (u16::from(b[1] - 0x60) << 5) | u16::from(b[2] - 0x60)
}

/// The `trak` of a text track whose samples start at `offset` in the file, with a 64-bit chunk offset when `wide`.
/// Its size depends only on the samples, the name and `wide`, never on `offset`.
pub fn trak(t: &TextTrack, samples: &[Sample], offset: u64, wide: bool) -> Vec<u8> {
    let media_ms: u64 = samples.iter().map(|s| s.dur_ms).sum();
    let movie_len = (u128::from(media_ms) * u128::from(t.movie_timescale) / u128::from(TIMESCALE)) as u64;

    // tkhd: in the movie and in previews, but not enabled. Players treat an enabled text track as one to show at once,
    // and the soft subtitles of a saved video stay off until someone picks one.
    let flags = 0x6;
    let long = movie_len > u64::from(u32::MAX);
    let mut tk = Vec::new();
    if long {
        tk.extend_from_slice(&[0u8; 16]); // creation and modification times
        tk.extend_from_slice(&t.track_id.to_be_bytes());
        tk.extend_from_slice(&[0u8; 4]);
        tk.extend_from_slice(&movie_len.to_be_bytes());
    } else {
        tk.extend_from_slice(&[0u8; 8]);
        tk.extend_from_slice(&t.track_id.to_be_bytes());
        tk.extend_from_slice(&[0u8; 4]);
        tk.extend_from_slice(&(movie_len as u32).to_be_bytes());
    }
    tk.extend_from_slice(&[0u8; 8]); // reserved
    tk.extend_from_slice(&0u16.to_be_bytes()); // layer
    tk.extend_from_slice(&GROUP.to_be_bytes());
    tk.extend_from_slice(&0u16.to_be_bytes()); // volume: not a sound track
    tk.extend_from_slice(&[0u8; 2]);
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        tk.extend_from_slice(&v.to_be_bytes()); // the identity matrix
    }
    tk.extend_from_slice(&t.width.to_be_bytes());
    tk.extend_from_slice(&t.height.to_be_bytes());
    let tkhd = full_box(b"tkhd", u8::from(long), flags, &tk);

    let long_media = media_ms > u64::from(u32::MAX);
    let mut md = Vec::new();
    if long_media {
        md.extend_from_slice(&[0u8; 16]);
        md.extend_from_slice(&TIMESCALE.to_be_bytes());
        md.extend_from_slice(&media_ms.to_be_bytes());
    } else {
        md.extend_from_slice(&[0u8; 8]);
        md.extend_from_slice(&TIMESCALE.to_be_bytes());
        md.extend_from_slice(&(media_ms as u32).to_be_bytes());
    }
    md.extend_from_slice(&packed_language(t.language).to_be_bytes());
    md.extend_from_slice(&[0u8; 2]);
    let mdhd = full_box(b"mdhd", u8::from(long_media), 0, &md);

    // The handler name is a NUL-ended UTF-8 string; a NUL inside the name would end it early, so none is kept. It is
    // cut to 255 bytes at a character boundary, so the name stays valid UTF-8.
    let mut hd = Vec::new();
    hd.extend_from_slice(&[0u8; 4]);
    hd.extend_from_slice(b"sbtl");
    hd.extend_from_slice(&[0u8; 12]);
    let name: String = t.name.chars().filter(|c| *c != '\0').collect();
    hd.extend_from_slice(crate::mp4_tags::clip_to(&name, 255).as_bytes());
    hd.push(0);
    let hdlr = full_box(b"hdlr", 0, 0, &hd);

    let nmhd = full_box(b"nmhd", 0, 0, &[]);
    let url = full_box(b"url ", 0, 1, &[]); // flag 1: the media is in this file
    let mut dref = 1u32.to_be_bytes().to_vec();
    dref.extend(url);
    let dinf = make_box(b"dinf", &full_box(b"dref", 0, 0, &dref));

    let mut sd = 1u32.to_be_bytes().to_vec();
    sd.extend(tx3g_entry());
    let stsd = full_box(b"stsd", 0, 0, &sd);

    // Runs of equal durations.
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for s in samples {
        let d = u32::try_from(s.dur_ms).unwrap_or(u32::MAX);
        match runs.last_mut() {
            Some((n, last)) if *last == d => *n += 1,
            _ => runs.push((1, d)),
        }
    }
    let mut tt = (runs.len() as u32).to_be_bytes().to_vec();
    for (n, d) in &runs {
        tt.extend_from_slice(&n.to_be_bytes());
        tt.extend_from_slice(&d.to_be_bytes());
    }
    let stts = full_box(b"stts", 0, 0, &tt);

    let count = samples.len() as u32;
    let mut sc = 1u32.to_be_bytes().to_vec();
    for v in [1u32, count, 1] {
        sc.extend_from_slice(&v.to_be_bytes()); // first chunk, samples in it, description
    }
    let stsc = full_box(b"stsc", 0, 0, &sc);

    let mut sz = 0u32.to_be_bytes().to_vec(); // each sample has its own size
    sz.extend_from_slice(&count.to_be_bytes());
    for s in samples {
        sz.extend_from_slice(&(sample(s).len() as u32).to_be_bytes());
    }
    let stsz = full_box(b"stsz", 0, 0, &sz);

    let mut co = 1u32.to_be_bytes().to_vec();
    let chunk = if wide {
        co.extend_from_slice(&offset.to_be_bytes());
        full_box(b"co64", 0, 0, &co)
    } else {
        co.extend_from_slice(&(offset as u32).to_be_bytes());
        full_box(b"stco", 0, 0, &co)
    };

    let stbl = make_box(b"stbl", &[stsd, stts, stsc, stsz, chunk].concat());
    let minf = make_box(b"minf", &[nmhd, dinf, stbl].concat());
    let mdia = make_box(b"mdia", &[mdhd, hdlr, minf].concat());
    make_box(b"trak", &[tkhd, mdia].concat())
}

/// The `tx3g` sample description, as ffmpeg's mov_text encoder writes it by default.
fn tx3g_entry() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&[0u8; 6]); // reserved
    b.extend_from_slice(&1u16.to_be_bytes()); // data reference 1
    b.extend_from_slice(&0u32.to_be_bytes()); // display flags
    b.push(0x01); // horizontally centred
    b.push(0xFF); // at the bottom
    b.extend_from_slice(&[0u8; 4]); // no background
    b.extend_from_slice(&[0u8; 8]); // default text box: the player's own
    // Default style: from character 0 to 0, font 1, plain, size 18, opaque white.
    b.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 0x12, 0xFF, 0xFF, 0xFF, 0xFF]);
    let mut ftab = 1u16.to_be_bytes().to_vec();
    ftab.extend_from_slice(&1u16.to_be_bytes());
    ftab.push(5);
    ftab.extend_from_slice(b"Serif");
    b.extend(make_box(b"ftab", &ftab));
    make_box(b"tx3g", &b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<Sample> {
        vec![
            Sample { dur_ms: 1000, text: String::new() },
            Sample { dur_ms: 1500, text: "Hi".into() },
            Sample { dur_ms: 1500, text: "Hé".into() },
        ]
    }

    fn track() -> TextTrack<'static> {
        TextTrack { track_id: 3, movie_timescale: 600, language: "eng", name: "English", width: 1280 << 16, height: 720 << 16 }
    }

    /// The body of the first box of type `typ` found by walking `path` down from the start of `b`.
    fn find<'a>(b: &'a [u8], path: &[&[u8; 4]]) -> &'a [u8] {
        let mut cur = b;
        for (depth, typ) in path.iter().enumerate() {
            let mut pos = 0;
            loop {
                let size = u32::from_be_bytes(cur[pos..pos + 4].try_into().unwrap()) as usize;
                if &cur[pos + 4..pos + 8] == *typ {
                    cur = &cur[pos + 8..pos + size];
                    break;
                }
                pos += size;
                assert!(pos < cur.len(), "no {:?} at depth {depth}", std::str::from_utf8(*typ));
            }
            // stsd holds its entries after a version, flags and a count.
            if *typ == b"stsd" {
                cur = &cur[8..];
            }
        }
        cur
    }

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn samples_are_a_length_and_the_text() {
        assert_eq!(sample_data(&samples()), [&[0, 0][..], &[0, 2], b"Hi", &[0, 3], "Hé".as_bytes()].concat());
    }

    #[test]
    fn the_track_says_subtitles_its_language_and_its_length() {
        let t = trak(&track(), &samples(), 1234, false);
        assert_eq!(u32_at(&t, 0) as usize, t.len());
        let hdlr = find(&t, &[b"trak", b"mdia", b"hdlr"]);
        assert_eq!(&hdlr[8..12], b"sbtl");
        assert_eq!(&hdlr[24..], b"English\0");
        let mdhd = find(&t, &[b"trak", b"mdia", b"mdhd"]);
        assert_eq!(u32_at(mdhd, 12), 1000);
        assert_eq!(u32_at(mdhd, 16), 4000);
        assert_eq!(u16::from_be_bytes([mdhd[20], mdhd[21]]), packed_language("eng"));
        let tkhd = find(&t, &[b"trak", b"tkhd"]);
        // Version 0, flags in movie and in preview, not enabled: a player shows it only when picked.
        assert_eq!(&tkhd[..4], &[0, 0, 0, 6]);
        assert_eq!(u32_at(tkhd, 12), 3);
        // Four seconds on a 600-a-second movie clock.
        assert_eq!(u32_at(tkhd, 20), 2400);
        assert_eq!(u32_at(tkhd, 76), 1280 << 16);
        assert_eq!(u32_at(tkhd, 80), 720 << 16);
        let tx3g = find(&t, &[b"trak", b"mdia", b"minf", b"stbl", b"stsd", b"tx3g"]);
        assert_eq!(&tx3g[tx3g.len() - 5..], b"Serif");
    }

    #[test]
    fn the_tables_list_every_sample_in_one_chunk() {
        let t = trak(&track(), &samples(), 1234, false);
        let stbl = [b"trak", b"mdia", b"minf", b"stbl"];
        let stts = find(&t, &[stbl[0], stbl[1], stbl[2], stbl[3], b"stts"]);
        // Two runs: one of 1000 ms, two of 1500 ms.
        assert_eq!((u32_at(stts, 4), u32_at(stts, 8), u32_at(stts, 12), u32_at(stts, 16), u32_at(stts, 20)), (2, 1, 1000, 2, 1500));
        let stsz = find(&t, &[stbl[0], stbl[1], stbl[2], stbl[3], b"stsz"]);
        assert_eq!((u32_at(stsz, 8), u32_at(stsz, 12), u32_at(stsz, 16), u32_at(stsz, 20)), (3, 2, 4, 5));
        let stsc = find(&t, &[stbl[0], stbl[1], stbl[2], stbl[3], b"stsc"]);
        assert_eq!((u32_at(stsc, 8), u32_at(stsc, 12)), (1, 3));
        let stco = find(&t, &[stbl[0], stbl[1], stbl[2], stbl[3], b"stco"]);
        assert_eq!(u32_at(stco, 8), 1234);
        let wide = trak(&track(), &samples(), 5_000_000_000, true);
        let co64 = find(&wide, &[stbl[0], stbl[1], stbl[2], stbl[3], b"co64"]);
        assert_eq!(u64::from_be_bytes(co64[8..16].try_into().unwrap()), 5_000_000_000);
        assert_eq!(wide.len(), t.len() + 4);
    }

    #[test]
    fn the_size_never_depends_on_the_offset() {
        assert_eq!(trak(&track(), &samples(), 0, false).len(), trak(&track(), &samples(), u32::MAX as u64, false).len());
    }

    #[test]
    fn languages_pack_and_unknown_ones_are_und() {
        assert_eq!(packed_language("und"), 0x55C4);
        assert_eq!(packed_language("en"), 0x55C4);
        assert_eq!(packed_language("ENG"), 0x55C4);
        assert_eq!(packed_language("eng"), (5 << 10) | (14 << 5) | 7);
    }

    #[test]
    fn a_long_name_is_cut_on_a_whole_character() {
        let long = "é".repeat(200);
        let t = trak(&TextTrack { name: &long, ..track() }, &samples(), 0, false);
        let hdlr = find(&t, &[b"trak", b"mdia", b"hdlr"]);
        let name = std::str::from_utf8(&hdlr[24..hdlr.len() - 1]).expect("valid UTF-8");
        assert!(name.len() <= 255 && name.chars().all(|c| c == 'é'));
        assert_eq!(name.chars().count(), 127);
    }

    #[test]
    fn a_nul_in_the_name_is_dropped() {
        let t = trak(&TextTrack { name: "a\0b", ..track() }, &samples(), 0, false);
        assert_eq!(&find(&t, &[b"trak", b"mdia", b"hdlr"])[24..], b"ab\0");
    }
}
