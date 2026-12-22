//! What every muxer here shares: the track/sample model the readers produce and the writers consume, the codec
//! configuration records each container wants (and the conversions between them), and the MP4 box writer.
//!
//! A track's samples are only positions in a source file (offset, size) with their timing: no media data is held in
//! memory, so a two-hour film costs a few megabytes of tables.

type Res<T> = Result<T, String>;

pub const MOVIE_SCALE: u32 = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    Vp8,
    Vp9,
    Aac,
    Mp3,
    Opus,
    Vorbis,
    Flac,
    Ac3,
    Eac3,
    Alac,
    /// Subtitle cues as plain UTF-8 text (one cue per sample, in milliseconds). Matroska and WebM only; an MP4 gets
    /// its subtitles as tx3g through `mp4_tags`.
    Text,
}

impl Codec {
    pub fn is_video(self) -> bool {
        matches!(self, Codec::H264 | Codec::Hevc | Codec::Av1 | Codec::Vp8 | Codec::Vp9)
    }
    /// Whether frames can come out of order (decode order differs from presentation order).
    pub fn reorders(self) -> bool {
        matches!(self, Codec::H264 | Codec::Hevc)
    }
    pub fn in_mp4(self) -> bool {
        !matches!(self, Codec::Vp8 | Codec::Vorbis | Codec::Text)
    }
    pub fn in_webm(self) -> bool {
        matches!(self, Codec::Vp8 | Codec::Vp9 | Codec::Av1 | Codec::Opus | Codec::Vorbis | Codec::Text)
    }
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
            Codec::Vp8 => "vp8",
            Codec::Vp9 => "vp9",
            Codec::Aac => "aac",
            Codec::Mp3 => "mp3",
            Codec::Opus => "opus",
            Codec::Vorbis => "vorbis",
            Codec::Flac => "flac",
            Codec::Ac3 => "ac3",
            Codec::Eac3 => "eac3",
            Codec::Alac => "alac",
            Codec::Text => "text",
        }
    }
}

/// One coded frame in a source file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub pos: u64,
    pub size: u32,
    /// Decode time, in the track's timescale.
    pub dts: i64,
    /// Presentation minus decode time.
    pub cts: i32,
    pub dur: u32,
    pub key: bool,
}

#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub codec: Codec,
    pub timescale: u32,
    pub width: u32,
    pub height: u32,
    pub rate: u32,
    pub channels: u16,
    /// The codec's configuration in its MP4 box form: avcC / hvcC / av1C, the vpcC body after version and flags,
    /// the AAC AudioSpecificConfig, the dOps body, the FLAC metadata blocks (no "fLaC"), the dac3 / dec3 body.
    /// ALAC: the 24-byte ALACSpecificConfig (the magic cookie). Vorbis: Matroska's Xiph-laced three headers. Empty when the codec has none (MP3, VP8).
    pub config: Vec<u8>,
    pub lang: Option<String>,
    /// Media time where the presentation starts (the edit list's media time: AAC priming, Opus pre-skip, a
    /// B-frame offset), in the timescale.
    pub start: i64,
    /// Empty time before the track starts (an edit list's empty edit), in the timescale.
    pub delay: i64,
    /// Audio to drop at the end of the last frame (an edit shorter than the media, Matroska's DiscardPadding), in
    /// the timescale.
    pub end_trim: i64,
    pub samples: Vec<Sample>,
}

impl TrackInfo {
    pub fn new(codec: Codec, timescale: u32) -> TrackInfo {
        TrackInfo { codec, timescale, width: 0, height: 0, rate: 0, channels: 0, config: Vec::new(), lang: None, start: 0, delay: 0, end_trim: 0, samples: Vec::new() }
    }
    pub fn is_video(&self) -> bool {
        self.codec.is_video()
    }
    /// The earliest composition time, in the timescale.
    pub fn first_comp(&self) -> i64 {
        self.samples.iter().map(|s| s.dts + s.cts as i64).min().unwrap_or(0)
    }
    /// The end of the last frame shown, in the timescale.
    pub fn end_comp(&self) -> i64 {
        self.samples.iter().map(|s| s.dts + s.cts as i64 + s.dur as i64).max().unwrap_or(0)
    }
    /// When (seconds) the first shown frame appears.
    pub fn first_shown_secs(&self) -> f64 {
        let shown = self.first_comp().max(self.start);
        (shown - self.start + self.delay) as f64 / self.timescale as f64
    }
}

/// Decode times from presentation times, for a stream whose frames come in decode order but are stamped only with
/// presentation times (Matroska): the sorted presentation times, moved back so no frame decodes after it shows.
pub fn dts_from_pts(pts: &[i64]) -> Vec<i64> {
    let mut sorted = pts.to_vec();
    sorted.sort_unstable();
    let lag = sorted.iter().zip(pts).map(|(d, p)| d - p).max().unwrap_or(0).max(0);
    sorted.iter().map(|d| d - lag).collect()
}

// ---- bit reading ----

pub struct Bits<'a> {
    pub d: &'a [u8],
    pub pos: usize,
}

impl Bits<'_> {
    pub fn bit(&mut self) -> Res<u32> {
        let b = *self.d.get(self.pos / 8).ok_or("header ended early")?;
        let v = (b >> (7 - (self.pos % 8))) & 1;
        self.pos += 1;
        Ok(v as u32)
    }
    pub fn bits(&mut self, n: u32) -> Res<u32> {
        (0..n).try_fold(0u32, |a, _| Ok((a << 1) | self.bit()?))
    }
    pub fn skip(&mut self, n: usize) {
        self.pos += n;
    }
    pub fn ue(&mut self) -> Res<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err("bad Exp-Golomb number".into());
            }
        }
        Ok((1u32 << zeros) - 1 + self.bits(zeros)?)
    }
    pub fn se(&mut self) -> Res<i32> {
        let k = self.ue()?;
        Ok(if k % 2 == 1 { k.div_ceil(2) as i32 } else { -((k / 2) as i32) })
    }
}

/// A NAL unit without its emulation-prevention bytes (`00 00 03` -> `00 00`).
pub fn unescape(nal: &[u8]) -> Vec<u8> {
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

// ---- codec configuration ----

/// Width and height from an H.264 SPS (with cropping).
pub fn h264_size(sps: &[u8]) -> Res<(u32, u32)> {
    let d = unescape(sps);
    let mut r = Bits { d: &d, pos: 8 };
    let profile = r.bits(8)?;
    r.bits(16)?;
    r.ue()?;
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
    r.ue()?;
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
    r.ue()?;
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
    Ok((w_mbs * 16 - ux * (cl + cr), (2 - frame_mbs_only) * h_units * 16 - uy * (ct + cb)))
}

/// An avcC record from one SPS and one PPS.
pub fn avcc(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut v = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    v.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    v.extend_from_slice(sps);
    v.push(1);
    v.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    v.extend_from_slice(pps);
    v
}

/// What an HEVC SPS says: the 12 profile/tier/level bytes, chroma format, bit depths, picture size, sub-layers.
pub struct HevcSps {
    pub ptl: [u8; 12],
    pub chroma: u32,
    pub depth_luma: u32,
    pub depth_chroma: u32,
    pub width: u32,
    pub height: u32,
    pub sub_layers: u32,
    pub nesting: u32,
}

pub fn hevc_sps(sps: &[u8]) -> Res<HevcSps> {
    let d = unescape(sps);
    if d.len() < 16 {
        return Err("HEVC SPS too short".into());
    }
    // 2 bytes of NAL header, then vps id (4), max sub-layers - 1 (3), temporal id nesting (1).
    let max_sub = ((d[2] >> 1) & 7) as u32;
    let nesting = (d[2] & 1) as u32;
    let mut ptl = [0u8; 12];
    ptl.copy_from_slice(&d[3..15]);
    let mut r = Bits { d: &d, pos: 15 * 8 };
    let mut present = Vec::new();
    for _ in 0..max_sub {
        present.push((r.bit()?, r.bit()?));
    }
    if max_sub > 0 {
        r.skip(2 * (8 - max_sub as usize));
    }
    for (p, l) in present {
        if p == 1 {
            r.skip(88);
        }
        if l == 1 {
            r.skip(8);
        }
    }
    r.ue()?; // sps id
    let chroma = r.ue()?;
    if chroma == 3 {
        r.bit()?;
    }
    let mut width = r.ue()?;
    let mut height = r.ue()?;
    if r.bit()? == 1 {
        let (sw, sh) = match chroma {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let (l, rt, t, b) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
        width = width.saturating_sub(sw * (l + rt));
        height = height.saturating_sub(sh * (t + b));
    }
    let depth_luma = r.ue()? + 8;
    let depth_chroma = r.ue()? + 8;
    Ok(HevcSps { ptl, chroma, depth_luma, depth_chroma, width, height, sub_layers: max_sub + 1, nesting })
}

/// An hvcC record from the parameter sets (VPS, SPS, PPS NAL units, each with its 2-byte header).
pub fn hvcc(vps: &[u8], sps: &[u8], pps: &[u8]) -> Res<(Vec<u8>, u32, u32)> {
    let s = hevc_sps(sps)?;
    let mut v = vec![1];
    v.extend_from_slice(&s.ptl);
    v.extend_from_slice(&[0xF0, 0x00, 0xFC, 0xFC | s.chroma as u8, 0xF8 | (s.depth_luma - 8) as u8, 0xF8 | (s.depth_chroma - 8) as u8, 0, 0]);
    v.push(((s.sub_layers as u8 & 7) << 3) | ((s.nesting as u8) << 2) | 3);
    v.push(3);
    for (ty, nal) in [(32u8, vps), (33, sps), (34, pps)] {
        v.push(0x80 | ty);
        v.extend_from_slice(&1u16.to_be_bytes());
        v.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        v.extend_from_slice(nal);
    }
    Ok((v, s.width, s.height))
}

/// An AudioSpecificConfig for AAC: object type, sampling frequency index, channel configuration.
pub fn aac_asc(object: u8, freq_index: u8, channels: u8) -> Vec<u8> {
    vec![(object << 3) | (freq_index >> 1), ((freq_index & 1) << 7) | (channels << 3)]
}

pub const AAC_RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// (sample rate, channels) from an AudioSpecificConfig.
pub fn asc_info(asc: &[u8]) -> Option<(u32, u16)> {
    let mut r = Bits { d: asc, pos: 0 };
    let mut object = r.bits(5).ok()?;
    if object == 31 {
        object = 32 + r.bits(6).ok()?;
    }
    let _ = object;
    let fi = r.bits(4).ok()?;
    let rate = if fi == 15 { r.bits(24).ok()? } else { *AAC_RATES.get(fi as usize)? };
    let ch = r.bits(4).ok()? as u16;
    Some((rate, if ch == 7 { 8 } else { ch }))
}

/// Matroska's OpusHead (little-endian) to MP4's dOps body (big-endian), and back.
pub fn opus_head_to_dops(h: &[u8]) -> Res<Vec<u8>> {
    if h.len() < 19 || &h[..8] != b"OpusHead" {
        return Err("bad OpusHead".into());
    }
    let mut v = vec![0, h[9]];
    v.extend_from_slice(&u16::from_le_bytes([h[10], h[11]]).to_be_bytes());
    v.extend_from_slice(&u32::from_le_bytes([h[12], h[13], h[14], h[15]]).to_be_bytes());
    v.extend_from_slice(&i16::from_le_bytes([h[16], h[17]]).to_be_bytes());
    v.push(h[18]);
    if h[18] != 0 {
        v.extend_from_slice(h.get(19..).ok_or("bad OpusHead")?);
    }
    Ok(v)
}

pub fn dops_to_opus_head(d: &[u8]) -> Res<Vec<u8>> {
    if d.len() < 11 {
        return Err("bad dOps".into());
    }
    let mut v = b"OpusHead".to_vec();
    v.push(1);
    v.push(d[1]);
    v.extend_from_slice(&u16::from_be_bytes([d[2], d[3]]).to_le_bytes());
    v.extend_from_slice(&u32::from_be_bytes([d[4], d[5], d[6], d[7]]).to_le_bytes());
    v.extend_from_slice(&i16::from_be_bytes([d[8], d[9]]).to_le_bytes());
    v.push(d[10]);
    if d[10] != 0 {
        v.extend_from_slice(&d[11..]);
    }
    Ok(v)
}

/// The pre-skip (48 kHz samples) of an Opus dOps body.
pub fn opus_pre_skip(dops: &[u8]) -> u32 {
    dops.get(2..4).map(|b| u16::from_be_bytes([b[0], b[1]]) as u32).unwrap_or(0)
}

/// Samples (at 48 kHz) in one Opus packet, from its TOC byte and frame count.
pub fn opus_packet_samples(p: &[u8]) -> u32 {
    let Some(&toc) = p.first() else { return 960 };
    let config = toc >> 3;
    let per_frame = match config {
        0..=11 => [480, 960, 1920, 2880][(config % 4) as usize],
        12..=15 => [480, 960][(config % 2) as usize],
        _ => [120, 240, 480, 960][(config % 4) as usize],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => p.get(1).map(|b| (b & 0x3F) as u32).unwrap_or(1),
    };
    per_frame * frames
}

/// An MPEG audio (MP3/MP2/MP1) frame header: (frame length, samples, sample rate, channels).
pub fn mpa_header(h: &[u8]) -> Option<(usize, u32, u32, u16)> {
    if h.len() < 4 || h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (h[1] >> 3) & 3; // 0: 2.5, 2: 2, 3: 1
    let layer = (h[1] >> 1) & 3; // 1: III, 2: II, 3: I
    let bi = (h[2] >> 4) as usize;
    let si = ((h[2] >> 2) & 3) as usize;
    let pad = ((h[2] >> 1) & 1) as usize;
    if version == 1 || layer == 0 || bi == 0 || bi == 15 || si == 3 {
        return None;
    }
    let mpeg1 = version == 3;
    let kbps: u32 = match (mpeg1, layer) {
        (true, 3) => [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448][bi],
        (true, 2) => [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384][bi],
        (true, _) => [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320][bi],
        (false, 3) => [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256][bi],
        (false, _) => [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160][bi],
    };
    let rate = [44100, 48000, 32000][si] >> match version {
        3 => 0,
        2 => 1,
        _ => 2,
    };
    let (len, samples) = match layer {
        3 => (((12 * kbps * 1000 / rate) as usize + pad) * 4, 384),
        2 => ((144 * kbps * 1000 / rate) as usize + pad, 1152),
        _ if mpeg1 => ((144 * kbps * 1000 / rate) as usize + pad, 1152),
        _ => ((72 * kbps * 1000 / rate) as usize + pad, 576),
    };
    let channels = if h[3] >> 6 == 3 { 1 } else { 2 };
    Some((len, samples, rate, channels))
}

const AC3_SIZES: [[u16; 38]; 3] = [
    [64, 64, 80, 80, 96, 96, 112, 112, 128, 128, 160, 160, 192, 192, 224, 224, 256, 256, 320, 320, 384, 384, 448, 448, 512, 512, 640, 640, 768, 768, 896, 896, 1024, 1024, 1152, 1152, 1280, 1280],
    [69, 70, 87, 88, 104, 105, 121, 122, 139, 140, 174, 175, 208, 209, 243, 244, 278, 279, 348, 349, 417, 418, 487, 488, 557, 558, 696, 697, 835, 836, 975, 976, 1114, 1115, 1253, 1254, 1393, 1394],
    [96, 96, 120, 120, 144, 144, 168, 168, 192, 192, 240, 240, 288, 288, 336, 336, 384, 384, 480, 480, 576, 576, 672, 672, 768, 768, 960, 960, 1152, 1152, 1344, 1344, 1536, 1536, 1728, 1728, 1920, 1920],
];
const AC3_CHANNELS: [u16; 8] = [2, 1, 2, 3, 3, 4, 4, 5];

/// One (E-)AC-3 frame header: what the sample entry needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Ac3Frame {
    pub eac3: bool,
    pub len: usize,
    pub rate: u32,
    pub channels: u16,
    pub samples: u32,
    /// dac3 / dec3 body.
    pub config: Vec<u8>,
}

pub fn ac3_header(h: &[u8]) -> Option<Ac3Frame> {
    if h.len() < 8 || h[0] != 0x0B || h[1] != 0x77 {
        return None;
    }
    let bsid = h[5] >> 3;
    if bsid <= 10 {
        let fscod = (h[4] >> 6) as usize;
        let frmsizecod = (h[4] & 0x3F) as usize;
        if fscod == 3 || frmsizecod >= 38 {
            return None;
        }
        let len = AC3_SIZES[fscod][frmsizecod] as usize * 2;
        let bsmod = h[5] & 7;
        let mut r = Bits { d: h, pos: 48 };
        let acmod = r.bits(3).ok()?;
        if acmod & 1 != 0 && acmod != 1 {
            r.skip(2);
        }
        if acmod & 4 != 0 {
            r.skip(2);
        }
        if acmod == 2 {
            r.skip(2);
        }
        let lfe = r.bit().ok()?;
        let rate = [48000, 44100, 32000][fscod];
        let v: u32 = ((fscod as u32) << 22) | ((bsid as u32) << 17) | ((bsmod as u32) << 14) | (acmod << 11) | (lfe << 10) | (((frmsizecod >> 1) as u32) << 5);
        return Some(Ac3Frame {
            eac3: false,
            len,
            rate,
            channels: AC3_CHANNELS[acmod as usize] + lfe as u16,
            samples: 1536,
            config: v.to_be_bytes()[1..].to_vec(),
        });
    }
    if bsid > 16 {
        return None;
    }
    // E-AC-3: stream type (2), substream id (3), frame size in words - 1 (11), fscod (2), fscod2 or blocks (2),
    // acmod (3), lfe (1), bsid (5).
    let mut r = Bits { d: h, pos: 16 };
    r.skip(5);
    let words = r.bits(11).ok()? + 1;
    let fscod = r.bits(2).ok()?;
    let (rate, blocks) = if fscod == 3 {
        ([24000, 22050, 16000, 0][r.bits(2).ok()? as usize], 6)
    } else {
        ([48000, 44100, 32000][fscod as usize], [1, 2, 3, 6][r.bits(2).ok()? as usize])
    };
    if rate == 0 {
        return None;
    }
    let acmod = r.bits(3).ok()?;
    let lfe = r.bit().ok()?;
    let len = words as usize * 2;
    let samples = 256 * blocks;
    let kbps = (len as u64 * 8 * rate as u64 / samples as u64 / 1000) as u32;
    // dec3: data rate (13), one independent substream (3 bits: 0), then fscod (2), bsid (5), reserved (1), asvc (1),
    // bsmod (3), acmod (3), lfe (1), reserved (3), no dependent substreams (4), reserved (1).
    let fs = if fscod == 3 { 3 } else { fscod };
    let mut bits: u64 = ((kbps as u64 & 0x1FFF) << 3) as u64;
    bits = (bits << 2) | fs as u64;
    bits = (bits << 5) | bsid as u64;
    bits <<= 2; // reserved, asvc
    bits <<= 3; // bsmod
    bits = (bits << 3) | acmod as u64;
    bits = (bits << 1) | lfe as u64;
    bits <<= 3;
    bits <<= 4;
    bits <<= 1;
    // 16 + 24 = 40 bits.
    let config = bits.to_be_bytes()[3..].to_vec();
    Some(Ac3Frame { eac3: true, len, rate, channels: AC3_CHANNELS[acmod as usize] + lfe as u16, samples, config })
}

/// Samples in one FLAC frame, from its header.
pub fn flac_frame_samples(f: &[u8]) -> Option<u32> {
    if f.len() < 6 || f[0] != 0xFF || f[1] & 0xFC != 0xF8 {
        return None;
    }
    let code = f[2] >> 4;
    // The frame or sample number (UTF-8-style), then the optional block size bytes.
    let n = f[4].leading_ones() as usize;
    let after = 4 + if n == 0 { 1 } else { n };
    Some(match code {
        1 => 192,
        2..=5 => 576 << (code - 2),
        6 => *f.get(after)? as u32 + 1,
        7 => u16::from_be_bytes([*f.get(after)?, *f.get(after + 1)?]) as u32 + 1,
        8..=15 => 256 << (code - 8),
        _ => return None,
    })
}

/// (rate, channels) from FLAC metadata blocks (STREAMINFO first).
pub fn flac_info(blocks: &[u8]) -> Option<(u32, u16)> {
    let si = blocks.get(4..4 + 34)?;
    let rate = ((si[10] as u32) << 12) | ((si[11] as u32) << 4) | ((si[12] as u32) >> 4);
    let ch = ((si[12] >> 1) & 7) as u16 + 1;
    Some((rate, ch))
}

/// A vpcC body (after version/flags) for a VP9 stream, from its first keyframe's header and the picture size.
pub fn vp9_vpcc(frame: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut profile = 0u8;
    let mut depth = 8u8;
    let mut sub = 1u8;
    let mut range = 0u8;
    let mut r = Bits { d: frame, pos: 0 };
    let parsed: Res<()> = (|| {
        if r.bits(2)? != 2 {
            return Err("not VP9".into());
        }
        let low = r.bit()?;
        let high = r.bit()?;
        profile = ((high << 1) | low) as u8;
        if profile == 3 {
            r.bit()?;
        }
        if r.bit()? == 1 {
            return Ok(());
        }
        let key = r.bit()? == 0;
        r.bit()?;
        r.bit()?;
        if !key || r.bits(24)? != 0x498342 {
            return Ok(());
        }
        if profile >= 2 {
            depth = if r.bit()? == 1 { 12 } else { 10 };
        }
        let cs = r.bits(3)?;
        if cs != 7 {
            range = r.bit()? as u8;
            if profile == 1 || profile == 3 {
                let (x, y) = (r.bit()?, r.bit()?);
                sub = match (x, y) {
                    (1, 1) => 1,
                    (1, 0) => 2,
                    _ => 3,
                };
            }
        } else {
            range = 1;
            sub = 3;
        }
        Ok(())
    })();
    let _ = parsed;
    let px = width as u64 * height as u64;
    let level = [(36864u64, 10u8), (73728, 11), (122880, 20), (245760, 21), (552960, 30), (983040, 31), (2228224, 40), (8912896, 50), (35651584, 60)]
        .iter()
        .find(|(n, _)| px <= *n)
        .map(|(_, l)| *l)
        .unwrap_or(62);
    vec![profile, level, (depth << 4) | (sub << 1) | range, 2, 2, 2, 0, 0]
}

// ---- MP4 boxes ----

pub fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + body.len());
    v.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    v.extend_from_slice(typ);
    v.extend_from_slice(body);
    v
}

pub fn fullbox(typ: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = vec![version, (flags >> 16) as u8, (flags >> 8) as u8, flags as u8];
    b.extend_from_slice(body);
    bx(typ, &b)
}

pub fn u32b(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

/// Sample tables of one output track: where each sample landed in the output and its timing.
#[derive(Default)]
pub struct Table {
    pub offsets: Vec<u64>,
    pub sizes: Vec<u32>,
    /// Decode times in the track's timescale.
    pub dts: Vec<u64>,
    /// Composition offsets (PTS - DTS).
    pub cts: Vec<i64>,
    /// 1-based numbers of the sync samples.
    pub sync: Vec<u32>,
    pub first_pts: Option<u64>,
}

pub fn stbl(t: &Table, durations: &[u32], sample_entry: Vec<u8>, video: bool) -> Vec<u8> {
    let mut stbl = fullbox(b"stsd", 0, 0, &[&u32b(1)[..], &sample_entry].concat());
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
    if t.cts.iter().any(|c| *c != 0) {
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
pub fn to_movie(v: u64, scale: u32) -> u64 {
    (v * MOVIE_SCALE as u64).div_ceil(scale as u64)
}

/// A track: `delay` (movie timescale) of nothing first, then `shown` of the media (track timescale) from
/// `media_start`.
#[allow(clippy::too_many_arguments)]
pub fn trak(id: u32, scale: u32, media_dur: u64, shown: u64, delay: u64, media_start: u64, handler: &[u8; 4], minf_head: Vec<u8>, stbl: Vec<u8>, size: Option<(u32, u32)>, lang: Option<&str>) -> Vec<u8> {
    let movie_dur = to_movie(shown, scale);
    let mut tkhd = Vec::new();
    tkhd.extend_from_slice(&[0u8; 8]);
    tkhd.extend_from_slice(&u32b(id));
    tkhd.extend_from_slice(&[0u8; 4]);
    tkhd.extend_from_slice(&u32b((movie_dur + delay) as u32));
    tkhd.extend_from_slice(&[0u8; 8]);
    tkhd.extend_from_slice(&[0, 0, 0, 0]);
    tkhd.extend_from_slice(&[if size.is_none() { 1 } else { 0 }, 0, 0, 0]);
    for m in MATRIX {
        tkhd.extend_from_slice(&u32b(m));
    }
    let (w, h) = size.unwrap_or((0, 0));
    tkhd.extend_from_slice(&u32b(w << 16));
    tkhd.extend_from_slice(&u32b(h << 16));
    let mut out = fullbox(b"tkhd", 0, 3, &tkhd);

    let mut elst = Vec::new();
    elst.extend_from_slice(&u32b(if delay > 0 { 2 } else { 1 }));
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
    mdhd.extend_from_slice(&u32b(media_dur.min(u32::MAX as u64) as u32));
    mdhd.extend_from_slice(&lang_code(lang.unwrap_or("und")));
    mdhd.extend_from_slice(&[0, 0]);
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

/// ISO 639-2 code packed as MP4 wants it (three 5-bit letters).
fn lang_code(l: &str) -> [u8; 2] {
    let b: Vec<u8> = l.bytes().filter(u8::is_ascii_lowercase).take(3).collect();
    if b.len() != 3 {
        return [0x55, 0xC4];
    }
    let v = ((b[0] - 0x60) as u16) << 10 | ((b[1] - 0x60) as u16) << 5 | (b[2] - 0x60) as u16;
    v.to_be_bytes()
}

pub fn moov(traks: Vec<Vec<u8>>, movie_dur: u64, next_id: u32) -> Vec<u8> {
    let mut mvhd = vec![0u8; 8];
    mvhd.extend_from_slice(&u32b(MOVIE_SCALE));
    mvhd.extend_from_slice(&u32b(movie_dur.min(u32::MAX as u64) as u32));
    mvhd.extend_from_slice(&u32b(0x10000));
    mvhd.extend_from_slice(&[1, 0, 0, 0]);
    mvhd.extend_from_slice(&[0u8; 8]);
    for m in MATRIX {
        mvhd.extend_from_slice(&u32b(m));
    }
    mvhd.extend_from_slice(&[0u8; 24]);
    mvhd.extend_from_slice(&u32b(next_id));
    bx(b"moov", &[fullbox(b"mvhd", 0, 0, &mvhd), traks.concat()].concat())
}

pub fn ftyp() -> Vec<u8> {
    bx(b"ftyp", &[&b"isom"[..], &u32b(512), b"isom", b"iso2", b"avc1", b"mp41"].concat())
}

fn visual(fourcc: &[u8; 4], w: u32, h: u32, children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0u8; 6];
    b.extend_from_slice(&[0, 1]);
    b.extend_from_slice(&[0u8; 16]);
    b.extend_from_slice(&(w as u16).to_be_bytes());
    b.extend_from_slice(&(h as u16).to_be_bytes());
    b.extend_from_slice(&u32b(0x0048_0000));
    b.extend_from_slice(&u32b(0x0048_0000));
    b.extend_from_slice(&[0u8; 4]);
    b.extend_from_slice(&[0, 1]);
    b.extend_from_slice(&[0u8; 32]);
    b.extend_from_slice(&[0, 0x18, 0xFF, 0xFF]);
    for c in children {
        b.extend_from_slice(c);
    }
    bx(fourcc, &b)
}

fn audio(fourcc: &[u8; 4], channels: u16, rate: u32, children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0u8; 6];
    b.extend_from_slice(&[0, 1]);
    b.extend_from_slice(&[0u8; 8]);
    b.extend_from_slice(&channels.max(1).to_be_bytes());
    b.extend_from_slice(&[0, 16, 0, 0, 0, 0]);
    b.extend_from_slice(&u32b(rate.min(65535) << 16));
    for c in children {
        b.extend_from_slice(c);
    }
    bx(fourcc, &b)
}

/// An esds box: an MPEG-4 elementary stream descriptor with this object type and decoder-specific info.
fn esds(object_type: u8, dsi: &[u8]) -> Vec<u8> {
    let desc = |tag: u8, body: &[u8]| {
        let mut v = vec![tag, 0x80, 0x80, 0x80, body.len() as u8];
        v.extend_from_slice(body);
        v
    };
    let mut dcd = vec![object_type, 0x15, 0, 0, 0];
    dcd.extend_from_slice(&u32b(0));
    dcd.extend_from_slice(&u32b(0));
    if !dsi.is_empty() {
        dcd.extend(desc(5, dsi));
    }
    let mut es = vec![0, 1, 0];
    es.extend(desc(4, &dcd));
    es.extend(desc(6, &[2]));
    fullbox(b"esds", 0, 0, &desc(3, &es))
}

/// The sample entry (inside stsd) for a track.
pub fn sample_entry(t: &TrackInfo) -> Res<Vec<u8>> {
    let (w, h) = (t.width, t.height);
    Ok(match t.codec {
        Codec::H264 => visual(b"avc1", w, h, &[bx(b"avcC", &t.config)]),
        Codec::Hevc => visual(b"hvc1", w, h, &[bx(b"hvcC", &t.config)]),
        Codec::Av1 => visual(b"av01", w, h, &[bx(b"av1C", &t.config)]),
        Codec::Vp9 => visual(b"vp09", w, h, &[fullbox(b"vpcC", 1, 0, &t.config)]),
        Codec::Aac => audio(b"mp4a", t.channels, t.rate, &[esds(0x40, &t.config)]),
        Codec::Mp3 => audio(b"mp4a", t.channels, t.rate, &[esds(0x6B, &[])]),
        Codec::Opus => audio(b"Opus", t.channels, 48000, &[bx(b"dOps", &t.config)]),
        Codec::Flac => {
            // dfLa wants the last-block flag set on its last block.
            let mut blocks = t.config.clone();
            let mut i = 0;
            let mut last = 0;
            while i + 4 <= blocks.len() {
                last = i;
                blocks[i] &= 0x7F;
                i += 4 + u32::from_be_bytes([0, blocks[i + 1], blocks[i + 2], blocks[i + 3]]) as usize;
            }
            if !blocks.is_empty() {
                blocks[last] |= 0x80;
            }
            audio(b"fLaC", t.channels, t.rate, &[fullbox(b"dfLa", 0, 0, &blocks)])
        }
        Codec::Ac3 => audio(b"ac-3", t.channels, t.rate, &[bx(b"dac3", &t.config)]),
        Codec::Eac3 => audio(b"ec-3", t.channels, t.rate, &[bx(b"dec3", &t.config)]),
        // The ALACSpecificConfig in an `alac` full box inside the `alac` sample entry.
        Codec::Alac => audio(b"alac", t.channels, t.rate, &[fullbox(b"alac", 0, 0, &t.config)]),
        Codec::Text => return Err("subtitles go into an MP4 as tx3g tracks through the tagger, not as a track here".into()),
        Codec::Vp8 | Codec::Vorbis => return Err(format!("{} can't go in an MP4 (use .mkv or .webm)", t.codec.name())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_head_round_trip() {
        let mut head = b"OpusHead".to_vec();
        head.extend_from_slice(&[1, 2, 0x38, 0x01, 0x80, 0xBB, 0, 0, 0, 0, 0]);
        let dops = opus_head_to_dops(&head).unwrap();
        assert_eq!(dops, vec![0, 2, 0x01, 0x38, 0, 0, 0xBB, 0x80, 0, 0, 0]);
        assert_eq!(opus_pre_skip(&dops), 312);
        assert_eq!(dops_to_opus_head(&dops).unwrap(), head);
    }

    #[test]
    fn frame_headers() {
        // MPEG-1 Layer III, 128 kbps, 44.1 kHz, stereo, no padding: 417 bytes, 1152 samples.
        assert_eq!(mpa_header(&[0xFF, 0xFB, 0x90, 0x00]), Some((417, 1152, 44100, 2)));
        // Opus: CELT 20 ms, one frame.
        assert_eq!(opus_packet_samples(&[0xF8]), 960);
        assert_eq!(opus_packet_samples(&[0xFB, 0x03]), 2880);
        // AC-3 48 kHz, frmsizecod 28 (384 kbps): 1536 bytes, acmod 7 + LFE.
        // acmod 111, cmixlev and surmixlev 00 00, lfeon 1.
        let f = ac3_header(&[0x0B, 0x77, 0, 0, 0x1C, 0x40, 0xE1, 0, 0]).unwrap();
        assert_eq!((f.len, f.rate, f.samples, f.eac3), (1536, 48000, 1536, false));
        assert_eq!(f.channels, 6);
        assert_eq!(dts_from_pts(&[0, 3, 1, 2]), vec![-1, 0, 1, 2]);
        assert_eq!(asc_info(&aac_asc(2, 4, 2)), Some((44100, 2)));
    }
}
