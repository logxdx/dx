//! MP3 encoding for "save sound as MP3".
//!
//! Android can decode MP3 but ships no encoder, so this wraps LAME (`mp3lame-sys`, LGPL-2.0-or-later, built from its
//! C source into this library). Kotlin decodes the downloaded sound to PCM with `MediaCodec` and hands it over in
//! small chunks; each chunk is encoded and written at once, so memory stays the size of one chunk however long the
//! track is. There is no engine state and no JSON here: an encoder is a handle (see `jni.rs`).
//!
//! The file layout is the usual one: an ID3v2.3 tag (title, artist, cover) first, then the MP3 frames. The tag is
//! written here by hand, not by LAME: LAME writes version 2.4 but gives its frames plain instead of synchsafe sizes, so
//! a strict reader cannot find the cover. Version 2.3 has plain sizes, and every player reads it. LAME leaves an empty
//! first frame for its Xing/Info header (frame count and seek table, which players need to show the right length of a
//! variable-bit-rate file; a constant-bit-rate file gets the same frame under the name "Info"); `finish` writes the real header over it, right after the tag.
//!
//! LAME API: <https://github.com/DoumanAsh/mp3lame-sys> (bindings), `lame.h` in its `lame-4.0` folder. Tag layout:
//! <https://id3.org/id3v2.3.0>.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::os::raw::{c_int, c_uchar};
use std::path::Path;

use mp3lame_sys as lame;
use parking_lot::Mutex;

/// The longest cover put into the tag. Kotlin shrinks a bigger picture first; a picture over this is dropped here so
/// the tag never fails the whole conversion.
pub const MAX_COVER_BYTES: usize = 128 * 1024;
/// Longer lyrics are left out: a song's words are a few KB, so more is not lyrics.
pub const MAX_LYRICS_BYTES: usize = 64 * 1024;

/// Frames (samples per channel) handed to LAME in one call. Bounds the scratch buffer.
const CHUNK_FRAMES: usize = 8192;

/// Room for the Xing/Info frame and the last flush. A frame is at most 1441 bytes; LAME documents 7200 for a flush.
const FLUSH_BYTES: usize = 7200;

/// `-V2`: about 190 kbps, transparent for music. The quality behind "Variable" (`kbps` 0).
const VBR_QUALITY_VARIABLE: f32 = 2.0;

/// The constant bit rates on offer, in kbps. `0` (Variable) is the other choice.
const CONSTANT_KBPS: [u32; 5] = [96, 128, 192, 256, 320];

/// LAME's own speed and quality dial: 0 best and slowest, 9 worst. 4 is a notch above its default (5) and still
/// runs many times faster than real time on a phone.
const ENCODER_QUALITY: c_int = 4;

/// True for a setting this module can encode: `0` (Variable) or one of the constant bit rates (96, 128, 192, 256,
/// 320 kbps).
///
/// Variable sizes the file by how busy the sound is, about 190 kbps on music. A constant rate is exactly what it says
/// for every second. The rate caps the quality of the source, it never adds to it: sound that was 160 kbps when it was
/// downloaded does not get better at 320, the file only gets bigger. An older download that was saved with 128, when
/// that meant a variable "small" setting, now converts at a steady 128 kbps.
pub fn kbps_allowed(kbps: u32) -> bool {
    kbps == 0 || CONSTANT_KBPS.contains(&kbps)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mp3Error {
    /// A setting LAME or this module does not accept (rate, channels, bitrate).
    Config,
    /// The file could not be written.
    Io,
    /// The file could not be written because the storage is full.
    NoSpace,
    /// LAME reported an error while encoding.
    Encode,
}

/// What an encoder is built from.
#[derive(Debug, Clone, Default)]
pub struct Mp3Spec {
    pub sample_rate: u32,
    /// 1 or 2.
    pub channels: u32,
    /// `0` is Variable (about 190 kbps on music); 96, 128, 192, 256 and 320 are constant bit rates in kbps.
    pub kbps: u32,
    pub title: String,
    pub artist: String,
    /// The album, empty for none. Written as a `TALB` frame.
    pub album: String,
    /// The song's place on its album or in its playlist, 0 for none. Written as a `TRCK` frame, "3" or "3/12".
    pub track: u32,
    /// How many songs the album or playlist holds, 0 for unknown. Only written with a track.
    pub track_total: u32,
    /// The song's words as plain text, empty for none. Written as a `USLT` frame.
    pub lyrics: String,
    /// A JPEG (or PNG) picture, empty for none.
    pub cover: Vec<u8>,
}

impl Mp3Spec {
    pub fn validate(&self) -> Result<(), Mp3Error> {
        let rate_ok = (8_000..=48_000).contains(&self.sample_rate);
        let channels_ok = self.channels == 1 || self.channels == 2;
        if rate_ok && channels_ok && kbps_allowed(self.kbps) {
            Ok(())
        } else {
            Err(Mp3Error::Config)
        }
    }
}

/// The worst-case MP3 bytes for `frames` input frames, from `lame.h` (`1.25 * samples + 7200`).
pub fn out_buffer_len(frames: usize) -> usize {
    frames + frames / 4 + FLUSH_BYTES
}

/// One MP3 file being written. Not shared between threads while in use (the JNI layer holds a lock per handle).
pub struct Mp3Encoder {
    gfp: lame::lame_t,
    out: BufWriter<File>,
    channels: usize,
    /// Where the MP3 frames start, after the ID3v2 tag. The Xing/Info frame is written here at the end.
    audio_start: u64,
    scratch: Vec<c_uchar>,
}

// LAME keeps its state in the handle and touches no thread-local data, so moving the handle between threads is fine.
unsafe impl Send for Mp3Encoder {}

impl Drop for Mp3Encoder {
    fn drop(&mut self) {
        // SAFETY: `gfp` came from `lame_init` and is closed exactly once, here.
        unsafe {
            lame::lame_close(self.gfp);
        }
    }
}

/// LAME fills process-wide tables (`pow43`, `adj43`) every time `lame_init_params` runs, and another handle may be
/// reading them. The values are the same each time, but it is still a data race, so setting up is done one at a time.
static LAME_SETUP: Mutex<()> = Mutex::new(());

/// Splits a write error into "the storage is full" and everything else. Kotlin shows a different message for each.
fn io_error(e: &std::io::Error) -> Mp3Error {
    let full = e.kind() == std::io::ErrorKind::StorageFull
        || matches!(e.raw_os_error(), Some(code) if code == libc::ENOSPC || code == libc::EDQUOT);
    if full {
        Mp3Error::NoSpace
    } else {
        Mp3Error::Io
    }
}

/// A frame size or the tag size as four bytes of seven bits each (the ID3v2 tag header's size field).
fn synchsafe(n: u32) -> [u8; 4] {
    [(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]
}

fn push_frame(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(id);
    // ID3v2.3 frame sizes are plain big-endian (only the tag header's size is synchsafe).
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(body);
}

/// Encoding 1 (UTF-16 with a byte order mark) is the one every ID3v2.3 reader takes for non-Latin text.
fn push_text_frame(out: &mut Vec<u8>, id: &[u8; 4], text: &str) {
    let mut body = vec![1u8, 0xFF, 0xFE];
    for unit in text.chars().filter(|c| *c != '\0').collect::<String>().encode_utf16() {
        body.extend_from_slice(&unit.to_le_bytes());
    }
    body.extend_from_slice(&[0, 0]);
    push_frame(out, id, &body);
}

/// The song's words as a `USLT` frame (see [`crate::lyrics_tags::uslt_body`], which also adds them to a file saved
/// before they were found).
fn push_lyrics_frame(out: &mut Vec<u8>, lyrics: &str) {
    push_frame(out, b"USLT", &crate::lyrics_tags::uslt_body(lyrics));
}

/// The picture's MIME type from its first bytes, or `None` for a format a tag reader would not show.
fn cover_mime(cover: &[u8]) -> Option<&'static str> {
    if cover.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if cover.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else {
        None
    }
}

/// The whole ID3v2.3 tag, or nothing when there is nothing to say.
fn id3v23(spec: &Mp3Spec) -> Vec<u8> {
    let (title, artist, album, lyrics, cover) = (&spec.title, &spec.artist, &spec.album, &spec.lyrics, &spec.cover);
    let mut frames = Vec::new();
    if !title.is_empty() {
        push_text_frame(&mut frames, b"TIT2", title);
    }
    if !artist.is_empty() {
        push_text_frame(&mut frames, b"TPE1", artist);
    }
    if !album.is_empty() {
        push_text_frame(&mut frames, b"TALB", album);
    }
    if spec.track > 0 {
        // ID3v2.3 TRCK is the place, optionally followed by "/" and the size of the set.
        let trck = if spec.track_total > 0 { format!("{}/{}", spec.track, spec.track_total) } else { spec.track.to_string() };
        push_text_frame(&mut frames, b"TRCK", &trck);
    }
    if !lyrics.is_empty() && lyrics.len() <= MAX_LYRICS_BYTES {
        push_lyrics_frame(&mut frames, lyrics);
    }
    if let Some(mime) = cover_mime(cover).filter(|_| cover.len() <= MAX_COVER_BYTES) {
        // Text encoding 0 (Latin-1; the MIME type and the empty description are plain ASCII), picture type 3 (front cover).
        let mut body = vec![0u8];
        body.extend_from_slice(mime.as_bytes());
        body.extend_from_slice(&[0, 3, 0]);
        body.extend_from_slice(cover);
        push_frame(&mut frames, b"APIC", &body);
    }
    if frames.is_empty() {
        return Vec::new();
    }
    let mut tag = Vec::with_capacity(10 + frames.len());
    tag.extend_from_slice(b"ID3\x03\x00\x00");
    tag.extend_from_slice(&synchsafe(frames.len() as u32));
    tag.extend_from_slice(&frames);
    tag
}

impl Mp3Encoder {
    /// Creates `path` (it must not exist yet, so a half-made file can never replace a good one), writes the ID3v2 tag
    /// and gets LAME ready.
    pub fn create(path: &Path, spec: &Mp3Spec) -> Result<Self, Mp3Error> {
        spec.validate()?;
        // The file comes first so no early return can leave a LAME handle behind; the handle is made last and owned by
        // `enc` from the moment it exists.
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| io_error(&e))?;
        let mut out = BufWriter::with_capacity(64 * 1024, file);
        let tag = id3v23(spec);
        out.write_all(&tag).map_err(|e| io_error(&e))?;
        // SAFETY: `lame_init` takes no input. The handle is closed exactly once, in `Drop`.
        let gfp = unsafe { lame::lame_init() };
        if gfp.is_null() {
            return Err(Mp3Error::Config);
        }
        let mut enc = Mp3Encoder {
            gfp,
            out,
            channels: spec.channels as usize,
            audio_start: tag.len() as u64,
            scratch: vec![0; out_buffer_len(CHUNK_FRAMES).max(FLUSH_BYTES)],
        };
        enc.configure(spec)?;
        Ok(enc)
    }

    fn configure(&mut self, spec: &Mp3Spec) -> Result<(), Mp3Error> {
        let g = self.gfp;
        // SAFETY: `g` is a live handle; the setters only store numbers.
        unsafe {
            lame::lame_set_in_samplerate(g, spec.sample_rate as c_int);
            lame::lame_set_num_channels(g, spec.channels as c_int);
            lame::lame_set_mode(g, if spec.channels == 1 { lame::MPEG_mode::MONO } else { lame::MPEG_mode::JOINT_STEREO });
            lame::lame_set_quality(g, ENCODER_QUALITY);
            if spec.kbps == 0 {
                lame::lame_set_VBR(g, lame::vbr_mode::vbr_mtrh);
                lame::lame_set_VBR_quality(g, VBR_QUALITY_VARIABLE);
            } else {
                lame::lame_set_VBR(g, lame::vbr_mode::vbr_off);
                // Sound at 24 kHz or lower is MPEG-2, whose top rate is 160 kbps (64 kbps at 8 kHz), so 320 cannot be
                // met. `lame_init_params` does not fail for that: it settles on the nearest rate the sample rate can
                // carry (checked: 320 gives 160 at 16 to 24 kHz and 64 at 8 kHz). No rule of ours is needed; the
                // file is simply as good as that sound can be, and a test pins that it never fails.
                lame::lame_set_brate(g, spec.kbps as c_int);
            }
            // The header carries the length, so a player shows the right time without scanning the file. LAME writes
            // "Xing" for variable and "Info" for constant; `lame_get_lametag_frame` returns the right one for either.
            lame::lame_set_bWriteVbrTag(g, 1);
            // The tag is written by hand, first in the file, so LAME must not put one into the encoder's output.
            lame::lame_set_write_id3tag_automatic(g, 0);
        }
        let _one_at_a_time = LAME_SETUP.lock();
        // SAFETY: as above; the lock keeps another handle from filling LAME's shared tables at the same time.
        if unsafe { lame::lame_init_params(g) } < 0 {
            return Err(Mp3Error::Config);
        }
        Ok(())
    }

    /// Encodes interleaved 16-bit samples (`L R L R ...` for stereo). A trailing half frame is ignored. Writes the
    /// MP3 bytes before it returns, so nothing builds up.
    pub fn encode(&mut self, pcm: &mut [i16]) -> Result<(), Mp3Error> {
        let usable = pcm.len() - pcm.len() % self.channels;
        for chunk in pcm[..usable].chunks_mut(CHUNK_FRAMES * self.channels) {
            let frames = chunk.len() / self.channels;
            let room = self.scratch.len() as c_int;
            // SAFETY: `chunk` holds `frames` frames; `scratch` is larger than `out_buffer_len(frames)`, LAME's documented
            // worst case, so it cannot overrun. Mono reads the left buffer only.
            let n = unsafe {
                if self.channels == 2 {
                    lame::lame_encode_buffer_interleaved(self.gfp, chunk.as_mut_ptr(), frames as c_int, self.scratch.as_mut_ptr(), room)
                } else {
                    lame::lame_encode_buffer(self.gfp, chunk.as_ptr(), chunk.as_ptr(), frames as c_int, self.scratch.as_mut_ptr(), room)
                }
            };
            if n < 0 {
                return Err(Mp3Error::Encode);
            }
            self.out.write_all(&self.scratch[..n as usize]).map_err(|e| io_error(&e))?;
        }
        Ok(())
    }

    /// Writes what LAME still holds, replaces the empty first frame with the real Xing/Info header and flushes the file
    /// to the operating system. The file is closed when this returns.
    pub fn finish(mut self) -> Result<(), Mp3Error> {
        let room = self.scratch.len() as c_int;
        // SAFETY: `scratch` holds at least `FLUSH_BYTES`, the size LAME documents for the last flush.
        let n = unsafe { lame::lame_encode_flush(self.gfp, self.scratch.as_mut_ptr(), room) };
        if n < 0 {
            return Err(Mp3Error::Encode);
        }
        self.out.write_all(&self.scratch[..n as usize]).map_err(|e| io_error(&e))?;
        self.out.flush().map_err(|e| io_error(&e))?;
        // SAFETY: as above; the function returns the frame's size, or 0 when LAME wrote no header.
        let tag_len = unsafe { lame::lame_get_lametag_frame(self.gfp, self.scratch.as_mut_ptr(), self.scratch.len()) };
        if tag_len > self.scratch.len() {
            return Err(Mp3Error::Encode);
        }
        if tag_len > 0 {
            let file = self.out.get_mut();
            file.seek(SeekFrom::Start(self.audio_start)).map_err(|e| io_error(&e))?;
            file.write_all(&self.scratch[..tag_len]).map_err(|e| io_error(&e))?;
            file.flush().map_err(|e| io_error(&e))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    /// A path in the temp folder that does not exist yet, removed when dropped.
    struct TmpFile(std::path::PathBuf);
    impl TmpFile {
        fn new() -> Self {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("maglev-mp3-test-{}-{n}.mp3", std::process::id()));
            let _ = std::fs::remove_file(&p);
            TmpFile(p)
        }
    }
    impl Drop for TmpFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// `seconds` of a 440 Hz tone, interleaved when `channels` is 2.
    fn tone(rate: u32, channels: u32, seconds: u32) -> Vec<i16> {
        let mut v = Vec::new();
        for i in 0..rate * seconds {
            let s = ((i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 12_000.0) as i16;
            for _ in 0..channels {
                v.push(s);
            }
        }
        v
    }

    fn make(spec: &Mp3Spec, seconds: u32) -> Vec<u8> {
        let tmp = TmpFile::new();
        let mut enc = Mp3Encoder::create(&tmp.0, spec).expect("create");
        let mut pcm = tone(spec.sample_rate, spec.channels, seconds);
        // Two calls, the first not a whole number of chunks, like the decoder hands sound over.
        let cut = (pcm.len() / 3) & !1;
        let (a, b) = pcm.split_at_mut(cut);
        enc.encode(a).expect("encode");
        enc.encode(b).expect("encode");
        enc.finish().expect("finish");
        std::fs::read(&tmp.0).unwrap()
    }

    fn spec(rate: u32, channels: u32, kbps: u32) -> Mp3Spec {
        Mp3Spec { sample_rate: rate, channels, kbps, ..Default::default() }
    }

    /// The tag for a title, an artist, lyrics and a cover alone.
    fn tag_of(title: &str, artist: &str, lyrics: &str, cover: &[u8]) -> Vec<u8> {
        id3v23(&Mp3Spec { title: title.into(), artist: artist.into(), lyrics: lyrics.into(), cover: cover.to_vec(), ..Default::default() })
    }

    fn jpeg(len: usize) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0];
        v.resize(len, 0xAB);
        v
    }

    fn unsynchsafe(b: &[u8]) -> usize {
        b.iter().fold(0usize, |acc, x| {
            assert!(*x < 0x80, "size byte {x:#x} is not synchsafe");
            (acc << 7) | *x as usize
        })
    }

    /// Reads the tag at the start of `file`: its frames (id, body) and its total length.
    fn read_tag(file: &[u8]) -> (Vec<(String, Vec<u8>)>, usize) {
        assert_eq!(&file[..5], b"ID3\x03\x00", "ID3v2.3");
        assert_eq!(file[5], 0, "no flags");
        let size = unsynchsafe(&file[6..10]);
        let mut frames = Vec::new();
        let mut at = 10;
        while at < 10 + size {
            let id = String::from_utf8(file[at..at + 4].to_vec()).unwrap();
            let len = u32::from_be_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
            assert_eq!(&file[at + 8..at + 10], &[0, 0], "no frame flags");
            frames.push((id, file[at + 10..at + 10 + len].to_vec()));
            at += 10 + len;
        }
        assert_eq!(at, 10 + size, "frames fill the tag exactly");
        (frames, 10 + size)
    }

    fn utf16(body: &[u8]) -> String {
        assert_eq!(&body[..3], &[1, 0xFF, 0xFE], "UTF-16 with a byte order mark");
        assert_eq!(&body[body.len() - 2..], &[0, 0], "terminated");
        let units: Vec<u16> = body[3..body.len() - 2].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16(&units).unwrap()
    }

    /// The Xing/Info header must sit in the first frame, where its fixed position after the side info is: returns
    /// (tag name, frames, bytes).
    fn read_xing(file: &[u8], audio_start: usize) -> (String, u32, u32) {
        let f = &file[audio_start..];
        assert_eq!(f[0], 0xFF, "frame sync");
        assert_eq!(f[1] & 0xE0, 0xE0, "frame sync");
        let mpeg1 = (f[1] >> 3) & 3 == 3;
        let mono = (f[3] >> 6) & 3 == 3;
        let side = match (mpeg1, mono) {
            (true, false) => 32,
            (true, true) | (false, false) => 17,
            (false, true) => 9,
        };
        let crc = if f[1] & 1 == 0 { 2 } else { 0 };
        let at = 4 + crc + side;
        let name = String::from_utf8(f[at..at + 4].to_vec()).unwrap();
        let flags = u32::from_be_bytes(f[at + 4..at + 8].try_into().unwrap());
        assert_eq!(flags & 3, 3, "frame count and byte count are present");
        let frames = u32::from_be_bytes(f[at + 8..at + 12].try_into().unwrap());
        let bytes = u32::from_be_bytes(f[at + 12..at + 16].try_into().unwrap());
        (name, frames, bytes)
    }

    #[test]
    fn tag_has_synchsafe_header_and_plain_frame_sizes_for_cover_and_long_title() {
        let title: String = "音楽".repeat(100); // 200 characters, 600 bytes in UTF-8
        let cover = jpeg(100_000);
        let sp = Mp3Spec { title: title.clone(), artist: "Ünï Artist".into(), cover: cover.clone(), ..spec(44_100, 2, 0) };
        let file = make(&sp, 2);
        let (frames, tag_len) = read_tag(&file);
        let ids: Vec<&str> = frames.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(ids, ["TIT2", "TPE1", "APIC"]);
        assert_eq!(utf16(&frames[0].1), title);
        assert_eq!(utf16(&frames[1].1), "Ünï Artist");
        let apic = &frames[2].1;
        assert_eq!(apic[0], 0, "Latin-1 for the MIME type");
        let mime_end = 1 + "image/jpeg".len();
        assert_eq!(&apic[1..mime_end], b"image/jpeg");
        assert_eq!(&apic[mime_end..mime_end + 3], &[0, 3, 0], "end of MIME, front cover, empty description");
        assert_eq!(&apic[mime_end + 3..], &cover[..]);
        // A 100000-byte picture is 0x0186A0 as a plain size: the byte 0xA0 would not be allowed in a synchsafe one.
        let apic_at = 10 + (10 + frames[0].1.len()) + (10 + frames[1].1.len());
        assert_eq!(&file[apic_at + 4..apic_at + 8], &(apic.len() as u32).to_be_bytes());
        assert_eq!(file[tag_len], 0xFF, "the first MP3 frame follows the tag at once");
    }

    #[test]
    fn lyrics_go_into_a_uslt_frame_before_the_cover_and_too_long_lyrics_are_left_out() {
        let words = "Ünï line one\n二行目";
        let tag = tag_of("T", "", words, &jpeg(10));
        let (frames, _) = read_tag(&[tag.as_slice(), &[0xFF, 0xFB]].concat());
        let ids: Vec<&str> = frames.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(ids, ["TIT2", "USLT", "APIC"]);
        let uslt = &frames[1].1;
        assert_eq!(uslt[0], 1, "UTF-16");
        assert_eq!(&uslt[1..4], b"XXX", "language unknown");
        assert_eq!(&uslt[4..8], &[0xFF, 0xFE, 0, 0], "empty content descriptor");
        assert_eq!(&uslt[8..10], &[0xFF, 0xFE], "the text's own byte order mark");
        let units: Vec<u16> = uslt[10..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16(&units).unwrap(), words);
        let long = "a".repeat(MAX_LYRICS_BYTES + 1);
        let (frames, _) = read_tag(&[tag_of("T", "", &long, &[]).as_slice(), &[0xFF, 0xFB]].concat());
        assert_eq!(frames.len(), 1, "only the title");
    }

    #[test]
    fn xing_header_sits_in_the_first_frame_after_the_tag_vbr_stereo() {
        let sp = Mp3Spec { title: "T".into(), cover: jpeg(5000), ..spec(44_100, 2, 0) };
        let file = make(&sp, 3);
        let (_, tag_len) = read_tag(&file);
        let (name, frames, bytes) = read_xing(&file, tag_len);
        assert_eq!(name, "Xing", "variable bit rate");
        // 3 s at 44.1 kHz is about 115 frames of 1152 samples, plus the encoder delay.
        assert!((110..=125).contains(&frames), "frames {frames}");
        assert_eq!(bytes as usize, file.len() - tag_len, "the byte count covers the audio, not the tag");
    }

    #[test]
    fn only_variable_and_the_five_constant_rates_are_allowed() {
        for k in [0, 96, 128, 192, 256, 320] {
            assert!(kbps_allowed(k), "{k}");
        }
        for k in [1, 64, 100, 160, 224, 321, 640] {
            assert!(!kbps_allowed(k), "{k}");
        }
    }

    /// The bit rate field of the first frame header, in kbps (MPEG-1 layer III table), and the audio start.
    fn first_frame_kbps(file: &[u8]) -> u32 {
        let start = if file.starts_with(b"ID3") { read_tag(file).1 } else { 0 };
        let f = &file[start..];
        assert_eq!(f[0], 0xFF, "frame sync");
        let mpeg1 = (f[1] >> 3) & 3 == 3;
        let idx = (f[2] >> 4) as usize;
        const V1: [u32; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
        const V2: [u32; 16] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];
        if mpeg1 { V1[idx] } else { V2[idx] }
    }

    #[test]
    fn every_constant_rate_gives_frames_at_that_rate_and_an_info_header() {
        for kbps in [96, 128, 192, 256, 320] {
            let sp = Mp3Spec { title: "t".into(), ..spec(44_100, 2, kbps) };
            let file = make(&sp, 2);
            let (_, tag_len) = read_tag(&file);
            // Every frame has the same size, so the header of the first and of a later one both match.
            assert_eq!(first_frame_kbps(&file), kbps, "first frame");
            let (name, frames, bytes) = read_xing(&file, tag_len);
            assert_eq!(name, "Info", "constant bit rate is tagged Info");
            // LAME may resample to a lower output rate for the low constant rates, so the count is only bounded.
            assert!((50..=80).contains(&frames), "{kbps}: frames {frames}");
            assert_eq!(bytes as usize, file.len() - tag_len);
        }
    }

    #[test]
    fn variable_is_tagged_xing_and_constant_320_is_bigger_than_variable() {
        let variable = make(&spec(44_100, 2, 0), 3);
        let constant = make(&spec(44_100, 2, 320), 3);
        assert_eq!(variable[0], 0xFF, "no tag, so the audio starts at byte 0");
        let (name, frames, bytes) = read_xing(&variable, 0);
        assert_eq!(name, "Xing", "variable bit rate");
        assert!((110..=125).contains(&frames), "frames {frames}");
        assert_eq!(bytes as usize, variable.len());
        assert!(constant.len() > variable.len(), "320 {} variable {}", constant.len(), variable.len());
    }

    #[test]
    fn a_rate_too_high_for_a_low_sample_rate_does_not_fail_the_conversion() {
        for rate in [8_000, 16_000, 22_050, 24_000] {
            for kbps in [128, 320] {
                let file = make(&spec(rate, 2, kbps), 2);
                assert_eq!(file[0], 0xFF, "{rate} Hz at {kbps}");
                let got = first_frame_kbps(&file);
                assert!(got > 0 && got <= kbps, "{rate} Hz at {kbps} gave {got}");
                let (_, frames, _) = read_xing(&file, 0);
                assert!(frames > 0);
            }
        }
    }

    #[test]
    fn mono_48_khz_is_mpeg1_mono_with_the_header_in_place() {
        let sp = Mp3Spec { artist: "A".into(), ..spec(48_000, 1, 0) };
        let file = make(&sp, 2);
        let (_, tag_len) = read_tag(&file);
        let f = &file[tag_len..];
        assert_eq!((f[1] >> 3) & 3, 3, "MPEG-1");
        assert_eq!((f[2] >> 2) & 3, 1, "48 kHz");
        assert_eq!((f[3] >> 6) & 3, 3, "mono");
        let (_, frames, bytes) = read_xing(&file, tag_len);
        assert!((80..=90).contains(&frames), "frames {frames}"); // 2 s * 48000 / 1152 = 83
        assert_eq!(bytes as usize, file.len() - tag_len);
    }

    #[test]
    fn album_and_track_go_after_the_artist_and_the_total_needs_a_track() {
        let sp = Mp3Spec { title: "Song".into(), artist: "Band".into(), album: "Récord".into(), track: 3, track_total: 12, ..Default::default() };
        let (frames, _) = read_tag(&[id3v23(&sp).as_slice(), &[0xFF, 0xFB]].concat());
        let ids: Vec<&str> = frames.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(ids, ["TIT2", "TPE1", "TALB", "TRCK"]);
        assert_eq!(utf16(&frames[2].1), "Récord");
        assert_eq!(utf16(&frames[3].1), "3/12");
        let alone = Mp3Spec { track: 2, ..Default::default() };
        let (frames, _) = read_tag(&[id3v23(&alone).as_slice(), &[0xFF, 0xFB]].concat());
        assert_eq!(utf16(&frames[0].1), "2");
        // A total without a track says nothing.
        assert!(id3v23(&Mp3Spec { track_total: 9, ..Default::default() }).is_empty());
    }

    #[test]
    fn a_picture_that_is_not_jpeg_or_png_or_is_too_big_is_left_out() {
        let tag = tag_of("t", "", "", &[1, 2, 3]);
        assert_eq!(read_tag(&tag).0.len(), 1);
        let tag = tag_of("t", "", "", &jpeg(MAX_COVER_BYTES + 1));
        assert_eq!(read_tag(&tag).0.len(), 1);
        assert!(tag_of("", "", "", &[]).is_empty());
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.resize(64, 0);
        let tag = tag_of("", "", "", &png);
        let (frames, _) = read_tag(&tag);
        assert!(frames[0].1.starts_with(b"\0image/png\0"));
    }

    #[test]
    fn an_existing_file_is_refused_and_a_bad_setting_is_a_config_error() {
        let tmp = TmpFile::new();
        std::fs::write(&tmp.0, b"keep me").unwrap();
        assert_eq!(Mp3Encoder::create(&tmp.0, &spec(44_100, 2, 0)).err(), Some(Mp3Error::Io));
        assert_eq!(std::fs::read(&tmp.0).unwrap(), b"keep me");
        let other = TmpFile::new();
        assert_eq!(Mp3Encoder::create(&other.0, &spec(44_100, 6, 0)).err(), Some(Mp3Error::Config));
        assert_eq!(Mp3Encoder::create(&other.0, &spec(44_100, 2, 100)).err(), Some(Mp3Error::Config));
    }

    #[test]
    fn a_full_disk_is_told_apart_from_other_write_errors() {
        assert_eq!(io_error(&std::io::Error::from_raw_os_error(libc::ENOSPC)), Mp3Error::NoSpace);
        assert_eq!(io_error(&std::io::Error::from_raw_os_error(libc::EACCES)), Mp3Error::Io);
    }
}
